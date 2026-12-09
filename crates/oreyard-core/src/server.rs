//! What a server is, and its `oreyard.toml` settings file.

use std::fmt;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// The name of the settings file inside every server folder.
pub const CONFIG_FILE: &str = "oreyard.toml";

/// Which server software a server runs. Written in `oreyard.toml` as `"paper"` or `"vanilla"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServerKind {
    Paper,
    Vanilla,
}

/// Lets a `ServerKind` be printed with `{}`, e.g. `println!("{}", kind)` prints `Paper`.
impl fmt::Display for ServerKind {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let name = match self {
            ServerKind::Paper => "Paper",
            ServerKind::Vanilla => "Vanilla",
        };
        // `pad` (rather than `write!`) respects widths like `{:<10}`, so tables line up.
        f.pad(name)
    }
}

/// The contents of a server's `oreyard.toml`, for example:
///
/// ```toml
/// type = "paper"
/// version = "1.21.4"
/// memory_mb = 2048
/// java = 21
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerConfig {
    /// `type` is a reserved word in Rust, so the field is `kind` and serde renames it in the file.
    #[serde(rename = "type")]
    pub kind: ServerKind,
    /// The Minecraft version, e.g. "1.21.4". Text, not a number: it has two dots.
    pub version: String,
    /// How much RAM the server may use, in megabytes (Java's `-Xmx`).
    pub memory_mb: u32,
    /// The Java major version the server needs, e.g. 21.
    pub java: u32,
    /// The name people chose for it, as they typed it ("Surani's World"); the folder name
    /// is made from it. Servers made by the `oreyard` command have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// When it's backed up by itself, and for how long. Last: it's a table in the file.
    #[serde(default)]
    pub backups: crate::backup::BackupRules,
}

impl ServerConfig {
    /// Reads and parses an `oreyard.toml` file.
    pub fn load(path: &Path) -> Result<ServerConfig> {
        let text = fs::read_to_string(path).map_err(|source| Error::Read {
            path: path.to_path_buf(),
            source,
        })?;
        toml::from_str(&text).map_err(|source| Error::BadConfig {
            path: path.to_path_buf(),
            source,
        })
    }

    /// Writes these settings to an `oreyard.toml` file, replacing it if it exists.
    pub fn save(&self, path: &Path) -> Result<()> {
        let text = toml::to_string(self)?;
        fs::write(path, text).map_err(|source| Error::Write {
            path: path.to_path_buf(),
            source,
        })
    }
}

/// One Minecraft server that Oreyard manages: its folder name plus its settings.
#[derive(Debug, Clone)]
pub struct Server {
    pub name: String,
    pub config: ServerConfig,
    /// Whether its Java is running right now (see `Oreyard::running_pid`).
    pub running: bool,
}

impl Server {
    /// The name to show people: its title, or else its folder name.
    pub fn title(&self) -> &str {
        self.config
            .title
            .as_deref()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or(&self.name)
    }
}
