//! Minecraft's own settings file, `server.properties`: one `key=value` per line.

use std::collections::BTreeMap;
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

    /// Every setting in a server's `server.properties` at once (empty before its first start),
    /// for an app that keeps them at hand instead of reading the file again and again.
    pub fn server_properties(&self, name: &str) -> BTreeMap<String, String> {
        read_properties(&self.server_dir(name))
    }
}

impl Oreyard {
    /// Changes one setting in a server's `server.properties`, keeping every other line and
    /// comment as it was; adds the setting at the end if it isn't there yet. Creates the file if
    /// the server has never started. A running server only reads the file when it starts, so
    /// the change applies from its next start.
    pub fn set_server_property(&self, name: &str, key: &str, value: &str) -> Result<()> {
        self.server(name)?;
        let path = self.server_dir(name).join(PROPERTIES_FILE);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(source) => return Err(Error::Read { path, source }),
        };
        let text = with_property(&text, key, value);
        fs::write(&path, text).map_err(|source| Error::Write { path, source })
    }
}

/// Reads one setting from `server.properties` in `server_dir`.
pub(crate) fn read_property(server_dir: &Path, key: &str) -> Option<String> {
    let text = fs::read_to_string(server_dir.join(PROPERTIES_FILE)).ok()?;
    text.lines().find_map(|line| {
        let (k, v) = split_line(line)?;
        (k == key).then(|| unescape(v))
    })
}

/// Every setting in `server.properties` in `server_dir`. Like Java, the last of two lines
/// with the same key wins.
pub(crate) fn read_properties(server_dir: &Path) -> BTreeMap<String, String> {
    let Ok(text) = fs::read_to_string(server_dir.join(PROPERTIES_FILE)) else {
        return BTreeMap::new();
    };
    text.lines()
        .filter_map(split_line)
        .map(|(k, v)| (k.to_string(), unescape(v)))
        .collect()
}

/// A setting's key and its raw value, or `None` for comments and blank lines.
fn split_line(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_start();
    if line.starts_with(['#', '!']) {
        return None;
    }
    let (k, v) = line.split_once('=')?;
    Some((k.trim(), v.trim_start()))
}

/// `text` with `key` set to `value`: the first line with that key changes, any later
/// duplicates go (Java would let the last one win), and everything else stays.
fn with_property(text: &str, key: &str, value: &str) -> String {
    let new_line = format!("{key}={}", escape(value));
    let mut out = String::with_capacity(text.len() + new_line.len() + 1);
    let mut done = false;
    for line in text.lines() {
        if split_line(line).is_some_and(|(k, _)| k == key) {
            if !done {
                out.push_str(&new_line);
                out.push('\n');
                done = true;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if !done {
        out.push_str(&new_line);
        out.push('\n');
    }
    out
}

/// Writes a value the way Java's `Properties` reads it: a backslash before `\`, `=`, `:`, `#`
/// and `!`, and anything outside plain ASCII as `\uXXXX`, which every Minecraft version reads
/// (older ones don't read the file as UTF-8). Line breaks can't be part of a value: they become
/// spaces.
fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for (i, c) in value.chars().enumerate() {
        match c {
            '\\' | '=' | ':' | '#' | '!' => {
                out.push('\\');
                out.push(c);
            }
            // A space at the very start would be read as part of the `=` before it.
            ' ' if i == 0 => out.push_str("\\ "),
            '\n' | '\r' | '\t' => out.push(' '),
            c if c.is_ascii() && !c.is_ascii_control() => out.push(c),
            c => {
                // Outside the basic range a character is two UTF-16 units, each written alone.
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    out
}

/// Reads a value written with Java's escapes (the opposite of [`escape`]).
fn unescape(raw: &str) -> String {
    let raw = raw.trim_end();
    let mut units: Vec<u16> = Vec::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            let mut buf = [0u16; 2];
            units.extend_from_slice(c.encode_utf16(&mut buf));
            continue;
        }
        match chars.next() {
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                match u16::from_str_radix(&hex, 16) {
                    Ok(unit) => units.push(unit),
                    Err(_) => units.extend("\\u".encode_utf16().chain(hex.encode_utf16())),
                }
            }
            Some('n') => units.push(u16::from(b'\n')),
            Some('t') => units.push(u16::from(b'\t')),
            Some('r') => units.push(u16::from(b'\r')),
            Some('f') => units.push(0x0c),
            Some(other) => {
                let mut buf = [0u16; 2];
                units.extend_from_slice(other.encode_utf16(&mut buf));
            }
            None => {}
        }
    }
    String::from_utf16_lossy(&units)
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
        fs::write(
            temp.path().join(PROPERTIES_FILE),
            "motd=Come build\\! Diamonds at spawn \\u2764\n",
        )
        .unwrap();
        assert_eq!(
            read_property(temp.path(), "motd").as_deref(),
            Some("Come build! Diamonds at spawn \u{2764}")
        );
        assert_eq!(
            read_property(temp.path(), "online-mode"),
            None,
            "commented out"
        );
        assert_eq!(
            read_property(&temp.path().join("missing"), "level-name"),
            None
        );

        let all = read_properties(temp.path());
        assert_eq!(all.len(), 1, "comments aren't settings");
        assert_eq!(
            all.get("motd").map(String::as_str),
            Some("Come build! Diamonds at spawn \u{2764}")
        );
        assert!(read_properties(&temp.path().join("missing")).is_empty());
    }

    #[test]
    fn changes_one_setting_and_keeps_the_rest() {
        let text = "#Minecraft server properties\n#Tue Dec 08 2026\ndifficulty=easy\nmotd=Hi\n\npvp=true\n";
        assert_eq!(
            with_property(text, "difficulty", "hard"),
            "#Minecraft server properties\n#Tue Dec 08 2026\ndifficulty=hard\nmotd=Hi\n\npvp=true\n"
        );
        // Not there yet: added at the end.
        assert!(with_property(text, "max-players", "10").ends_with("pvp=true\nmax-players=10\n"));
        // A commented-out line is a comment, not the setting.
        assert_eq!(
            with_property("#pvp=false\n", "pvp", "true"),
            "#pvp=false\npvp=true\n"
        );
        // Duplicates: the first is changed, later ones go.
        assert_eq!(with_property("a=1\na=2\n", "a", "3"), "a=3\n");
    }

    #[test]
    fn values_survive_the_round_trip() {
        for value in [
            "Come build! Diamonds at spawn",
            "a=b: #1",
            "Café 🌍 club",
            " leading space",
            "back\\slash",
        ] {
            assert_eq!(
                unescape(&escape(value)),
                value,
                "{value:?} as {}",
                escape(value)
            );
        }
        assert_eq!(escape("Café 🌍"), "Caf\\u00e9 \\ud83c\\udf0d");
        assert_eq!(escape("two\nlines"), "two lines");
    }

    #[test]
    fn writes_to_the_server() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        oreyard
            .create_test_server("smp")
            .expect("a server to change");
        oreyard
            .set_server_property("smp", "motd", "Hi! :)")
            .unwrap();
        oreyard.set_server_property("smp", "pvp", "false").unwrap();
        assert_eq!(
            oreyard.server_property("smp", "motd").as_deref(),
            Some("Hi! :)")
        );
        assert_eq!(
            oreyard.server_property("smp", "pvp").as_deref(),
            Some("false")
        );
        assert!(oreyard.set_server_property("nope", "pvp", "false").is_err());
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
