//! The Oreyard core: the real logic for creating, running and managing Minecraft servers.
//! The `oreyard` command uses it now; the desktop app and the cloud panel will later.

mod error;
mod server;

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub use error::{Error, Result};
pub use server::{CONFIG_FILE, Server, ServerConfig, ServerKind};

/// Oreyard's data folder, normally `~/.local/share/oreyard/`, and everything kept in it.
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
            let config_path = entry.path().join(CONFIG_FILE);
            if !config_path.is_file() {
                continue;
            }
            servers.push(Server {
                name: entry.file_name().to_string_lossy().into_owned(),
                config: ServerConfig::load(&config_path)?,
                running: false,
            });
        }

        servers.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(servers)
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
