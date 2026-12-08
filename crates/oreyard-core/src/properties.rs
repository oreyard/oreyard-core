//! Minecraft's own settings file, `server.properties`: one `key=value` per line.

use std::fs;
use std::path::Path;

use crate::Oreyard;
use crate::error::{Error, Result};

pub const PROPERTIES_FILE: &str = "server.properties";

/// What `oreyard new --offline` writes before the first start. Minecraft keeps these and adds
/// all its other settings with their defaults when it starts.
const OFFLINE_PROPERTIES: &str = "\
# Written by `oreyard new --offline`.
# online-mode=false: players don't need a bought Minecraft account, but nobody's name is
# checked, so anyone could join as anyone. The whitelist keeps out everyone not added with
# `whitelist add <name>`.
online-mode=false
white-list=true
enforce-whitelist=true
";

impl Oreyard {
    /// One setting from a server's `server.properties`, if the file and the setting exist.
    /// (The file only appears once the server has started for the first time.)
    pub fn server_property(&self, name: &str, key: &str) -> Option<String> {
        read_property(&self.server_dir(name), key)
    }
}

/// Reads one setting from `server.properties` in `server_dir`.
pub(crate) fn read_property(server_dir: &Path, key: &str) -> Option<String> {
    let text = fs::read_to_string(server_dir.join(PROPERTIES_FILE)).ok()?;
    text.lines()
        .filter(|line| !line.starts_with('#'))
        .find_map(|line| {
            let (k, v) = line.split_once('=')?;
            (k.trim() == key).then(|| v.trim().to_string())
        })
}

/// Sets up a new server for offline mode, with the whitelist on.
pub(crate) fn write_offline_properties(server_dir: &Path) -> Result<()> {
    let path = server_dir.join(PROPERTIES_FILE);
    fs::write(&path, OFFLINE_PROPERTIES).map_err(|source| Error::Write { path, source })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_settings() {
        let temp = tempfile::tempdir().unwrap();
        let text = "#Minecraft server properties\nlevel-name=smp\nmotd=A=B\n#online-mode=true\n";
        fs::write(temp.path().join(PROPERTIES_FILE), text).unwrap();

        assert_eq!(
            read_property(temp.path(), "level-name").as_deref(),
            Some("smp")
        );
        assert_eq!(read_property(temp.path(), "motd").as_deref(), Some("A=B"));
        assert_eq!(
            read_property(temp.path(), "online-mode"),
            None,
            "commented out"
        );
        assert_eq!(
            read_property(&temp.path().join("missing"), "level-name"),
            None
        );
    }

    #[test]
    fn offline_settings() {
        let temp = tempfile::tempdir().unwrap();
        write_offline_properties(temp.path()).unwrap();
        assert_eq!(
            read_property(temp.path(), "online-mode").as_deref(),
            Some("false")
        );
        assert_eq!(
            read_property(temp.path(), "white-list").as_deref(),
            Some("true")
        );
    }
}
