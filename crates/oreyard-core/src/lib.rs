//! The Oreyard core: the real logic for creating, running and managing Minecraft servers.
//! The `oreyard` command uses it now; the desktop app and the cloud panel will later.

mod activity;
mod backup;
mod catalog;
mod error;
mod icon;
mod java;
mod launcher;
mod network;
mod players;
mod profile;
mod properties;
mod run;
mod server;
mod system;
mod tunnel;
mod update;
mod usage;
mod world;

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub use activity::{Activity, FeedItem, FeedKind, PlayerRecord, Run, Timestamp};
pub use backup::{
    AfterStop, Backup, BackupKind, BackupRules, KeepFor, Restored, STOP_BACKUPS_ALWAYS_KEPT,
};
pub use catalog::{Catalog, Checksum, JavaDownload, ServerJar};
pub use error::{Error, Result};
pub use icon::ICON_FILE;
pub use java::{Java, JavaSource, java_to_install};
pub use launcher::{GameVersion, Launcher};
pub use network::{DEFAULT_PORT, local_address, with_port};
pub use players::{
    Friend, FriendChange, PlayerEvent, offline_uuid, player_event, valid_player_name,
};
pub use profile::server_name_for;
pub use properties::PROPERTIES_FILE;
pub use run::{Console, LOCK_FILE, ServerEvent, ServerProcess, ServerState};
pub use server::{CONFIG_FILE, Server, ServerConfig, ServerKind};
pub use system::{MIN_MEMORY_MB, free_memory_mb, max_server_memory_mb, total_memory_mb};
pub use tunnel::{Link, Playit, TunnelEvent, Tunnels};
pub use update::NewVersion;
pub use usage::{Monitor, PcUsage, ProcessUsage};
pub use world::WorldFacts;

/// Oreyard's data folder, normally `~/.local/share/oreyard/`, and everything kept in it.
/// Cheap to clone: it only holds the folder's path, so each thread can have its own.
#[derive(Debug, Clone)]
pub struct Oreyard {
    root: PathBuf,
}

impl Oreyard {
    /// Uses `$OREYARD_HOME` if it is set (handy for trying things out),
    /// otherwise the system's data folder: `~/.local/share/oreyard` on Linux.
    pub fn from_env() -> Result<Oreyard> {
        if let Some(home) = std::env::var_os("OREYARD_HOME") {
            return Ok(Oreyard::at(home));
        }
        let data = dirs::data_dir().ok_or(Error::NoDataDir)?;
        Ok(Oreyard::at(data.join("oreyard")))
    }

    /// Uses the given folder as Oreyard's data folder.
    pub fn at(root: impl Into<PathBuf>) -> Oreyard {
        Oreyard { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// What Oreyard keeps about playit.gg: the key and each server's address.
    pub fn playit(&self) -> Playit {
        Playit::new(&self.root)
    }

    /// The folder holding one sub-folder per server.
    pub fn servers_dir(&self) -> PathBuf {
        self.root.join("servers")
    }

    /// The folder of one server, whether or not it exists yet.
    pub fn server_dir(&self, name: &str) -> PathBuf {
        self.servers_dir().join(name)
    }

    /// Every server Oreyard manages, sorted by name.
    ///
    /// A server is a folder in `servers/` that has an `oreyard.toml`. Folders without one are
    /// not Oreyard's and are skipped. No `servers/` folder yet simply means no servers.
    pub fn list_servers(&self) -> Result<Vec<Server>> {
        let dir = self.servers_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(Error::Read { path: dir, source }),
        };

        let mut servers = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| Error::Read {
                path: dir.clone(),
                source,
            })?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let config_path = entry.path().join(CONFIG_FILE);
            // Hidden folders are Oreyard's own work in progress, e.g. `.deleting-<name>`.
            if name.starts_with('.') || !config_path.is_file() {
                continue;
            }
            servers.push(Server {
                config: ServerConfig::load(&config_path)?,
                running: self.running_pid(&name).is_some(),
                name,
            });
        }

        servers.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(servers)
    }

    /// One server, by name.
    pub fn server(&self, name: &str) -> Result<Server> {
        // Checking the name first also stops names like "../x" from reaching outside `servers/`.
        validate_name(name).map_err(|_| Error::NoSuchServer {
            name: name.to_string(),
        })?;
        let config_path = self.server_dir(name).join(CONFIG_FILE);
        if !config_path.is_file() {
            return Err(Error::NoSuchServer {
                name: name.to_string(),
            });
        }
        Ok(Server {
            name: name.to_string(),
            config: ServerConfig::load(&config_path)?,
            running: self.running_pid(name).is_some(),
        })
    }

    /// Checks that `name` is a valid server name that isn't taken yet.
    /// Call it before asking the user anything else, so they don't answer questions for nothing.
    pub fn check_new_name(&self, name: &str) -> Result<()> {
        validate_name(name)?;
        if self.server_dir(name).exists() {
            return Err(Error::ServerExists {
                name: name.to_string(),
            });
        }
        Ok(())
    }

    /// Creates a server: its folder, the downloaded jar, `eula.txt`, `oreyard.toml`, and for
    /// offline mode a starting `server.properties`.
    ///
    /// Only call this after the user has accepted Mojang's EULA: it writes `eula=true`.
    /// If anything fails, the half-made folder is removed again.
    pub fn create_server(
        &self,
        name: &str,
        jar: &ServerJar,
        options: &NewServerOptions,
        catalog: &Catalog,
        on_progress: impl FnMut(u64),
    ) -> Result<Server> {
        validate_name(name)?;
        let servers_dir = self.servers_dir();
        fs::create_dir_all(&servers_dir).map_err(|source| Error::Write {
            path: servers_dir,
            source,
        })?;

        // `create_dir` (not `_all`) fails if the folder exists, so two `oreyard new` runs at
        // the same time can't both create the same server.
        let dir = self.server_dir(name);
        if let Err(source) = fs::create_dir(&dir) {
            return Err(if source.kind() == ErrorKind::AlreadyExists {
                Error::ServerExists {
                    name: name.to_string(),
                }
            } else {
                Error::Write { path: dir, source }
            });
        }

        let config = ServerConfig {
            kind: jar.kind,
            version: jar.version.clone(),
            memory_mb: options.memory_mb,
            java: jar.java,
            title: None,
            backups: Default::default(),
        };
        let result = fill_server_dir(&dir, jar, &config, options.offline, catalog, on_progress);
        if result.is_err() {
            let _ = fs::remove_dir_all(&dir);
        }
        result?;

        Ok(Server {
            name: name.to_string(),
            config,
            running: false,
        })
    }
}

impl Oreyard {
    /// Deletes a server: its folder, with the world and everything else in it. Its backups
    /// are deleted too only if `with_backups` is true. Refused while the server runs.
    /// Returns how many backups were deleted.
    pub fn delete_server(&self, name: &str, with_backups: bool) -> Result<usize> {
        self.server(name)?;
        let dir = self.server_dir(name);
        let _lock = run::Lock::claim(&dir, name)?;

        // Renaming is a single step, so the server vanishes from `list` and `run` at once.
        // Removing a big folder takes a while; if it is interrupted, only a hidden
        // `.deleting-<name>` folder is left, which nothing mistakes for a server.
        let deleting = self.servers_dir().join(format!(".deleting-{name}"));
        let _ = fs::remove_dir_all(&deleting);
        fs::rename(&dir, &deleting).map_err(|source| Error::Write {
            path: dir.clone(),
            source,
        })?;
        fs::remove_dir_all(&deleting).map_err(|source| Error::Write {
            path: deleting,
            source,
        })?;

        if with_backups {
            self.remove_backups(name)
        } else {
            Ok(0)
        }
    }

    /// Backups kept from servers that were deleted: each name with how many backups it has.
    pub fn kept_backups(&self) -> Result<Vec<(String, usize)>> {
        let dir = self.root.join("backups");
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(Error::Read { path: dir, source }),
        };

        let mut kept = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if validate_name(&name).is_err() || self.server_dir(&name).join(CONFIG_FILE).is_file() {
                continue;
            }
            let count = self.backups(&name)?.len();
            if count > 0 {
                kept.push((name, count));
            }
        }
        kept.sort();
        Ok(kept)
    }

    /// Deletes the kept backups of a server that no longer exists. Returns how many there were.
    /// For a server that still exists, use [`Oreyard::delete_server`] instead.
    pub fn delete_kept_backups(&self, name: &str) -> Result<usize> {
        // The name becomes part of a path: check it before deleting anything.
        validate_name(name).map_err(|_| Error::NoSuchServer {
            name: name.to_string(),
        })?;
        if self.server_dir(name).join(CONFIG_FILE).is_file() {
            return Err(Error::ServerStillExists {
                name: name.to_string(),
            });
        }
        self.remove_backups(name)
    }

    /// Removes `backups/<name>/` and returns how many backups it held.
    fn remove_backups(&self, name: &str) -> Result<usize> {
        let count = self.backups(name)?.len();
        let backups_dir = self.backups_dir(name);
        match fs::remove_dir_all(&backups_dir) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(Error::Write {
                path: backups_dir,
                source: e,
            }),
            _ => Ok(count),
        }
    }
}

/// Choices for a new server, besides its type and version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewServerOptions {
    /// How much RAM the server may use, in megabytes.
    pub memory_mb: u32,
    /// Let players without a bought Minecraft account join ("offline mode"). The whitelist
    /// is switched on with it, because offline mode can't check anyone's name.
    pub offline: bool,
}

/// The server jar's file name inside a server folder.
pub const JAR_FILE: &str = "server.jar";

const EULA_TEXT: &str = "\
# The user accepted Mojang's EULA (https://aka.ms/MinecraftEULA) in `oreyard new`.
eula=true
";

fn fill_server_dir(
    dir: &Path,
    jar: &ServerJar,
    config: &ServerConfig,
    offline: bool,
    catalog: &Catalog,
    on_progress: impl FnMut(u64),
) -> Result<()> {
    catalog.download(jar, &dir.join(JAR_FILE), on_progress)?;
    let eula = dir.join("eula.txt");
    fs::write(&eula, EULA_TEXT).map_err(|source| Error::Write { path: eula, source })?;
    if offline {
        properties::write_offline_properties(dir)?;
    }
    // Written last: a folder only counts as a server once it has `oreyard.toml`.
    config.save(&dir.join(CONFIG_FILE))
}

/// Server names become folder names and get typed in commands, so keep them simple:
/// 1 to 32 characters, lowercase letters, digits, `-` and `_`, starting with a letter or digit.
pub fn validate_name(name: &str) -> Result<()> {
    let invalid = |reason| {
        Err(Error::InvalidName {
            name: name.to_string(),
            reason,
        })
    };
    if name.is_empty() || name.len() > 32 {
        return invalid("it must be 1 to 32 characters long");
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return invalid("use only lowercase letters, digits, - and _");
    }
    if !name.starts_with(|c: char| c.is_ascii_alphanumeric()) {
        return invalid("it must start with a letter or digit");
    }
    Ok(())
}

/// For tests in every module: writes a small program that can be started right away.
///
/// A shell writes the file, not this process. Linux refuses to start a file that anything
/// still has open for writing ("Text file busy"), and whatever this process has open is for a
/// moment also open in every program the other tests start.
#[cfg(test)]
pub(crate) fn write_program(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let status = std::process::Command::new("sh")
        .args(["-c", r#"printf %s "$2" > "$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .arg(text)
        .status()
        .unwrap();
    assert!(status.success());
}

/// For tests in every module: a minimal server (a Vanilla config, no world yet).
#[cfg(test)]
impl Oreyard {
    pub(crate) fn create_test_server(&self, name: &str) -> Result<PathBuf> {
        let dir = self.server_dir(name);
        fs::create_dir_all(&dir).map_err(|source| Error::Write {
            path: dir.clone(),
            source,
        })?;
        ServerConfig {
            kind: ServerKind::Vanilla,
            version: String::from("1.20.4"),
            memory_mb: 1024,
            java: 17,
            title: None,
            backups: Default::default(),
        }
        .save(&dir.join(CONFIG_FILE))?;
        Ok(dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paper_config() -> ServerConfig {
        ServerConfig {
            kind: ServerKind::Paper,
            version: String::from("1.21.4"),
            memory_mb: 2048,
            java: 21,
            title: None,
            backups: Default::default(),
        }
    }

    /// Makes `servers/<name>/oreyard.toml` inside a test data folder.
    fn add_server(oreyard: &Oreyard, name: &str, config: &ServerConfig) {
        let dir = oreyard.server_dir(name);
        fs::create_dir_all(&dir).unwrap();
        config.save(&dir.join(CONFIG_FILE)).unwrap();
    }

    #[test]
    fn kind_prints_its_name() {
        assert_eq!(ServerKind::Paper.to_string(), "Paper");
        assert_eq!(format!("{:<8}|", ServerKind::Vanilla), "Vanilla |");
    }

    #[test]
    fn config_survives_save_and_load() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(CONFIG_FILE);
        paper_config().save(&path).unwrap();

        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("type = \"paper\""), "file was:\n{text}");
        assert_eq!(ServerConfig::load(&path).unwrap(), paper_config());
    }

    #[test]
    fn no_data_folder_means_no_servers() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path().join("does-not-exist"));
        assert!(oreyard.list_servers().unwrap().is_empty());
    }

    #[test]
    fn lists_servers_sorted_and_skips_other_folders() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        add_server(&oreyard, "survival", &paper_config());
        let vanilla = ServerConfig {
            kind: ServerKind::Vanilla,
            ..paper_config()
        };
        add_server(&oreyard, "creative", &vanilla);
        fs::create_dir_all(oreyard.server_dir("not-a-server")).unwrap();

        let names: Vec<String> = oreyard
            .list_servers()
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(names, ["creative", "survival"]);
    }

    #[test]
    fn server_names() {
        for good in ["survival", "smp-2026", "a", "my_world"] {
            assert!(validate_name(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "Survival",
            "my world",
            "../etc",
            "-x",
            "a/b",
            &"x".repeat(33),
        ] {
            assert!(validate_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn taken_names_are_refused() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        assert!(oreyard.check_new_name("survival").is_ok());
        add_server(&oreyard, "survival", &paper_config());
        let error = oreyard.check_new_name("survival").unwrap_err();
        assert!(matches!(error, Error::ServerExists { .. }), "{error}");
    }

    #[test]
    fn delete_keeps_backups_unless_asked() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        for name in ["keep", "gone"] {
            add_server(&oreyard, name, &paper_config());
            fs::create_dir_all(oreyard.server_dir(name).join("world")).unwrap();
            oreyard.backup(name).unwrap();
        }

        assert_eq!(oreyard.delete_server("keep", false).unwrap(), 0);
        assert!(!oreyard.server_dir("keep").exists());
        assert_eq!(oreyard.backups("keep").unwrap().len(), 1);

        assert_eq!(oreyard.delete_server("gone", true).unwrap(), 1);
        assert!(!oreyard.backups_dir("gone").exists());

        assert!(oreyard.list_servers().unwrap().is_empty());
        let missing = oreyard.delete_server("gone", true).unwrap_err();
        assert!(matches!(missing, Error::NoSuchServer { .. }), "{missing}");
    }

    #[test]
    fn kept_backups_can_be_found_and_deleted() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        for name in ["old", "alive"] {
            add_server(&oreyard, name, &paper_config());
            fs::create_dir_all(oreyard.server_dir(name).join("world")).unwrap();
            oreyard.backup(name).unwrap();
        }
        oreyard.delete_server("old", false).unwrap();

        // Only the deleted server's backups count as kept.
        assert_eq!(oreyard.kept_backups().unwrap(), [(String::from("old"), 1)]);

        let refused = oreyard.delete_kept_backups("alive").unwrap_err();
        assert!(
            matches!(refused, Error::ServerStillExists { .. }),
            "{refused}"
        );
        assert!(oreyard.delete_kept_backups("../alive").is_err());

        assert_eq!(oreyard.delete_kept_backups("old").unwrap(), 1);
        assert!(oreyard.kept_backups().unwrap().is_empty());
        assert_eq!(oreyard.backups("alive").unwrap().len(), 1);
    }

    #[test]
    fn delete_refused_while_running() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        add_server(&oreyard, "busy", &paper_config());
        let lock = oreyard.server_dir("busy").join(LOCK_FILE);
        fs::write(&lock, format!("{}\n", std::process::id())).unwrap();

        let error = oreyard.delete_server("busy", false).unwrap_err();
        assert!(matches!(error, Error::AlreadyRunning { .. }), "{error}");
        assert!(oreyard.server_dir("busy").join(CONFIG_FILE).exists());
    }

    #[test]
    fn half_deleted_folders_are_not_servers() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        add_server(&oreyard, ".deleting-old", &paper_config());
        assert!(oreyard.list_servers().unwrap().is_empty());
    }

    #[test]
    fn broken_config_names_the_file() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let dir = oreyard.server_dir("broken");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(CONFIG_FILE), "type = \"forge\"").unwrap();

        let message = oreyard.list_servers().unwrap_err().to_string();
        assert!(message.contains("broken"), "message was: {message}");
    }
}
