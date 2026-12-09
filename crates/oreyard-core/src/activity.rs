//! What happened on a server, kept between runs: who has played, when they last did, for how
//! long in all, and a short feed of recent joins and chat. Built from [`PlayerEvent`]s.
//!
//! Stored in `oreyard-activity.json` in the server's folder, so it goes when the server is
//! deleted. Minecraft doesn't keep any of this in a form that's easy to read back.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::Oreyard;
use crate::error::{Error, Result};
use crate::players::{PlayerEvent, has_played};

const ACTIVITY_FILE: &str = "oreyard-activity.json";
/// The feed keeps this many newest items; older ones are dropped.
const FEED_KEPT: usize = 300;

/// Seconds since 1970 (Unix time), the way times are kept here.
pub type Timestamp = i64;

/// One player's record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerRecord {
    pub first_seen: Timestamp,
    pub last_seen: Timestamp,
    /// Time played in all, in seconds, counting finished visits.
    pub play_secs: u64,
}

/// One line of the feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedItem {
    pub time: Timestamp,
    pub player: String,
    pub kind: FeedKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type", content = "text")]
pub enum FeedKind {
    Joined,
    /// Joined, and had never played on this world before.
    FirstJoin,
    Left,
    Chat(String),
}

/// One run of the server, from start to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub start: Timestamp,
    pub end: Timestamp,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Stored {
    /// The last run that ended, for "last on 2 h ago, for 3 h".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_run: Option<Run>,
    #[serde(default)]
    players: BTreeMap<String, PlayerRecord>,
    #[serde(default)]
    feed: Vec<FeedItem>,
}

/// A server's activity, loaded from its file and updated as its output comes in.
#[derive(Debug)]
pub struct Activity {
    path: PathBuf,
    server_dir: PathBuf,
    stored: Stored,
    /// Who's online right now, and since when. Not stored: a fresh run starts with nobody.
    online: HashMap<String, Timestamp>,
    /// IDs seen in "UUID of player …" lines, used when that player's join line follows.
    ids: HashMap<String, String>,
    /// When the server started this time, while it runs.
    started: Option<Timestamp>,
    changed: bool,
}

impl Oreyard {
    /// A server's activity so far. A missing or unreadable file starts a fresh record: losing
    /// this history must never stop a server from running.
    pub fn activity(&self, name: &str) -> Activity {
        let server_dir = self.server_dir(name);
        let path = server_dir.join(ACTIVITY_FILE);
        let stored = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Activity {
            path,
            server_dir,
            stored,
            online: HashMap::new(),
            ids: HashMap::new(),
            started: None,
            changed: false,
        }
    }
}

impl Activity {
    /// Takes in one event at time `now`. Returns whether anything changed.
    pub fn record(&mut self, event: &PlayerEvent, now: Timestamp) -> bool {
        match event {
            PlayerEvent::Id { player, uuid } => {
                self.ids.insert(player.clone(), uuid.clone());
                return false;
            }
            // Not a visit: the app offers to let them in.
            PlayerEvent::NotOnList(_) => return false,
            PlayerEvent::Joined(player) => {
                let known = self.stored.players.contains_key(player)
                    || self
                        .ids
                        .remove(player)
                        .is_some_and(|uuid| has_played(&self.server_dir, &uuid));
                let record = self.stored.players.entry(player.clone()).or_default();
                if !known {
                    record.first_seen = now;
                }
                record.last_seen = now;
                self.online.insert(player.clone(), now);
                let kind = if known {
                    FeedKind::Joined
                } else {
                    FeedKind::FirstJoin
                };
                self.push(now, player, kind);
            }
            PlayerEvent::Left(player) => {
                self.end_visit(player, now);
                self.push(now, player, FeedKind::Left);
            }
            PlayerEvent::Chat { player, text } => {
                self.push(now, player, FeedKind::Chat(text.clone()));
            }
        }
        self.changed = true;
        true
    }

    /// The server has started.
    pub fn server_started(&mut self, now: Timestamp) {
        self.started = Some(now);
    }

    /// The server has ended: everyone still online has left, and this run becomes the last
    /// one. A normal stop prints a "left the game" for each player first, so this only
    /// matters when the server crashed or was killed.
    pub fn server_ended(&mut self, now: Timestamp) {
        let online: Vec<String> = self.online.keys().cloned().collect();
        for player in online {
            self.end_visit(&player, now);
            self.push(now, &player, FeedKind::Left);
        }
        if let Some(start) = self.started.take() {
            self.stored.last_run = Some(Run { start, end: now });
            self.changed = true;
        }
    }

    /// When the server started, while it runs.
    pub fn started(&self) -> Option<Timestamp> {
        self.started
    }

    /// Everyone who has played here, with their records, most recent first.
    pub fn players_by_last_seen(&self) -> Vec<(&str, &PlayerRecord)> {
        let mut players: Vec<_> = self
            .stored
            .players
            .iter()
            .map(|(name, record)| (name.as_str(), record))
            .collect();
        players.sort_by_key(|(_, record)| std::cmp::Reverse(record.last_seen));
        players
    }

    /// The last run that ended.
    pub fn last_run(&self) -> Option<Run> {
        self.stored.last_run
    }

    fn end_visit(&mut self, player: &str, now: Timestamp) {
        let Some(since) = self.online.remove(player) else {
            return;
        };
        let record = self.stored.players.entry(player.to_string()).or_default();
        record.play_secs += u64::try_from(now - since).unwrap_or(0);
        record.last_seen = now;
        self.changed = true;
    }

    fn push(&mut self, time: Timestamp, player: &str, kind: FeedKind) {
        self.stored.feed.push(FeedItem {
            time,
            player: player.to_string(),
            kind,
        });
        let extra = self.stored.feed.len().saturating_sub(FEED_KEPT);
        self.stored.feed.drain(..extra);
    }

    /// Writes the record to its file if anything changed since the last save.
    pub fn save(&mut self) -> Result<()> {
        if !self.changed {
            return Ok(());
        }
        let text =
            serde_json::to_string_pretty(&self.stored).map_err(|source| Error::BadPlayerFile {
                path: self.path.clone(),
                source,
            })?;
        // Written to a side file and renamed, so a crash mid-write never leaves half a file.
        let part = self.path.with_extension("json.part");
        fs::write(&part, text)
            .and_then(|()| fs::rename(&part, &self.path))
            .map_err(|source| Error::Write {
                path: self.path.clone(),
                source,
            })?;
        self.changed = false;
        Ok(())
    }

    /// Who's online, and since when, longest first.
    pub fn online(&self) -> Vec<(String, Timestamp)> {
        let mut online: Vec<_> = self
            .online
            .iter()
            .map(|(player, since)| (player.clone(), *since))
            .collect();
        online.sort_by_key(|(player, since)| (*since, player.to_lowercase()));
        online
    }

    pub fn is_online(&self, player: &str) -> bool {
        self.online.contains_key(player)
    }

    /// Everyone's play time added up, in seconds, the visits going on now included: an hour
    /// with three friends on counts three hours.
    pub fn total_play_secs(&self, now: Timestamp) -> u64 {
        let finished: u64 = self.stored.players.values().map(|p| p.play_secs).sum();
        let ongoing: u64 = self
            .online
            .values()
            .map(|since| u64::try_from(now - since).unwrap_or(0))
            .sum();
        finished + ongoing
    }

    pub fn player(&self, player: &str) -> Option<&PlayerRecord> {
        self.stored.players.get(player)
    }

    /// Feed items from `since` on, newest first.
    pub fn feed_since(&self, since: Timestamp) -> impl Iterator<Item = &FeedItem> {
        self.stored
            .feed
            .iter()
            .rev()
            .take_while(move |item| item.time >= since)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joined(player: &str) -> PlayerEvent {
        PlayerEvent::Joined(player.into())
    }

    #[test]
    fn keeps_the_last_run() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        oreyard.create_test_server("smp").unwrap();

        let mut activity = oreyard.activity("smp");
        assert_eq!(activity.last_run(), None);
        activity.server_started(1000);
        assert_eq!(activity.started(), Some(1000));
        activity.server_ended(4600);
        assert_eq!(activity.started(), None);
        activity.save().unwrap();

        let activity = oreyard.activity("smp");
        assert_eq!(
            activity.last_run(),
            Some(Run {
                start: 1000,
                end: 4600
            })
        );
    }

    #[test]
    fn keeps_visits_and_the_feed() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        oreyard.create_test_server("smp").unwrap();

        let mut activity = oreyard.activity("smp");
        activity.record(&joined("Riya"), 1000);
        activity.record(&joined("Kabir"), 1100);
        activity.record(
            &PlayerEvent::Chat {
                player: "Riya".into(),
                text: "diamonds!".into(),
            },
            1200,
        );
        assert_eq!(
            activity.online(),
            [("Riya".to_string(), 1000), ("Kabir".to_string(), 1100)]
        );
        activity.record(&PlayerEvent::Left("Riya".into()), 1600);
        // Riya's 600 seconds, and Kabir's 500 so far.
        assert_eq!(activity.total_play_secs(1600), 1100);
        // The server stops with Kabir still on: his visit ends there.
        activity.server_ended(2000);
        activity.save().unwrap();

        // Read back as a new run would: nobody online, the history kept.
        let activity = oreyard.activity("smp");
        assert!(activity.online().is_empty());
        assert_eq!(activity.player("Riya").unwrap().play_secs, 600);
        assert_eq!(activity.player("Kabir").unwrap().play_secs, 900);
        assert_eq!(activity.player("Kabir").unwrap().last_seen, 2000);
        let order: Vec<&str> = activity
            .players_by_last_seen()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(order, ["Kabir", "Riya"]);
        let feed: Vec<_> = activity.feed_since(1100).map(|i| i.kind.clone()).collect();
        // Newest first: Kabir left when the server stopped, Riya before that.
        assert_eq!(
            feed,
            [
                FeedKind::Left,
                FeedKind::Left,
                FeedKind::Chat("diamonds!".into()),
                FeedKind::FirstJoin
            ]
        );
    }

    #[test]
    fn first_join_only_once() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let dir = oreyard.create_test_server("smp").unwrap();
        let mut activity = oreyard.activity("smp");

        activity.record(&joined("Riya"), 10);
        activity.record(&PlayerEvent::Left("Riya".into()), 20);
        activity.record(&joined("Riya"), 30);
        let kinds: Vec<_> = activity.feed_since(0).map(|i| i.kind.clone()).collect();
        assert_eq!(
            kinds,
            [FeedKind::Joined, FeedKind::Left, FeedKind::FirstJoin]
        );

        // Aman played on this world before Oreyard kept notes: the world has his file.
        fs::create_dir_all(dir.join("world/playerdata")).unwrap();
        fs::write(dir.join("world/playerdata/aman-id.dat"), "").unwrap();
        activity.record(
            &PlayerEvent::Id {
                player: "Aman".into(),
                uuid: "aman-id".into(),
            },
            40,
        );
        activity.record(&joined("Aman"), 41);
        assert_eq!(
            activity.feed_since(41).next().unwrap().kind,
            FeedKind::Joined
        );
    }

    #[test]
    fn a_broken_file_starts_fresh() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let dir = oreyard.create_test_server("smp").unwrap();
        fs::write(dir.join(ACTIVITY_FILE), "{ not json").unwrap();
        let mut activity = oreyard.activity("smp");
        assert!(activity.player("Riya").is_none());
        activity.record(&joined("Riya"), 5);
        activity.save().unwrap();
        assert!(oreyard.activity("smp").player("Riya").is_some());
    }
}
