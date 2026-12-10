//! Backups of a server's world: packing it into a dated `.tar.zst`, and putting one back.

use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeDelta};
use serde::{Deserialize, Serialize};

use crate::Oreyard;
use crate::error::{Error, Result};
use crate::platform;
use crate::run::Lock;

/// How hard zstd compresses: 1 is fastest, 19 smallest. 3 is zstd's own default.
const ZSTD_LEVEL: i32 = 3;
/// The temporary folder a backup is unpacked into before it replaces the world.
const RESTORING_DIR: &str = ".oreyard-restoring";
/// Backups made on stopping are thinned out by age when a new one is made (see
/// [`BackupRules`]), but the newest few are always kept, however old: a world left alone for
/// a month still has its last good copies. Backups made by hand, and the safety copies made
/// before a restore, are never deleted automatically.
pub const STOP_BACKUPS_ALWAYS_KEPT: usize = 3;
/// Every backup made on stopping in this many days is kept; before that, one a day.
const KEEP_ALL_FOR_DAYS: i64 = 2;
const EXTENSION: &str = ".tar.zst";

/// When a server is backed up by itself, and for how long. Each server has its own, in the
/// `[backups]` part of its `oreyard.toml`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupRules {
    pub after_stop: AfterStop,
    pub keep_for: KeepFor,
}

/// Whether a backup is made when the server stops.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AfterStop {
    /// Only if someone played during that run: otherwise the world has hardly changed, and
    /// starting and stopping to try something would fill the list with copies.
    #[default]
    IfPlayed,
    Always,
    Never,
}

/// How long backups made on stopping are kept.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeepFor {
    Week,
    #[default]
    TwoWeeks,
    Month,
}

impl KeepFor {
    pub fn days(self) -> i64 {
        match self {
            KeepFor::Week => 7,
            KeepFor::TwoWeeks => 14,
            KeepFor::Month => 30,
        }
    }
}

/// Why a backup was made. It's part of the file name (`<name>-<date>.stop.tar.zst`); server
/// names can't contain dots, so the tag can't be confused with the name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupKind {
    /// Made by hand (`oreyard backup`, "Back up now"). No tag.
    Manual,
    /// Made automatically when the server stopped. Tag `.stop`.
    AfterStop,
    /// The world as it was just before a restore replaced it. Tag `.before-restore`.
    BeforeRestore,
}

impl BackupKind {
    fn tag(self) -> &'static str {
        match self {
            BackupKind::Manual => "",
            BackupKind::AfterStop => ".stop",
            BackupKind::BeforeRestore => ".before-restore",
        }
    }

    /// The kind, and the name without tag and extension, from a backup's file name.
    fn from_file_name(file_name: &str) -> (BackupKind, &str) {
        let base = file_name.strip_suffix(EXTENSION).unwrap_or(file_name);
        for kind in [BackupKind::AfterStop, BackupKind::BeforeRestore] {
            if let Some(rest) = base.strip_suffix(kind.tag()) {
                return (kind, rest);
            }
        }
        (BackupKind::Manual, base)
    }
}

/// One backup file in `backups/<name>/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backup {
    /// e.g. `survival-2026-12-08_19-30-05.tar.zst`
    pub file_name: String,
    pub path: PathBuf,
    /// Size in bytes.
    pub size: u64,
    pub kind: BackupKind,
    /// When it was made, in local time: from the file name, or else the file's own time.
    pub created: NaiveDateTime,
}

/// What a restore did.
#[derive(Debug, Clone)]
pub struct Restored {
    /// The backup that was put back.
    pub backup: Backup,
    /// The automatic backup of the world that was replaced (none if there was no world).
    pub safety_backup: Option<Backup>,
}

impl Oreyard {
    /// The folder holding one server's backups.
    pub fn backups_dir(&self, name: &str) -> PathBuf {
        self.root.join("backups").join(name)
    }

    /// A server's backups, newest first.
    pub fn backups(&self, name: &str) -> Result<Vec<Backup>> {
        let dir = self.backups_dir(name);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(Error::Read { path: dir, source }),
        };

        let mut found = Vec::new();
        for entry in entries.flatten() {
            let file_name = entry.file_name().to_string_lossy().into_owned();
            if !file_name.ends_with(EXTENSION) {
                continue; // e.g. a `.part` file from a backup that was interrupted
            }
            let Ok(meta) = entry.metadata() else { continue };
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            found.push((
                describe(name, file_name, entry.path(), meta.len(), modified),
                modified,
            ));
        }
        // Newest first. Names only go down to the second, so the files' own exact times decide
        // between backups made in the same second.
        found.sort_by(|(a, a_modified), (b, b_modified)| {
            b.created
                .cmp(&a.created)
                .then_with(|| b_modified.cmp(a_modified))
                .then_with(|| b.file_name.cmp(&a.file_name))
        });
        Ok(found.into_iter().map(|(backup, _)| backup).collect())
    }

    /// Packs the server's world into a new dated backup. Refused while the server runs: a
    /// world copied while the server is saving it can come out broken.
    pub fn backup(&self, name: &str) -> Result<Backup> {
        self.server(name)?;
        let dir = self.server_dir(name);
        // Holding the lock also stops `oreyard run` from starting the server halfway through.
        let _lock = Lock::claim(&dir, name)?;
        self.write_backup(name, &dir, BackupKind::Manual)
    }

    /// Backs up a server while it runs. Only safe once the server has stopped writing the
    /// world: send `save-off`, then `save-all flush`, and wait until it prints "Saved the game"
    /// before calling this; send `save-on` afterwards, whatever this returns.
    pub fn backup_running(&self, name: &str) -> Result<Backup> {
        self.server(name)?;
        let dir = self.server_dir(name);
        self.write_backup(name, &dir, BackupKind::Manual)
    }

    /// The automatic backup when the server has stopped, if its [`BackupRules`] want one:
    /// `None` if not. `someone_played`: did anyone join during the run that just ended?
    /// Older backups made on stopping are then thinned out; other backups are left alone.
    pub fn backup_after_stop(&self, name: &str, someone_played: bool) -> Result<Option<Backup>> {
        let rules = self.server(name)?.config.backups;
        match rules.after_stop {
            AfterStop::Never => return Ok(None),
            AfterStop::IfPlayed if !someone_played => return Ok(None),
            AfterStop::IfPlayed | AfterStop::Always => {}
        }
        let dir = self.server_dir(name);
        let _lock = Lock::claim(&dir, name)?;
        let backup = self.write_backup(name, &dir, BackupKind::AfterStop)?;
        let stops: Vec<Backup> = self
            .backups(name)?
            .into_iter()
            .filter(|b| b.kind == BackupKind::AfterStop)
            .collect();
        for old in to_thin_out(&stops, Local::now().naive_local(), rules.keep_for) {
            // A backup that can't be deleted now is retried after the next stop.
            let _ = fs::remove_file(&old.path);
        }
        Ok(Some(backup))
    }

    /// Changes when a server is backed up by itself, and for how long.
    pub fn set_backup_rules(&self, name: &str, rules: BackupRules) -> Result<()> {
        let mut server = self.server(name)?;
        server.config.backups = rules;
        server
            .config
            .save(&self.server_dir(name).join(crate::server::CONFIG_FILE))
    }

    /// The newest backup, if there is one.
    pub fn last_backup(&self, name: &str) -> Option<Backup> {
        self.backups(name).ok()?.into_iter().next()
    }

    /// Replaces the server's world with a backup. `wanted` is the backup's file name, or just
    /// its date part (`2026-12-08_19-30-05`). The current world is backed up first, so a
    /// restore can always be undone.
    pub fn restore(&self, name: &str, wanted: &str) -> Result<Restored> {
        self.server(name)?;
        let dir = self.server_dir(name);
        let _lock = Lock::claim(&dir, name)?;
        let backup = self.find_backup(name, wanted)?;

        // 1. Unpack into a side folder first. If the backup is damaged, the world is untouched.
        let unpacking = dir.join(RESTORING_DIR);
        let result = self.restore_locked(name, &dir, &unpacking, backup);
        let _ = fs::remove_dir_all(&unpacking);
        result
    }

    fn restore_locked(
        &self,
        name: &str,
        dir: &Path,
        unpacking: &Path,
        backup: Backup,
    ) -> Result<Restored> {
        let _ = fs::remove_dir_all(unpacking);
        unpack(&backup.path, unpacking)?;
        let restored_worlds: Vec<String> = fs::read_dir(unpacking)
            .map_err(|source| Error::Read {
                path: unpacking.to_path_buf(),
                source,
            })?
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        if restored_worlds.is_empty() {
            return Err(Error::BadBackup { path: backup.path });
        }

        // 2. Keep a copy of the world that is about to be replaced.
        let current_worlds = world_dirs(dir)?;
        let safety_backup = if current_worlds.is_empty() {
            None
        } else {
            Some(self.write_backup(name, dir, BackupKind::BeforeRestore)?)
        };

        // 3. Swap: the current world folders go, the backup's folders move in.
        for world in &current_worlds {
            let path = dir.join(world);
            fs::remove_dir_all(&path).map_err(|source| Error::Write { path, source })?;
        }
        for world in &restored_worlds {
            let to = dir.join(world);
            platform::rename(&unpacking.join(world), &to)
                .map_err(|source| Error::Write { path: to, source })?;
        }

        Ok(Restored {
            backup,
            safety_backup,
        })
    }

    /// Finds a backup by file name, or by just its date part.
    pub fn find_backup(&self, name: &str, wanted: &str) -> Result<Backup> {
        let with_name = format!("{name}-{wanted}");
        self.backups(name)?
            .into_iter()
            .find(|b| {
                let (_, base) = BackupKind::from_file_name(&b.file_name);
                b.file_name == wanted || base == with_name
            })
            .ok_or_else(|| Error::NoSuchBackup {
                name: name.to_string(),
                backup: wanted.to_string(),
            })
    }

    /// Writes a backup of the world folders. The caller must hold the server's lock.
    fn write_backup(&self, name: &str, dir: &Path, kind: BackupKind) -> Result<Backup> {
        let worlds = world_dirs(dir)?;
        if worlds.is_empty() {
            return Err(Error::NoWorld {
                name: name.to_string(),
            });
        }

        let backups_dir = self.backups_dir(name);
        fs::create_dir_all(&backups_dir).map_err(|source| Error::Write {
            path: backups_dir.clone(),
            source,
        })?;

        // Local time, so the name matches the clock on the wall. Two backups in the same
        // second get `-2`, `-3`, ... added.
        let stamp = Local::now().format(STAMP).to_string();
        let tag = kind.tag();
        let mut file_name = format!("{name}-{stamp}{tag}{EXTENSION}");
        let mut n = 2;
        while backups_dir.join(&file_name).exists() {
            file_name = format!("{name}-{stamp}-{n}{tag}{EXTENSION}");
            n += 1;
        }
        let path = backups_dir.join(&file_name);

        // Written to `.part` first, so an interrupted backup never looks like a real one.
        let part = backups_dir.join(format!("{file_name}.part"));
        let result = pack(&part, dir, &worlds).and_then(|()| {
            platform::rename(&part, &path).map_err(|source| Error::Write {
                path: path.clone(),
                source,
            })
        });
        if result.is_err() {
            let _ = fs::remove_file(&part);
        }
        result?;

        let meta = fs::metadata(&path).ok();
        let size = meta.as_ref().map_or(0, |m| m.len());
        let modified = meta
            .and_then(|m| m.modified().ok())
            .unwrap_or_else(SystemTime::now);
        Ok(describe(name, file_name, path, size, modified))
    }
}

/// How the date is written in a backup's file name.
const STAMP: &str = "%Y-%m-%d_%H-%M-%S";

/// A [`Backup`] for a file: its kind and date come from its name.
fn describe(
    name: &str,
    file_name: String,
    path: PathBuf,
    size: u64,
    modified: SystemTime,
) -> Backup {
    let (kind, base) = BackupKind::from_file_name(&file_name);
    let created = base
        .strip_prefix(name)
        .and_then(|rest| rest.strip_prefix('-'))
        .and_then(|rest| rest.get(..19))
        .and_then(|stamp| NaiveDateTime::parse_from_str(stamp, STAMP).ok())
        .unwrap_or_else(|| DateTime::<Local>::from(modified).naive_local());
    Backup {
        file_name,
        path,
        size,
        kind,
        created,
    }
}

/// The world folders that exist in a server folder: `<level>`, and on older Paper versions also
/// `<level>_nether` and `<level>_the_end`. `<level>` is `level-name` in `server.properties`,
/// "world" by default.
fn world_dirs(server_dir: &Path) -> Result<Vec<String>> {
    let level = level_name(server_dir);
    if level.is_empty() || level.contains(['/', '\\']) || level.starts_with('.') {
        return Err(Error::BadLevelName { level });
    }
    Ok([
        level.clone(),
        format!("{level}_nether"),
        format!("{level}_the_end"),
    ]
    .into_iter()
    .filter(|world| server_dir.join(world).is_dir())
    .collect())
}

fn level_name(server_dir: &Path) -> String {
    crate::properties::read_property(server_dir, "level-name")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| String::from("world"))
}

/// Packs the given folders of `server_dir` into a zstd-compressed tar file at `dest`.
fn pack(dest: &Path, server_dir: &Path, worlds: &[String]) -> Result<()> {
    let pack_error = |source| Error::Write {
        path: dest.to_path_buf(),
        source,
    };
    let file = File::create(dest).map_err(pack_error)?;
    let encoder = zstd::stream::write::Encoder::new(file, ZSTD_LEVEL).map_err(pack_error)?;
    let mut tar = tar::Builder::new(encoder);
    // Store links as links. Following them could pull in files from outside the server.
    tar.follow_symlinks(false);
    for world in worlds {
        append_world(&mut tar, server_dir, world).map_err(pack_error)?;
    }
    // Each layer must be finished in turn: tar's end marker, then zstd's last block.
    let encoder = tar.into_inner().map_err(pack_error)?;
    encoder.finish().map_err(pack_error)?;
    Ok(())
}

/// Adds one world folder to a backup, except its `session.lock`. Minecraft keeps that file
/// locked while it runs (on Windows nobody else can even read it) and makes a new one at
/// every start, so it's no part of the world.
fn append_world<W: Write>(
    tar: &mut tar::Builder<W>,
    server_dir: &Path,
    world: &str,
) -> io::Result<()> {
    let lock = Path::new(world).join("session.lock");
    let mut folders = vec![PathBuf::from(world)];
    while let Some(folder) = folders.pop() {
        tar.append_dir(&folder, server_dir.join(&folder))?;
        for entry in fs::read_dir(server_dir.join(&folder))? {
            let entry = entry?;
            let name = folder.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                folders.push(name);
            } else if name != lock {
                tar.append_path_with_name(entry.path(), &name)?;
            }
        }
    }
    Ok(())
}

/// Unpacks a backup into `dest`. `tar` refuses entries that would land outside `dest`.
fn unpack(archive: &Path, dest: &Path) -> Result<()> {
    let unpack_error = |source| Error::Unpack {
        path: archive.to_path_buf(),
        source,
    };
    let file = File::open(archive).map_err(unpack_error)?;
    let decoder = zstd::stream::read::Decoder::new(file).map_err(unpack_error)?;
    tar::Archive::new(decoder)
        .unpack(dest)
        .map_err(unpack_error)
}

/// Which backups made on stopping to delete. `stops` is newest first. Kept: the newest
/// [`STOP_BACKUPS_ALWAYS_KEPT`], every one from the last [`KEEP_ALL_FOR_DAYS`] days, and the
/// last one of each day after that, until `keep_for` runs out.
fn to_thin_out(stops: &[Backup], now: NaiveDateTime, keep_for: KeepFor) -> Vec<&Backup> {
    let mut days_kept: Vec<NaiveDate> = Vec::new();
    let mut delete = Vec::new();
    for (index, backup) in stops.iter().enumerate() {
        let age = now - backup.created;
        let day = backup.created.date();
        let keep = index < STOP_BACKUPS_ALWAYS_KEPT
            || age < TimeDelta::days(KEEP_ALL_FOR_DAYS)
            || (age < TimeDelta::days(keep_for.days()) && !days_kept.contains(&day));
        if keep {
            days_kept.push(day);
        } else {
            delete.push(backup);
        }
    }
    delete
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::LOCK_FILE;
    use crate::server::{CONFIG_FILE, ServerConfig, ServerKind};

    fn make_server(oreyard: &Oreyard, name: &str) -> PathBuf {
        let dir = oreyard.server_dir(name);
        fs::create_dir_all(dir.join("world/region")).unwrap();
        fs::write(dir.join("world/level.dat"), "original level").unwrap();
        fs::write(dir.join("world/region/r.0.0.mca"), "original chunks").unwrap();
        fs::write(dir.join("world/session.lock"), "in use").unwrap();
        ServerConfig {
            kind: ServerKind::Vanilla,
            version: String::from("1.20.1"),
            memory_mb: 1024,
            java: 17,
            title: None,
            backups: Default::default(),
        }
        .save(&dir.join(CONFIG_FILE))
        .unwrap();
        dir
    }

    /// Waits until a new file is sure to get a later time than the last one. Linux keeps files'
    /// times in steps of a few milliseconds; backups made within one step have no order.
    fn a_moment_later() {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    #[test]
    fn backup_and_restore_round_trip() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let dir = make_server(&oreyard, "survival");

        let backup = oreyard.backup("survival").unwrap();
        assert!(backup.file_name.starts_with("survival-"), "{backup:?}");
        assert!(backup.size > 0);

        // Play on: the world changes and a nether appears.
        fs::write(dir.join("world/level.dat"), "changed level").unwrap();
        fs::create_dir_all(dir.join("world_nether")).unwrap();

        a_moment_later();
        let restored = oreyard.restore("survival", &backup.file_name).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("world/level.dat")).unwrap(),
            "original level"
        );
        assert_eq!(
            fs::read_to_string(dir.join("world/region/r.0.0.mca")).unwrap(),
            "original chunks"
        );
        assert!(
            !dir.join("world_nether").exists(),
            "the backup had no nether"
        );
        assert!(
            !dir.join("world/session.lock").exists(),
            "no part of the world"
        );
        assert!(!dir.join(RESTORING_DIR).exists());
        assert!(!dir.join(LOCK_FILE).exists());

        // The replaced world was saved first, and is the newest backup.
        let safety = restored.safety_backup.unwrap();
        let all = oreyard.backups("survival").unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0], safety);
    }

    #[test]
    fn restore_by_date_only() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        make_server(&oreyard, "survival");
        let backup = oreyard.backup("survival").unwrap();
        let date = backup
            .file_name
            .trim_start_matches("survival-")
            .trim_end_matches(".tar.zst");
        assert!(oreyard.restore("survival", date).is_ok());

        let missing = oreyard.restore("survival", "1999-01-01").unwrap_err();
        assert!(matches!(missing, Error::NoSuchBackup { .. }), "{missing}");
    }

    #[test]
    fn kinds_are_in_the_name() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        make_server(&oreyard, "old-smp");

        let stop = oreyard.backup_after_stop("old-smp", true).unwrap().unwrap();
        assert_eq!(stop.kind, BackupKind::AfterStop);
        assert!(
            stop.file_name.ends_with(".stop.tar.zst"),
            "{}",
            stop.file_name
        );

        // A restore saves the world it replaces as a before-restore backup, and the date alone
        // still finds a tagged backup.
        let date = stop
            .file_name
            .trim_start_matches("old-smp-")
            .trim_end_matches(".stop.tar.zst");
        a_moment_later();
        let restored = oreyard.restore("old-smp", date).unwrap();
        assert_eq!(restored.backup.file_name, stop.file_name);
        let safety = restored.safety_backup.unwrap();
        assert_eq!(safety.kind, BackupKind::BeforeRestore);

        a_moment_later();
        let manual = oreyard.backup("old-smp").unwrap();
        assert_eq!(manual.kind, BackupKind::Manual);

        // Read back from the folder, the kinds and dates are the same, newest first.
        let all = oreyard.backups("old-smp").unwrap();
        assert_eq!(all, [manual, safety, stop.clone()]);
        let age = Local::now().naive_local() - stop.created;
        assert!(age.num_seconds().abs() < 60, "{age}");
    }

    /// A backup made on stopping, as read from the folder.
    fn stop_at(created: &str) -> Backup {
        Backup {
            file_name: format!("survival-{created}.stop.tar.zst"),
            path: PathBuf::from(created),
            size: 0,
            kind: BackupKind::AfterStop,
            created: NaiveDateTime::parse_from_str(created, "%Y-%m-%d_%H-%M-%S").unwrap(),
        }
    }

    #[test]
    fn thins_out_by_age() {
        let now =
            NaiveDateTime::parse_from_str("2026-12-09_22-00-00", "%Y-%m-%d_%H-%M-%S").unwrap();
        let stops: Vec<Backup> = [
            "2026-12-09_21-00-00",
            "2026-12-09_17-00-00",
            "2026-12-08_10-00-00",
            // The last two days: all kept.
            "2026-12-07_23-00-00",
            // Older: only the last of each day.
            "2026-12-07_09-00-00",
            "2026-12-05_20-00-00",
            "2026-12-05_10-00-00",
            // Older than two weeks.
            "2026-11-20_10-00-00",
        ]
        .map(stop_at)
        .into();
        let deleted = |keep_for| -> Vec<String> {
            to_thin_out(&stops, now, keep_for)
                .into_iter()
                .map(|b| b.path.display().to_string())
                .collect()
        };
        assert_eq!(
            deleted(KeepFor::TwoWeeks),
            [
                "2026-12-07_09-00-00",
                "2026-12-05_10-00-00",
                "2026-11-20_10-00-00"
            ]
        );
        assert_eq!(
            deleted(KeepFor::Month),
            ["2026-12-07_09-00-00", "2026-12-05_10-00-00"]
        );
    }

    #[test]
    fn the_newest_are_kept_however_old() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        make_server(&oreyard, "survival");
        let dir = oreyard.backups_dir("survival");
        fs::create_dir_all(&dir).unwrap();
        // Old backups, one a day: 25 made on stopping, and one made by hand before them all.
        fs::write(dir.join("survival-2026-01-01_10-00-00.tar.zst"), "hand").unwrap();
        for day in 1..=25 {
            let name = format!("survival-2026-02-{day:02}_10-00-00.stop.tar.zst");
            fs::write(dir.join(name), "stop").unwrap();
        }

        oreyard
            .backup_after_stop("survival", true)
            .unwrap()
            .unwrap();
        let all = oreyard.backups("survival").unwrap();
        let stops: Vec<&Backup> = all
            .iter()
            .filter(|b| b.kind == BackupKind::AfterStop)
            .collect();
        // The one just made and the two newest old ones; the hand-made one was never at risk.
        assert_eq!(stops.len(), STOP_BACKUPS_ALWAYS_KEPT);
        assert!(stops[2].file_name.contains("2026-02-24"));
        assert!(all.iter().any(|b| b.kind == BackupKind::Manual));
    }

    #[test]
    fn follows_the_rules_for_stops() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        make_server(&oreyard, "survival");
        // By default: only when someone played.
        assert_eq!(oreyard.backup_after_stop("survival", false).unwrap(), None);
        assert!(
            oreyard
                .backup_after_stop("survival", true)
                .unwrap()
                .is_some()
        );

        let never = BackupRules {
            after_stop: AfterStop::Never,
            keep_for: KeepFor::Month,
        };
        oreyard.set_backup_rules("survival", never).unwrap();
        assert_eq!(oreyard.server("survival").unwrap().config.backups, never);
        assert_eq!(oreyard.backup_after_stop("survival", true).unwrap(), None);

        oreyard
            .set_backup_rules(
                "survival",
                BackupRules {
                    after_stop: AfterStop::Always,
                    ..never
                },
            )
            .unwrap();
        assert!(
            oreyard
                .backup_after_stop("survival", false)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn follows_level_name_and_old_paper_folders() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        fs::write(dir.join("server.properties"), "motd=hi\nlevel-name=smp\n").unwrap();
        for world in ["smp", "smp_nether", "smp_the_end", "world"] {
            fs::create_dir_all(dir.join(world)).unwrap();
        }
        assert_eq!(
            world_dirs(dir).unwrap(),
            ["smp", "smp_nether", "smp_the_end"]
        );

        fs::write(dir.join("server.properties"), "level-name=../escape\n").unwrap();
        assert!(world_dirs(dir).is_err());
    }

    #[test]
    fn refused_while_running_or_without_world() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let dir = make_server(&oreyard, "survival");

        // A lock held by a live `oreyard` (this test program) means the server is busy.
        fs::write(dir.join(LOCK_FILE), format!("{}\n", std::process::id())).unwrap();
        let busy = oreyard.backup("survival").unwrap_err();
        assert!(matches!(busy, Error::AlreadyRunning { .. }), "{busy}");
        fs::remove_file(dir.join(LOCK_FILE)).unwrap();

        fs::remove_dir_all(dir.join("world")).unwrap();
        let empty = oreyard.backup("survival").unwrap_err();
        assert!(matches!(empty, Error::NoWorld { .. }), "{empty}");
    }
}
