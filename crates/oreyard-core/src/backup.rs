//! Backups of a server's world: packing it into a dated `.tar.zst`, and putting one back.

use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::Oreyard;
use crate::error::{Error, Result};
use crate::run::Lock;

/// How hard zstd compresses: 1 is fastest, 19 smallest. 3 is zstd's own default.
const ZSTD_LEVEL: i32 = 3;
/// The temporary folder a backup is unpacked into before it replaces the world.
const RESTORING_DIR: &str = ".oreyard-restoring";

/// One backup file in `backups/<name>/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backup {
    /// e.g. `survival-2026-12-08_19-30-05.tar.zst`
    pub file_name: String,
    pub path: PathBuf,
    /// Size in bytes.
    pub size: u64,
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

        let mut found: Vec<(SystemTime, Backup)> = Vec::new();
        for entry in entries.flatten() {
            let file_name = entry.file_name().to_string_lossy().into_owned();
            if !file_name.ends_with(".tar.zst") {
                continue; // e.g. a `.part` file from a backup that was interrupted
            }
            let Ok(meta) = entry.metadata() else { continue };
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            found.push((
                modified,
                Backup {
                    file_name,
                    path: entry.path(),
                    size: meta.len(),
                },
            ));
        }
        found.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.file_name.cmp(&a.1.file_name))
        });
        Ok(found.into_iter().map(|(_, backup)| backup).collect())
    }

    /// Packs the server's world into a new dated backup. Refused while the server runs: a
    /// world copied while the server is saving it can come out broken.
    pub fn backup(&self, name: &str) -> Result<Backup> {
        self.server(name)?;
        let dir = self.server_dir(name);
        // Holding the lock also stops `oreyard run` from starting the server halfway through.
        let _lock = Lock::claim(&dir, name)?;
        self.write_backup(name, &dir)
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
            Some(self.write_backup(name, dir)?)
        };

        // 3. Swap: the current world folders go, the backup's folders move in.
        for world in &current_worlds {
            let path = dir.join(world);
            fs::remove_dir_all(&path).map_err(|source| Error::Write { path, source })?;
        }
        for world in &restored_worlds {
            let to = dir.join(world);
            fs::rename(unpacking.join(world), &to)
                .map_err(|source| Error::Write { path: to, source })?;
        }

        Ok(Restored {
            backup,
            safety_backup,
        })
    }

    /// Finds a backup by file name, or by just its date part.
    pub fn find_backup(&self, name: &str, wanted: &str) -> Result<Backup> {
        let with_name = format!("{name}-{wanted}.tar.zst");
        self.backups(name)?
            .into_iter()
            .find(|b| b.file_name == wanted || b.file_name == with_name)
            .ok_or_else(|| Error::NoSuchBackup {
                name: name.to_string(),
                backup: wanted.to_string(),
            })
    }

    /// Writes a backup of the world folders. The caller must hold the server's lock.
    fn write_backup(&self, name: &str, dir: &Path) -> Result<Backup> {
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
        let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
        let mut file_name = format!("{name}-{stamp}.tar.zst");
        let mut n = 2;
        while backups_dir.join(&file_name).exists() {
            file_name = format!("{name}-{stamp}-{n}.tar.zst");
            n += 1;
        }
        let path = backups_dir.join(&file_name);

        // Written to `.part` first, so an interrupted backup never looks like a real one.
        let part = backups_dir.join(format!("{file_name}.part"));
        let result = pack(&part, dir, &worlds).and_then(|()| {
            fs::rename(&part, &path).map_err(|source| Error::Write {
                path: path.clone(),
                source,
            })
        });
        if result.is_err() {
            let _ = fs::remove_file(&part);
        }
        result?;

        let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        Ok(Backup {
            file_name,
            path,
            size,
        })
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
    let properties = fs::read_to_string(server_dir.join("server.properties")).unwrap_or_default();
    properties
        .lines()
        .find_map(|line| line.strip_prefix("level-name="))
        .map(|value| value.trim().to_string())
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
        tar.append_dir_all(world, server_dir.join(world))
            .map_err(pack_error)?;
    }
    // Each layer must be finished in turn: tar's end marker, then zstd's last block.
    let encoder = tar.into_inner().map_err(pack_error)?;
    encoder.finish().map_err(pack_error)?;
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
        ServerConfig {
            kind: ServerKind::Vanilla,
            version: String::from("1.20.1"),
            memory_mb: 1024,
            java: 17,
        }
        .save(&dir.join(CONFIG_FILE))
        .unwrap();
        dir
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
