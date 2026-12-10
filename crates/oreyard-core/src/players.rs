//! Players: who joins, leaves and chats (read from the server's output), and the friends list,
//! which is Minecraft's whitelist plus its admins ("ops").

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::Oreyard;
use crate::catalog::Catalog;
use crate::error::{Error, Result};
use crate::properties::read_property;
use crate::run::{Lock, log_message};

const WHITELIST_FILE: &str = "whitelist.json";
const OPS_FILE: &str = "ops.json";
/// The admin level `op` gives: every command.
const OP_LEVEL: u8 = 4;

/// Something a player did, read from one line of server output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayerEvent {
    /// The server learned a joining player's ID; "joined the game" comes right after.
    Id {
        player: String,
        uuid: String,
    },
    Joined(String),
    Left(String),
    Chat {
        player: String,
        text: String,
    },
    /// Someone tried to join but isn't on the friends list (the whitelist).
    NotOnList(String),
}

/// Reads a line of server output, e.g. `[18:30:02 INFO]: Riya joined the game`.
///
/// Chat starts with `<name>`, and is checked first, so nothing said in chat can pass for the
/// server announcing a join ("<Aman> Kabir joined the game" is Aman talking).
pub fn player_event(line: &str) -> Option<PlayerEvent> {
    let message = log_message(line);
    // Minecraft 26 labels the server's own announcements: "System chat: Riya joined the game".
    // Players can't make that label: what they say always starts with their `<name>`.
    let message = message.strip_prefix("System chat: ").unwrap_or(message);
    // Newer servers mark chat they couldn't verify (offline mode); the chat itself follows.
    let message = message.strip_prefix("[Not Secure] ").unwrap_or(message);
    if let Some(rest) = message.strip_prefix('<') {
        let (player, text) = rest.split_once("> ")?;
        return valid_player_name(player).then(|| PlayerEvent::Chat {
            player: player.to_string(),
            text: text.to_string(),
        });
    }
    if let Some(rest) = message.strip_prefix("UUID of player ") {
        let (player, uuid) = rest.split_once(" is ")?;
        return valid_player_name(player).then(|| PlayerEvent::Id {
            player: player.to_string(),
            uuid: uuid.trim().to_string(),
        });
    }
    if let Some(player) = message.strip_suffix(" joined the game") {
        return valid_player_name(player).then(|| PlayerEvent::Joined(player.to_string()));
    }
    if let Some(player) = message.strip_suffix(" left the game") {
        return valid_player_name(player).then(|| PlayerEvent::Left(player.to_string()));
    }
    // "Zoe (/192.168.1.9:51234) lost connection: You are not whitelisted on this server!"
    // (older versions write "white-listed").
    if let Some(rest) = message
        .strip_suffix(" lost connection: You are not whitelisted on this server!")
        .or_else(|| {
            message.strip_suffix(" lost connection: You are not white-listed on this server!")
        })
    {
        let (player, address) = rest.split_once(' ')?;
        return (valid_player_name(player) && address.starts_with("(/") && address.ends_with(')'))
            .then(|| PlayerEvent::NotOnList(player.to_string()));
    }
    None
}

/// A Minecraft name: 1 to 16 letters, digits or `_`. Checking this also means a name typed
/// into Oreyard can never carry a second command along with it.
pub fn valid_player_name(name: &str) -> bool {
    (1..=16).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The ID an offline-mode server gives a player: made from the name alone, the same way
/// Minecraft does it (a version 3 UUID of `OfflinePlayer:<name>`).
pub fn offline_uuid(name: &str) -> String {
    let mut bytes: [u8; 16] = Md5::digest(format!("OfflinePlayer:{name}").as_bytes()).into();
    bytes[6] = (bytes[6] & 0x0f) | 0x30; // version 3
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // the standard variant
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// Someone on the friends list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Friend {
    /// Their Minecraft name, as the server wrote it.
    pub name: String,
    /// An admin can use commands in the game.
    pub admin: bool,
}

/// A change to the friends list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FriendChange {
    Add(String),
    /// Takes them off the list, and away from the admins.
    Remove(String),
    SetAdmin(String, bool),
    /// Lets only friends on the list in (the whitelist).
    WhitelistOn,
}

impl FriendChange {
    fn player(&self) -> Option<&str> {
        match self {
            FriendChange::Add(player)
            | FriendChange::Remove(player)
            | FriendChange::SetAdmin(player, _) => Some(player),
            FriendChange::WhitelistOn => None,
        }
    }

    /// Checks the name, so it's safe to put into a command.
    pub fn check(&self) -> Result<()> {
        match self.player() {
            Some(player) if !valid_player_name(player) => Err(Error::InvalidPlayerName {
                name: player.to_string(),
            }),
            _ => Ok(()),
        }
    }

    /// The console commands that make this change on a running server. The server then
    /// updates its own files (and, in online mode, looks the name up at Mojang itself).
    pub fn commands(&self) -> Result<Vec<String>> {
        self.check()?;
        Ok(match self {
            FriendChange::Add(player) => vec![format!("whitelist add {player}")],
            FriendChange::Remove(player) => {
                vec![
                    format!("deop {player}"),
                    format!("whitelist remove {player}"),
                ]
            }
            FriendChange::SetAdmin(player, true) => vec![format!("op {player}")],
            FriendChange::SetAdmin(player, false) => vec![format!("deop {player}")],
            FriendChange::WhitelistOn => vec!["whitelist on".to_string()],
        })
    }
}

/// One entry of `whitelist.json` or `ops.json`. Fields Oreyard doesn't know are kept as they
/// were (`extra`), so a newer Minecraft's additions survive an edit.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    uuid: String,
    name: String,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl Oreyard {
    /// The friends list: everyone on the whitelist, plus admins (Minecraft lets admins in even
    /// when they're not on the whitelist). Sorted by name.
    pub fn friends(&self, name: &str) -> Result<Vec<Friend>> {
        let dir = self.server_dir(name);
        let whitelist = read_entries(&dir.join(WHITELIST_FILE))?;
        let ops = read_entries(&dir.join(OPS_FILE))?;
        let is_op = |player: &str| ops.iter().any(|op| op.name.eq_ignore_ascii_case(player));

        let mut friends: Vec<Friend> = whitelist
            .iter()
            .map(|entry| Friend {
                name: entry.name.clone(),
                admin: is_op(&entry.name),
            })
            .collect();
        for op in &ops {
            if !friends
                .iter()
                .any(|f| f.name.eq_ignore_ascii_case(&op.name))
            {
                friends.push(Friend {
                    name: op.name.clone(),
                    admin: true,
                });
            }
        }
        friends.sort_by_key(|friend| friend.name.to_lowercase());
        Ok(friends)
    }

    /// Does the server let only friends on the list in?
    pub fn whitelist_on(&self, name: &str) -> bool {
        self.server_property(name, "white-list").as_deref() == Some("true")
    }

    /// Changes the friends list of a server that isn't running, by editing its files. (While it
    /// runs, the server owns these files: send [`FriendChange::commands`] instead.)
    ///
    /// In online mode a new friend's exact name and ID are looked up at Mojang; in offline mode
    /// the ID is made from the name, as the server would.
    pub fn change_friends(&self, name: &str, change: &FriendChange) -> Result<()> {
        change.check()?;
        self.server(name)?;
        let dir = self.server_dir(name);
        // Also keeps the server from starting halfway through the change.
        let _lock = Lock::claim(&dir, name)?;
        match change {
            FriendChange::WhitelistOn => {
                // `enforce-whitelist` also sends away anyone online who isn't on the list.
                self.set_server_property(name, "white-list", "true")?;
                self.set_server_property(name, "enforce-whitelist", "true")
            }
            FriendChange::Add(player) => {
                let path = dir.join(WHITELIST_FILE);
                let mut whitelist = read_entries(&path)?;
                if whitelist
                    .iter()
                    .any(|e| e.name.eq_ignore_ascii_case(player))
                {
                    return Ok(());
                }
                let (player, uuid) = self.player_id(&dir, player)?;
                whitelist.push(Entry {
                    uuid,
                    name: player,
                    extra: Map::new(),
                });
                write_entries(&path, &whitelist)
            }
            FriendChange::Remove(player) => {
                for file in [WHITELIST_FILE, OPS_FILE] {
                    let path = dir.join(file);
                    let mut entries = read_entries(&path)?;
                    let before = entries.len();
                    entries.retain(|e| !e.name.eq_ignore_ascii_case(player));
                    if entries.len() != before {
                        write_entries(&path, &entries)?;
                    }
                }
                Ok(())
            }
            FriendChange::SetAdmin(player, admin) => {
                let path = dir.join(OPS_FILE);
                let mut ops = read_entries(&path)?;
                let is_op = ops.iter().any(|e| e.name.eq_ignore_ascii_case(player));
                match (admin, is_op) {
                    (true, false) => {
                        let (player, uuid) = self.player_id(&dir, player)?;
                        let mut extra = Map::new();
                        extra.insert("level".into(), Value::from(OP_LEVEL));
                        extra.insert("bypassesPlayerLimit".into(), Value::from(false));
                        ops.push(Entry {
                            uuid,
                            name: player,
                            extra,
                        });
                    }
                    (false, true) => ops.retain(|e| !e.name.eq_ignore_ascii_case(player)),
                    _ => return Ok(()),
                }
                write_entries(&path, &ops)
            }
        }
    }

    /// The ID of someone on the friends list, as the server's own files have it.
    pub(crate) fn friend_id(&self, name: &str, player: &str) -> Option<String> {
        let dir = self.server_dir(name);
        [WHITELIST_FILE, OPS_FILE].iter().find_map(|file| {
            read_entries(&dir.join(file))
                .ok()?
                .into_iter()
                .find(|entry| entry.name.eq_ignore_ascii_case(player))
                .map(|entry| entry.uuid)
        })
    }

    /// A player's exact name and ID, the way this server identifies them.
    fn player_id(&self, dir: &Path, player: &str) -> Result<(String, String)> {
        // Already on the list (made admin after being added): no need to look them up again.
        if let Ok(whitelist) = read_entries(&dir.join(WHITELIST_FILE))
            && let Some(entry) = whitelist
                .iter()
                .find(|e| e.name.eq_ignore_ascii_case(player))
        {
            return Ok((entry.name.clone(), entry.uuid.clone()));
        }
        if read_property(dir, "online-mode").as_deref() == Some("false") {
            return Ok((player.to_string(), offline_uuid(player)));
        }
        match Catalog::new().lookup_player(player)? {
            Some(found) => Ok(found),
            None => Err(Error::NoSuchPlayer {
                name: player.to_string(),
            }),
        }
    }
}

/// Where a world keeps one player's data: `world/players/data/<id>.dat` since Minecraft 26.1,
/// `world/playerdata/<id>.dat` before. A file there means they've played on this world.
pub(crate) fn has_played(server_dir: &Path, uuid: &str) -> bool {
    let level = read_property(server_dir, "level-name")
        .filter(|level| !level.is_empty() && !level.contains(['/', '\\']))
        .unwrap_or_else(|| "world".to_string());
    let world = server_dir.join(level);
    let file = format!("{uuid}.dat");
    [
        world.join("players").join("data").join(&file),
        world.join("playerdata").join(&file),
    ]
    .iter()
    .any(|path| path.exists())
}

fn read_entries(path: &PathBuf) -> Result<Vec<Entry>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(Error::Read {
                path: path.clone(),
                source,
            });
        }
    };
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(&text).map_err(|source| Error::BadPlayerFile {
        path: path.clone(),
        source,
    })
}

fn write_entries(path: &PathBuf, entries: &[Entry]) -> Result<()> {
    // Same layout as Minecraft's own files (2-space indent), so they stay easy to read.
    let text = serde_json::to_string_pretty(entries).map_err(|source| Error::BadPlayerFile {
        path: path.clone(),
        source,
    })?;
    fs::write(path, text).map_err(|source| Error::Write {
        path: path.clone(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_joins_and_leaves() {
        assert_eq!(
            player_event("[18:30:02 INFO]: Riya joined the game"),
            Some(PlayerEvent::Joined("Riya".into()))
        );
        assert_eq!(
            player_event("[18:31:00] [Server thread/INFO]: Kabir_2 left the game"),
            Some(PlayerEvent::Left("Kabir_2".into()))
        );
    }

    #[test]
    fn reads_someone_not_on_the_list() {
        // Paper 26.3, and older Vanilla.
        for line in [
            "[22:17:16 INFO]: Zoe_Stranger (/127.0.0.1:36722) lost connection: You are not whitelisted on this server!",
            "[22:17:16] [Server thread/INFO]: Zoe (/192.168.1.9:51234) lost connection: You are not white-listed on this server!",
        ] {
            assert!(
                matches!(player_event(line), Some(PlayerEvent::NotOnList(_))),
                "{line}"
            );
        }
        // The "Disconnecting …" line just before it isn't counted twice.
        assert_eq!(
            player_event(
                "[22:17:16 INFO]: Disconnecting Zoe (/127.0.0.1:36722): You are not whitelisted on this server!"
            ),
            None
        );
    }

    #[test]
    fn reads_minecraft_26_announcements() {
        // Real lines from a Paper 26.3 server.
        assert_eq!(
            player_event(
                "[16:41:15] [Server thread/INFO]: System chat: suraniharsh00 joined the game"
            ),
            Some(PlayerEvent::Joined("suraniharsh00".into()))
        );
        assert_eq!(
            player_event(
                "[16:43:25] [Server thread/INFO]: System chat: suraniharsh00 left the game"
            ),
            Some(PlayerEvent::Left("suraniharsh00".into()))
        );
        assert_eq!(
            player_event("[16:43:25] [Server thread/INFO]: System chat: Stopping the server"),
            None
        );
    }

    #[test]
    fn a_player_cant_fake_the_label() {
        assert_eq!(
            player_event(
                "[16:44:00] [Server thread/INFO]: <Aman> System chat: Kabir joined the game"
            ),
            Some(PlayerEvent::Chat {
                player: "Aman".into(),
                text: "System chat: Kabir joined the game".into()
            })
        );
    }

    #[test]
    fn reads_chat() {
        assert_eq!(
            player_event("[18:40:09 INFO]: <Riya> we found diamonds!!"),
            Some(PlayerEvent::Chat {
                player: "Riya".into(),
                text: "we found diamonds!!".into()
            })
        );
        assert_eq!(
            player_event("[18:40:09 INFO]: [Not Secure] <Kabir> hi"),
            Some(PlayerEvent::Chat {
                player: "Kabir".into(),
                text: "hi".into()
            })
        );
        assert_eq!(
            player_event(
                "[18:30:01] [User Authenticator #1/INFO]: UUID of player Riya is 44eaecf0-b3c4-3ea1-ba93-21d85e74bdef"
            ),
            Some(PlayerEvent::Id {
                player: "Riya".into(),
                uuid: "44eaecf0-b3c4-3ea1-ba93-21d85e74bdef".into()
            })
        );
    }

    #[test]
    fn chat_and_the_server_cant_pass_for_a_join() {
        // Aman saying it is chat, not Kabir joining.
        assert!(matches!(
            player_event("[18:41:00 INFO]: <Aman> Kabir joined the game"),
            Some(PlayerEvent::Chat { .. })
        ));
        // `say` from the console isn't a player.
        assert_eq!(player_event("[18:41:00 INFO]: [Server] hello"), None);
        // Chat can't pass for a blocked join either: it's still Aman talking.
        assert!(matches!(
            player_event(
                "[18:41:00 INFO]: <Aman> Kabir (/1.2.3.4:5) lost connection: You are not whitelisted on this server!"
            ),
            Some(PlayerEvent::Chat { .. })
        ));
        assert_eq!(
            player_event("[18:41:00 INFO]: Two words joined the game"),
            None
        );
        assert_eq!(player_event("[18:41:00 INFO]: Done (9.2s)!"), None);
    }

    #[test]
    fn names() {
        assert!(valid_player_name("Kabir_2"));
        assert!(!valid_player_name(""));
        assert!(!valid_player_name("seventeen_chars_x"));
        assert!(!valid_player_name("Kabir\nop Kabir"));
        assert!(!valid_player_name("Kabir op"));
    }

    #[test]
    fn offline_ids_match_the_server() {
        // Checked against whitelist.json written by Paper 26.3 in offline mode.
        assert_eq!(
            offline_uuid("Kabir"),
            "44eaecf0-b3c4-3ea1-ba93-21d85e74bdef"
        );
        assert_eq!(
            offline_uuid("Notch"),
            "b50ad385-829d-3141-a216-7e7d7539ba7f"
        );
    }

    #[test]
    fn commands_refuse_bad_names() {
        assert_eq!(
            FriendChange::Remove("Riya".into()).commands().unwrap(),
            ["deop Riya", "whitelist remove Riya"]
        );
        assert!(FriendChange::Add("Riya\nstop".into()).commands().is_err());
    }

    #[test]
    fn edits_the_files_of_an_offline_server() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let dir = oreyard.create_test_server("smp").unwrap();
        fs::write(dir.join("server.properties"), "online-mode=false\n").unwrap();
        // An entry from Minecraft, with a field Oreyard doesn't know.
        fs::write(
            dir.join(WHITELIST_FILE),
            r#"[{"uuid":"5627dd98-e6be-3c21-b8a8-e92344183641","name":"Steve","note":"kept"}]"#,
        )
        .unwrap();

        oreyard
            .change_friends("smp", &FriendChange::Add("Kabir".into()))
            .unwrap();
        oreyard
            .change_friends("smp", &FriendChange::SetAdmin("Kabir".into(), true))
            .unwrap();
        assert_eq!(
            oreyard.friends("smp").unwrap(),
            [
                Friend {
                    name: "Kabir".into(),
                    admin: true
                },
                Friend {
                    name: "Steve".into(),
                    admin: false
                }
            ]
        );
        let whitelist = fs::read_to_string(dir.join(WHITELIST_FILE)).unwrap();
        assert!(whitelist.contains("44eaecf0-b3c4-3ea1-ba93-21d85e74bdef"));
        assert!(whitelist.contains("\"note\": \"kept\""));
        let ops = fs::read_to_string(dir.join(OPS_FILE)).unwrap();
        assert!(ops.contains("\"level\": 4"), "{ops}");

        // Adding again changes nothing; removing takes them off both lists.
        oreyard
            .change_friends("smp", &FriendChange::Add("kabir".into()))
            .unwrap();
        assert_eq!(oreyard.friends("smp").unwrap().len(), 2);
        oreyard
            .change_friends("smp", &FriendChange::Remove("Kabir".into()))
            .unwrap();
        assert_eq!(oreyard.friends("smp").unwrap().len(), 1);
        assert!(
            !fs::read_to_string(dir.join(OPS_FILE))
                .unwrap()
                .contains("Kabir")
        );

        assert!(!oreyard.whitelist_on("smp"));
        oreyard
            .change_friends("smp", &FriendChange::WhitelistOn)
            .unwrap();
        assert!(oreyard.whitelist_on("smp"));
    }

    #[test]
    fn knows_who_has_played() {
        let temp = tempfile::tempdir().unwrap();
        let new_layout = temp.path().join("new");
        fs::create_dir_all(new_layout.join("world/players/data")).unwrap();
        fs::write(new_layout.join("world/players/data/abc.dat"), "").unwrap();
        assert!(has_played(&new_layout, "abc"));
        assert!(!has_played(&new_layout, "def"));

        let old_layout = temp.path().join("old");
        fs::create_dir_all(old_layout.join("world/playerdata")).unwrap();
        fs::write(old_layout.join("world/playerdata/abc.dat"), "").unwrap();
        assert!(has_played(&old_layout, "abc"));
    }

    #[test]
    #[ignore = "asks Mojang over the internet"]
    fn looks_up_online_names() {
        let (name, uuid) = Catalog::new().lookup_player("notch").unwrap().unwrap();
        assert_eq!(name, "Notch");
        assert_eq!(uuid, "069a79f4-44e9-4726-a5be-fca90e38aaf5");
        assert_eq!(
            Catalog::new().lookup_player("zz_no_such_name_9").unwrap(),
            None
        );
    }
}
