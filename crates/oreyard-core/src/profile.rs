//! The person using Oreyard: their Minecraft name, asked once and used for every server they
//! make (they're its admin and always on its list). Kept in `profile.toml` in Oreyard's folder.

use std::fs;

use serde::{Deserialize, Serialize};

use crate::{Error, FriendChange, Oreyard, Result, valid_player_name, validate_name};

const PROFILE_FILE: &str = "profile.toml";

#[derive(Debug, Default, Serialize, Deserialize)]
struct Profile {
    #[serde(skip_serializing_if = "Option::is_none")]
    player: Option<String>,
    /// Desktop notifications ("Riya joined"); on unless turned off.
    #[serde(skip_serializing_if = "Option::is_none")]
    notifications: Option<bool>,
    /// Sharing anonymous numbers (see `stats.rs`), once it's been turned on or off.
    #[serde(skip_serializing_if = "Option::is_none")]
    stats: Option<bool>,
    /// How Oreyard looks: the theme's id, like "emerald". (The app knows the themes.)
    #[serde(skip_serializing_if = "Option::is_none")]
    theme: Option<String>,
    /// Fewer moving things in the app.
    #[serde(skip_serializing_if = "Option::is_none")]
    less_motion: Option<bool>,
}

impl Oreyard {
    fn profile(&self) -> Profile {
        fs::read_to_string(self.root().join(PROFILE_FILE))
            .ok()
            .and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Saves the profile, keeping whatever else is in it.
    fn save_profile(&self, profile: &Profile) -> Result<()> {
        let text = toml::to_string(profile).expect("a profile is always valid TOML");
        fs::create_dir_all(self.root()).map_err(|source| Error::Write {
            path: self.root().to_path_buf(),
            source,
        })?;
        let path = self.root().join(PROFILE_FILE);
        fs::write(&path, text).map_err(|source| Error::Write { path, source })
    }

    /// The owner's Minecraft name, once they've given it.
    pub fn player_name(&self) -> Option<String> {
        self.profile().player.filter(|name| valid_player_name(name))
    }

    /// Does the owner want desktop notifications? Yes unless they turned them off.
    pub fn notifications_on(&self) -> bool {
        self.profile().notifications.unwrap_or(true)
    }

    /// Turns desktop notifications on or off.
    pub fn set_notifications(&self, on: bool) -> Result<()> {
        let mut profile = self.profile();
        profile.notifications = Some(on);
        self.save_profile(&profile)
    }

    /// Does Oreyard share anonymous numbers (see `stats.rs`)? Unless it's been turned on or
    /// off: yes, but not in Europe, where the law wants people asked first.
    pub fn stats_on(&self) -> bool {
        self.profile()
            .stats
            .unwrap_or_else(|| !crate::stats::in_europe())
    }

    /// Turns sharing anonymous numbers on or off.
    pub fn set_stats(&self, on: bool) -> Result<()> {
        let mut profile = self.profile();
        profile.stats = Some(on);
        self.save_profile(&profile)
    }

    /// The theme the owner picked, if they have.
    pub fn theme(&self) -> Option<String> {
        self.profile().theme
    }

    /// Saves the theme the owner picked.
    pub fn set_theme(&self, id: &str) -> Result<()> {
        let mut profile = self.profile();
        profile.theme = Some(id.to_string());
        self.save_profile(&profile)
    }

    /// Does the owner want fewer moving things? `None` until they've said so.
    pub fn less_motion(&self) -> Option<bool> {
        self.profile().less_motion
    }

    /// Saves whether the owner wants fewer moving things.
    pub fn set_less_motion(&self, less: bool) -> Result<()> {
        let mut profile = self.profile();
        profile.less_motion = Some(less);
        self.save_profile(&profile)
    }

    /// Saves the owner's Minecraft name.
    pub fn set_player_name(&self, player: &str) -> Result<()> {
        if !valid_player_name(player) {
            return Err(Error::InvalidPlayerName {
                name: player.to_string(),
            });
        }
        let mut profile = self.profile();
        profile.player = Some(player.to_string());
        self.save_profile(&profile)
    }

    /// Sets up a new server for its owner: only friends on the list can join, the owner is
    /// on it and an admin, and `title` is its name in Oreyard and the message under its name
    /// in Minecraft's list. Run it before the server's first start.
    pub fn welcome_owner(&self, name: &str, player: &str, title: &str) -> Result<()> {
        self.set_title(name, title)?;
        // Its own port, so it can run at the same time as the others.
        let port = self.free_port(name);
        if port != crate::DEFAULT_PORT {
            self.set_server_property(name, "server-port", &port.to_string())?;
        }
        self.change_friends(name, &FriendChange::WhitelistOn)?;
        self.change_friends(name, &FriendChange::Add(player.to_string()))?;
        self.change_friends(name, &FriendChange::SetAdmin(player.to_string(), true))?;
        if !title.trim().is_empty() {
            self.set_server_property(name, "motd", title.trim())?;
        }
        Ok(())
    }

    /// The lowest port from 25565 up that no other server uses, so two servers can run at
    /// the same time. (The first server keeps the usual 25565, which needs no `:port` in its
    /// address.)
    pub fn free_port(&self, name: &str) -> u16 {
        let taken: Vec<u16> = self
            .list_servers()
            .unwrap_or_default()
            .iter()
            .filter(|server| server.name != name)
            .map(|server| self.server_port(&server.name))
            .collect();
        (crate::DEFAULT_PORT..=u16::MAX)
            .find(|port| !taken.contains(port))
            .unwrap_or(crate::DEFAULT_PORT)
    }

    /// Saves the name people chose for a server (see [`crate::ServerConfig::title`]).
    pub fn set_title(&self, name: &str, title: &str) -> Result<()> {
        let mut server = self.server(name)?;
        let title = title.trim();
        server.config.title = (!title.is_empty()).then(|| title.to_string());
        server
            .config
            .save(&self.server_dir(name).join(crate::CONFIG_FILE))
    }

    /// A server name made from a title people chose ("Surani's World" becomes
    /// `suranis-world`) that no server has yet: `-2`, `-3` and so on are added if needed.
    pub fn free_server_name(&self, title: &str) -> String {
        let base = server_name_for(title);
        if !self.server_dir(&base).exists() {
            return base;
        }
        (2..)
            .map(|n| {
                let suffix = format!("-{n}");
                let mut name = base.clone();
                name.truncate(32 - suffix.len());
                format!("{}{suffix}", name.trim_end_matches(['-', '_']))
            })
            .find(|name| !self.server_dir(name).exists())
            .expect("some number is free")
    }
}

/// Makes a valid server name from any title: lowercase letters and digits are kept, common
/// accents taken off (é becomes e), apostrophes and other letters dropped, anything else
/// becomes `-`.
pub fn server_name_for(title: &str) -> String {
    let mut name = String::new();
    for c in title.to_lowercase().chars() {
        let c = without_accent(c);
        if c.is_ascii_alphanumeric() {
            name.push(c);
        } else if c == '\'' || c == '\u{2019}' || !c.is_ascii() && c.is_alphanumeric() {
            // "Surani's" reads better as "suranis" than "surani-s"; letters with no plain
            // form are left out rather than guessed at.
        } else if !name.ends_with('-') && !name.is_empty() {
            name.push('-');
        }
    }
    name.truncate(32);
    let name = name.trim_end_matches('-').to_string();
    if validate_name(&name).is_ok() {
        name
    } else {
        "my-world".to_string()
    }
}

/// The plain letter for a common accented one (lowercase only).
fn without_accent(c: char) -> char {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
        'è' | 'é' | 'ê' | 'ë' => 'e',
        'ì' | 'í' | 'î' | 'ï' => 'i',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' => 'o',
        'ù' | 'ú' | 'û' | 'ü' => 'u',
        'ñ' => 'n',
        'ç' => 'c',
        'ý' | 'ÿ' => 'y',
        _ => c,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_titles() {
        assert_eq!(server_name_for("Surani's World"), "suranis-world");
        assert_eq!(server_name_for("  Riya & Aman SMP!! "), "riya-aman-smp");
        assert_eq!(server_name_for("Café 2"), "cafe-2");
        assert_eq!(server_name_for("Ödland"), "odland");
        assert_eq!(server_name_for("!!!"), "my-world");
        assert_eq!(
            server_name_for("A very long name for a world that goes on and on"),
            "a-very-long-name-for-a-world-tha"
        );
    }

    #[test]
    fn keeps_each_setting_when_another_changes() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        assert!(oreyard.notifications_on());
        oreyard.set_player_name("Alex").unwrap();
        oreyard.set_notifications(false).unwrap();
        assert_eq!(oreyard.player_name().as_deref(), Some("Alex"));
        assert!(!oreyard.notifications_on());
        oreyard.set_player_name("Riya").unwrap();
        assert!(!oreyard.notifications_on());
        assert_eq!((oreyard.theme(), oreyard.less_motion()), (None, None));
        oreyard.set_theme("copper").unwrap();
        oreyard.set_less_motion(true).unwrap();
        assert_eq!(oreyard.theme().as_deref(), Some("copper"));
        assert_eq!(oreyard.less_motion(), Some(true));
        assert_eq!(oreyard.player_name().as_deref(), Some("Riya"));
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        assert_eq!(oreyard.free_server_name("My World"), "my-world");
        fs::create_dir_all(oreyard.server_dir("my-world")).unwrap();
        assert_eq!(oreyard.free_server_name("My World"), "my-world-2");
    }

    #[test]
    fn each_server_gets_its_own_port() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        oreyard.create_test_server("first").unwrap();
        // Its own port doesn't count as taken.
        assert_eq!(oreyard.free_port("first"), 25565);
        oreyard.create_test_server("second").unwrap();
        assert_eq!(oreyard.free_port("second"), 25566);
        oreyard
            .set_server_property("second", "server-port", "25566")
            .unwrap();
        assert_eq!(oreyard.free_port("third"), 25567);
    }

    #[test]
    fn the_player_name_is_kept() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path().join("home"));
        assert_eq!(oreyard.player_name(), None);
        assert!(oreyard.set_player_name("not ok").is_err());
        oreyard.set_player_name("Surani_YT").unwrap();
        assert_eq!(oreyard.player_name().as_deref(), Some("Surani_YT"));
    }

    #[test]
    fn a_new_server_welcomes_its_owner() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let name = "test";
        let dir = oreyard.create_test_server(name).unwrap();
        // Offline, so no Mojang lookup is needed.
        fs::write(dir.join(crate::PROPERTIES_FILE), "online-mode=false\n").unwrap();
        oreyard
            .welcome_owner(name, "Surani_YT", "Surani's World")
            .unwrap();
        assert!(oreyard.whitelist_on(name));
        let friends = oreyard.friends(name).unwrap();
        assert_eq!(friends.len(), 1);
        assert_eq!(friends[0].name, "Surani_YT");
        assert!(friends[0].admin);
        assert_eq!(oreyard.server(name).unwrap().title(), "Surani's World");
        // The only server: it keeps the usual port.
        assert_eq!(oreyard.server_port(name), crate::DEFAULT_PORT);
        let properties = fs::read_to_string(dir.join(crate::PROPERTIES_FILE)).unwrap();
        assert!(properties.contains("motd=Surani's World"), "{properties}");
    }
}
