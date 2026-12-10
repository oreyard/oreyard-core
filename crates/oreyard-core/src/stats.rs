//! Anonymous numbers about how Oreyard is used: how many PCs, how many servers, what breaks.
//!
//! No report says who it's from. There's no name, no address, no chat, and no code that stays
//! the same: the PC remembers for itself what it has reported, so that everything can be
//! counted exactly once without anyone being followed. The code for "this Oreyard is open" is
//! made up anew each time Oreyard opens.
//!
//! Three parts:
//! - [`Memory`]: what this PC has reported already, in `stats.json`. It works out what's new.
//! - [`facts`]: how things are here (servers by type, by version and so on), in broad strokes.
//! - [`Stats`]: the thread that sends it all, every few minutes while Oreyard is open.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::{AfterStop, KeepFor, Oreyard, ServerKind, Timestamp};

/// How often an open Oreyard says it's there.
const EVERY: Duration = Duration::from_secs(5 * 60);
/// The least time between two reports, so a busy moment doesn't send a stream of them.
const AT_LEAST: Duration = Duration::from_secs(20);
/// How long after Oreyard opens the first report goes: it has more urgent things to do.
const FIRST: Duration = Duration::from_secs(10);
/// How long one report may take to send.
const TIMEOUT: Duration = Duration::from_secs(15);
/// How long closing Oreyard may wait for the report that says so.
const LAST_TIMEOUT: Duration = Duration::from_secs(1);
/// "Longer ago than a month": the longest time between two days that's told apart.
const LONGEST_GAP: i64 = 31;
/// The most a report may change one number by; the website refuses more.
const MOST_CHANGE: i64 = 50;
/// The most times a report may say something happened; and the most minutes.
const MOST_EVENTS: u32 = 100;
const MOST_MINUTES: u32 = 20_000;
/// Minutes that servers were on.
const MINUTES: &str = "server_minutes";

const STATS_FILE: &str = "stats.json";

/// How many of each thing: for "server.kind", `{"paper": 2, "vanilla": 1}`.
type Facts = BTreeMap<String, BTreeMap<String, i64>>;

// ----- What's sent -----

/// One report: everything that's ever sent.
#[derive(Debug, Clone, Serialize)]
struct Report {
    v: u32,
    /// Made up when Oreyard opened, and forgotten when it closes.
    session: String,
    app: String,
    os: &'static str,
    /// `false`: it's closing.
    open: bool,
    #[serde(flatten)]
    live: Live,
    /// What's new since the last report.
    #[serde(skip_serializing_if = "Option::is_none")]
    batch: Option<Batch>,
}

/// What's going on at this moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Live {
    /// Servers on.
    pub servers: u32,
    /// People playing on them.
    pub players: u32,
    /// Servers that can't keep up.
    pub lagging: u32,
}

/// What's new since the last report. Kept until the website has it, so nothing is lost
/// without internet; its random `id` keeps the same one from being counted twice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Batch {
    id: String,
    /// The first in this hour.
    new_hour: bool,
    /// Only in the first of the day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    day: Option<Day>,
    /// What happened, and how often.
    events: BTreeMap<String, u32>,
    /// What changed about this PC's servers: one more of this, one fewer of that.
    changes: Facts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Day {
    /// Days since Oreyard was last open here; 0 for a new PC.
    gap: i64,
    /// In the first report of a week: on how many days of the last one it was open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    days_open: Option<u32>,
}

// ----- What's remembered -----

/// What this PC has reported already (`stats.json`).
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    first_day: Option<i64>,
    last_day: Option<i64>,
    last_hour: Option<i64>,
    /// The week Oreyard was last open in, and on how many days of it.
    week: Option<(i64, u32)>,
    /// How far this PC got ("made_server"): each step counts once, ever.
    steps: BTreeSet<String>,
    /// Steps taken since the last report.
    reached: BTreeSet<String>,
    /// The parts of Oreyard used today: each counts once a day.
    used: BTreeSet<String>,
    /// How things were when last reported.
    facts: Facts,
    /// What has happened since.
    events: BTreeMap<String, u32>,
    /// Made, but not known to have arrived.
    sending: Option<Batch>,
}

struct Memory {
    file: PathBuf,
    /// The same, away from Oreyard's own folder: if that's deleted, this PC still isn't
    /// counted again.
    copy: Option<PathBuf>,
    saved: Saved,
}

impl Memory {
    fn open(root: &Path, copy: Option<PathBuf>) -> Memory {
        let file = root.join(STATS_FILE);
        let read = |file: &Path| {
            let text = fs::read_to_string(file).ok()?;
            serde_json::from_str(&text).ok()
        };
        let saved = read(&file)
            .or_else(|| read(copy.as_deref()?))
            .unwrap_or_default();
        Memory { file, copy, saved }
    }

    /// Something happened.
    fn count(&mut self, event: &str, times: u32) {
        let count = self.saved.events.entry(event.to_string()).or_default();
        *count = count.saturating_add(times);
        // Some are a first step too. Told at once: whoever tries Oreyard once and never opens
        // it again would otherwise seem not to have got that far.
        let step = match event {
            "server_started" => "started_server",
            "friend_joined" => "friend_joined",
            _ => return,
        };
        if !self.saved.steps.contains(step) {
            self.saved.reached.insert(step.to_string());
        }
    }

    /// Part of Oreyard was used. Counts once a day.
    fn used(&mut self, part: &str) {
        if self.saved.used.insert(part.to_string()) {
            self.count(&format!("used:{part}"), 1);
        }
    }

    /// Is today's first report still to come?
    fn new_day(&self, now: Timestamp) -> bool {
        self.saved.last_day != Some(day_of(now))
    }

    /// What's new, to be sent now: whatever didn't arrive before, or else everything since.
    /// `facts`: how things are, if it's time to look; `reached`: the steps this PC has taken.
    ///
    /// What it gives is already on disk. If it can't be saved there's nothing to send: it
    /// would be counted again and again.
    fn batch(&mut self, now: Timestamp, facts: Option<Facts>, reached: &[&str]) -> Option<Batch> {
        if self.saved.sending.is_none() {
            self.saved.sending = self.make_batch(now, facts, reached);
            self.saved.sending.as_ref()?;
        }
        self.save().then(|| self.saved.sending.clone()).flatten()
    }

    fn make_batch(
        &mut self,
        now: Timestamp,
        facts: Option<Facts>,
        reached: &[&str],
    ) -> Option<Batch> {
        let saved = &mut self.saved;
        let mut steps: BTreeSet<String> = reached.iter().map(|step| step.to_string()).collect();
        steps.append(&mut saved.reached);
        let today = day_of(now);
        let mut day = None;
        // Days only go forward. A clock set back starts over from there, quietly.
        if saved.last_day.is_some_and(|last| today < last) {
            saved.last_day = Some(today);
        }
        if saved.last_day != Some(today) {
            let gap = match saved.last_day {
                Some(last) => (today - last).min(LONGEST_GAP),
                None => {
                    saved.first_day = Some(today);
                    0
                }
            };
            let week = week_of(today);
            let days_open = match saved.week {
                Some((last, days)) if last == week => {
                    saved.week = Some((week, days + 1));
                    None
                }
                last => {
                    saved.week = Some((week, 1));
                    last.filter(|(last, _)| *last == week - 1)
                        .map(|(_, days)| days.clamp(1, 7))
                }
            };
            day = Some(Day { gap, days_open });
            saved.last_day = Some(today);
            saved.used.clear();
            steps.insert("opened".into());
            let here_for = today - saved.first_day.unwrap_or(today);
            for days in [1, 7, 28] {
                if here_for >= days {
                    steps.insert(format!("stayed_{days}"));
                }
            }
        }

        let hour = now.div_euclid(3600);
        let new_hour = saved.last_hour != Some(hour);
        saved.last_hour = Some(hour);

        let mut changes = match facts {
            Some(facts) => changes(&mut saved.facts, &facts),
            None => Facts::new(),
        };
        for step in steps {
            if saved.steps.insert(step.clone()) {
                changes.entry("step".into()).or_default().insert(step, 1);
            }
        }
        let events: BTreeMap<String, u32> = std::mem::take(&mut saved.events)
            .into_iter()
            .map(|(event, times)| {
                let most = if event == MINUTES {
                    MOST_MINUTES
                } else {
                    MOST_EVENTS
                };
                (event, times.min(most))
            })
            .collect();

        if day.is_none() && !new_hour && events.is_empty() && changes.is_empty() {
            return None;
        }
        Some(Batch {
            id: random_code(),
            new_hour,
            day,
            events,
            changes,
        })
    }

    /// The website has it (or will never take it): it's done with.
    fn arrived(&mut self) {
        self.saved.sending = None;
        self.save();
    }

    /// Sharing was turned off: whatever was waiting isn't sent later either.
    fn forget_waiting(&mut self) {
        self.saved.events.clear();
        self.saved.reached.clear();
        self.saved.sending = None;
        self.save();
    }

    /// Gives back whether it's remembered.
    fn save(&self) -> bool {
        let Ok(text) = serde_json::to_string(&self.saved) else {
            return false;
        };
        if let Some(copy) = &self.copy {
            let _ = write_whole(copy, &text);
        }
        write_whole(&self.file, &text).is_ok()
    }
}

/// Writes a file so that a power cut can't leave half of it: a new one takes its place.
fn write_whole(file: &Path, text: &str) -> io::Result<()> {
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    let part = file.with_extension("json.part");
    fs::write(&part, text)?;
    crate::platform::rename(&part, file)
}

/// What to add to the numbers so that `told` becomes `facts`; `told` becomes that too.
fn changes(told: &mut Facts, facts: &Facts) -> Facts {
    let mut changes = Facts::new();
    let fields: BTreeSet<String> = told.keys().chain(facts.keys()).cloned().collect();
    for field in fields {
        let old = told.entry(field.clone()).or_default();
        let new = facts.get(&field).cloned().unwrap_or_default();
        let values: BTreeSet<String> = old.keys().chain(new.keys()).cloned().collect();
        for value in values {
            let before = old.get(&value).copied().unwrap_or(0);
            let after = new.get(&value).copied().unwrap_or(0);
            let change = (after - before).clamp(-MOST_CHANGE, MOST_CHANGE);
            if change != 0 {
                let field = changes.entry(field.clone()).or_default();
                field.insert(value.clone(), change);
                old.insert(value.clone(), before + change);
            }
            old.retain(|_, n| *n != 0);
        }
    }
    told.retain(|_, values| !values.is_empty());
    changes
}

/// The day, counted from 1970, starting at midnight in India: everyone's numbers have to be
/// counted by the same days, and the website's start then.
fn day_of(now: Timestamp) -> i64 {
    (now + 5 * 3600 + 1800).div_euclid(24 * 3600)
}

/// The week a day is in. Weeks start on Monday (1970 began on a Thursday).
fn week_of(day: i64) -> i64 {
    (day + 3).div_euclid(7)
}

fn random_code() -> String {
    format!("{:032x}", rand::random::<u128>())
}

/// Is this PC's clock set to a place in Europe? (Nothing is sent to find out.)
pub(crate) fn in_europe() -> bool {
    iana_time_zone::get_timezone().is_ok_and(|zone| is_european(&zone))
}

fn is_european(zone: &str) -> bool {
    zone.starts_with("Europe/")
        || [
            "Africa/Ceuta",
            "Arctic/Longyearbyen",
            "Asia/Famagusta",
            "Asia/Nicosia",
            "Atlantic/Azores",
            "Atlantic/Canary",
            "Atlantic/Faroe",
            "Atlantic/Madeira",
            "Atlantic/Reykjavik",
        ]
        .contains(&zone)
}

// ----- How things are -----

/// How things are on this PC, in broad strokes, and the steps it has taken.
fn facts(oreyard: &Oreyard, app: &str, now: Timestamp) -> (Facts, Vec<&'static str>) {
    let mut facts = Facts::new();
    let mut add = |field: &str, value: &str| {
        *facts
            .entry(field.to_string())
            .or_default()
            .entry(value.to_string())
            .or_default() += 1;
    };
    add("pc.app", app);
    add("pc.system", system());
    add("pc.package", package());
    if let Some(mb) = crate::total_memory_mb() {
        // PCs report a little less than what's in them.
        add(
            "pc.memory",
            among(mb, &[(6_000, "4"), (12_000, "8"), (24_000, "16")], "32"),
        );
    }
    if let Ok(cores) = thread::available_parallelism() {
        let cores = u32::try_from(cores.get()).unwrap_or(u32::MAX);
        add(
            "pc.cores",
            among(cores, &[(3, "1-2"), (5, "3-4"), (9, "5-8")], "9+"),
        );
    }
    if let Some(language) = language() {
        add("pc.language", &language);
    }

    let servers = oreyard.list_servers().unwrap_or_default();
    let count = u32::try_from(servers.len()).unwrap_or(u32::MAX);
    add(
        "pc.servers",
        among(count, &[(1, "0"), (2, "1"), (3, "2")], "3+"),
    );
    let mut steps = Vec::new();
    if count > 0 {
        steps.push("made_server");
    }
    let playit = oreyard.playit();
    let owner = oreyard.player_name().unwrap_or_default();
    for server in &servers {
        let name = &server.name;
        let config = &server.config;
        let properties = oreyard.server_properties(name);
        let property = |key: &str| properties.get(key).map(|value| value.trim().to_lowercase());

        add(
            "server.kind",
            match config.kind {
                ServerKind::Paper => "paper",
                ServerKind::Vanilla => "vanilla",
            },
        );
        if is_version(&config.version) {
            add("server.minecraft", &config.version);
        }
        add(
            "server.memory",
            among(
                config.memory_mb,
                &[(2048, "1-2"), (4096, "2-4"), (8192, "4-8")],
                "8+",
            ),
        );
        let friends = oreyard.friends(name).unwrap_or_default();
        let friends = friends
            .iter()
            .filter(|friend| !friend.name.eq_ignore_ascii_case(&owner))
            .count();
        let friends = u32::try_from(friends).unwrap_or(u32::MAX);
        add(
            "server.friends",
            among(friends, &[(1, "0"), (3, "1-2"), (6, "3-5")], "6+"),
        );
        let one_of = |key: &str, values: &[&'static str], usual: &'static str| {
            let set = property(key);
            values
                .iter()
                .find(|value| set.as_deref() == Some(**value))
                .copied()
                .unwrap_or(usual)
        };
        add(
            "server.difficulty",
            one_of(
                "difficulty",
                &["peaceful", "easy", "normal", "hard"],
                "easy",
            ),
        );
        add(
            "server.gamemode",
            one_of(
                "gamemode",
                &["survival", "creative", "adventure", "spectator"],
                "survival",
            ),
        );
        add(
            "server.pvp",
            on_off(property("pvp").as_deref() != Some("false")),
        );
        add("server.list", on_off(oreyard.whitelist_on(name)));
        add(
            "server.anywhere",
            on_off(playit.is_linked() && playit.address(name).is_some()),
        );
        add(
            "server.backup",
            match config.backups.after_stop {
                AfterStop::IfPlayed => "if-played",
                AfterStop::Always => "always",
                AfterStop::Never => "never",
            },
        );
        add(
            "server.keep",
            match config.backups.keep_for {
                KeepFor::Week => "week",
                KeepFor::TwoWeeks => "two-weeks",
                KeepFor::Month => "month",
            },
        );
        let world = oreyard.world_facts(name);
        if let Some(bytes) = world.size_bytes {
            let mb = u32::try_from(bytes / (1024 * 1024)).unwrap_or(u32::MAX);
            add(
                "server.size",
                among(
                    mb,
                    &[(100, "0-100"), (500, "100-500"), (2000, "500-2000")],
                    "2000+",
                ),
            );
        }
        if let Some(created) = world.created {
            let days = u32::try_from((now - created).max(0) / (24 * 3600)).unwrap_or(u32::MAX);
            add(
                "server.age",
                among(days, &[(7, "0-7"), (30, "7-30"), (90, "30-90")], "90+"),
            );
        }

        let activity = oreyard.activity(name);
        if activity.last_run().is_some() {
            steps.push("started_server");
        }
        if activity
            .players_by_last_seen()
            .iter()
            .any(|(player, _)| !player.eq_ignore_ascii_case(&owner))
        {
            steps.push("friend_joined");
        }
    }
    if playit.is_linked() {
        steps.push("from_anywhere");
    }
    (facts, steps)
}

/// The name of the first range that `number` is under the top of.
fn among<'a>(number: u32, ranges: &[(u32, &'a str)], rest: &'a str) -> &'a str {
    ranges
        .iter()
        .find(|(top, _)| number < *top)
        .map_or(rest, |(_, name)| name)
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

/// A Minecraft release: "26.3", "1.21.11".
fn is_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    (2..=3).contains(&parts.len())
        && parts.iter().all(|part| {
            (1..=3).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit())
        })
}

fn system() -> &'static str {
    if !cfg!(windows) {
        return "Linux";
    }
    match sysinfo::System::os_version() {
        Ok(version) if version.starts_with("11") => "Windows 11",
        Ok(version) if version.starts_with("10") => "Windows 10",
        _ => "Windows",
    }
}

/// How Oreyard got onto this PC.
fn package() -> &'static str {
    if std::env::var_os("APPIMAGE").is_some() {
        return "appimage";
    }
    // The Windows setup puts its uninstaller next to Oreyard.
    let setup = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("unins000.exe").is_file()));
    if setup == Some(true) {
        "setup"
    } else {
        "other"
    }
}

/// The PC's language: "en", "hi".
fn language() -> Option<String> {
    let locale = sys_locale::get_locale()?;
    let language = locale.split(['-', '_', '.']).next()?.to_lowercase();
    let plain = language.bytes().all(|byte| byte.is_ascii_lowercase());
    (plain && (2..=3).contains(&language.len())).then_some(language)
}

// ----- Sending it -----

/// Shares the numbers from a thread of its own, for as long as Oreyard is open.
pub struct Stats {
    sender: Sender<Message>,
}

enum Message {
    Count(&'static str),
    Used(&'static str),
    Now(Live),
    On(bool),
    /// Oreyard is closing. Answers once it's been said.
    Close(Sender<()>),
}

impl Stats {
    /// `url`: where reports go. `app`: Oreyard's version. `on`: whether sharing is turned on.
    pub fn start(oreyard: Oreyard, url: String, app: &str, on: bool) -> Stats {
        let (sender, receiver) = mpsc::channel();
        let app = app.to_string();
        thread::spawn(move || {
            Reporter {
                memory: Memory::open(oreyard.root(), copy_file()),
                session: random_code(),
                agent: ureq::Agent::config_builder()
                    .user_agent("oreyard")
                    .http_status_as_error(false)
                    .build()
                    .into(),
                live: Live::default(),
                server_time: Duration::ZERO,
                facts_due: true,
                oreyard,
                url,
                app,
                on,
            }
            .run(receiver)
        });
        Stats { sender }
    }

    /// Something happened: "server_started". The website only knows the names in its list.
    pub fn count(&self, event: &'static str) {
        let _ = self.sender.send(Message::Count(event));
    }

    /// A part of Oreyard was used: "chat". Counts once a day.
    pub fn used(&self, part: &'static str) {
        let _ = self.sender.send(Message::Used(part));
    }

    /// What's going on now.
    pub fn now(&self, live: Live) {
        let _ = self.sender.send(Message::Now(live));
    }

    /// Sharing was turned on or off.
    pub fn set_on(&self, on: bool) {
        let _ = self.sender.send(Message::On(on));
    }

    /// Oreyard is closing: says so, taking no more than a moment.
    pub fn close(&self) {
        let (done, wait) = mpsc::channel();
        if self.sender.send(Message::Close(done)).is_ok() {
            let _ = wait.recv_timeout(LAST_TIMEOUT);
        }
    }
}

/// Where the copy of `stats.json` is: `~/.config/oreyard`, or `%APPDATA%\oreyard` on Windows.
/// None for an Oreyard with a folder of its own (`$OREYARD_HOME`), for trying things out.
fn copy_file() -> Option<PathBuf> {
    if std::env::var_os("OREYARD_HOME").is_some() {
        return None;
    }
    Some(dirs::config_dir()?.join("oreyard").join(STATS_FILE))
}

struct Reporter {
    oreyard: Oreyard,
    url: String,
    app: String,
    on: bool,
    memory: Memory,
    session: String,
    agent: ureq::Agent,
    live: Live,
    /// How long servers have been on, not counted yet.
    server_time: Duration,
    /// Something about the servers may have changed: look again.
    facts_due: bool,
}

impl Reporter {
    fn run(mut self, receiver: Receiver<Message>) {
        let opened = Instant::now();
        let mut checked = opened;
        let mut sent: Option<Instant> = None;
        let mut due = opened + FIRST;
        loop {
            let wait = due.saturating_duration_since(Instant::now());
            let message = receiver.recv_timeout(wait);
            // A PC that slept isn't a server that was on: more than it waited doesn't count.
            let passed = checked.elapsed().min(wait + Duration::from_secs(60));
            checked = Instant::now();
            self.server_time += passed * self.live.servers;

            let soon = match message {
                Ok(Message::Count(event)) => {
                    if self.on {
                        self.memory.count(event, 1);
                        self.facts_due |= CHANGES_FACTS.contains(&event);
                    }
                    self.on && SAID_AT_ONCE.contains(&event)
                }
                Ok(Message::Used(part)) => {
                    if self.on {
                        self.memory.used(part);
                    }
                    false
                }
                Ok(Message::Now(live)) => {
                    let soon = live.servers != self.live.servers;
                    self.live = live;
                    soon
                }
                Ok(Message::On(on)) => {
                    if self.on && !on {
                        self.memory.forget_waiting();
                        if sent.is_some() {
                            // Not counted as open any more either.
                            self.send(false, None, LAST_TIMEOUT);
                        }
                        self.server_time = Duration::ZERO;
                    }
                    self.on = on;
                    on
                }
                Ok(Message::Close(done)) => {
                    if self.on && sent.is_some() {
                        self.close();
                    } else if self.on {
                        self.memory.save();
                    }
                    let _ = done.send(());
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {
                    if self.on {
                        self.report();
                    }
                    sent = Some(Instant::now());
                    due = Instant::now() + EVERY;
                    false
                }
                Err(RecvTimeoutError::Disconnected) => return,
            };
            if soon {
                // At once, but not right after another (or before the very first).
                let earliest = sent.map_or(opened + FIRST, |sent| sent + AT_LEAST);
                due = due.min(earliest.max(Instant::now() + Duration::from_secs(1)));
            }
        }
    }

    /// Sends what's new, first what didn't arrive before.
    fn report(&mut self) {
        let before = self.memory.saved.sending.is_some();
        if self.send_next() && before {
            self.send_next();
        }
    }

    fn send_next(&mut self) -> bool {
        let now = now();
        self.count_server_time();
        let look =
            self.memory.saved.sending.is_none() && (self.facts_due || self.memory.new_day(now));
        let (facts, steps) = if look {
            self.facts_due = false;
            let (facts, steps) = facts(&self.oreyard, &self.app, now);
            (Some(facts), steps)
        } else {
            (None, Vec::new())
        };
        let batch = self.memory.batch(now, facts, &steps);
        self.send(true, batch, TIMEOUT)
    }

    /// Says Oreyard is closing. What's new is told too, or next time if that doesn't work.
    fn close(&mut self) {
        self.count_server_time();
        let batch = self.memory.batch(now(), None, &[]);
        self.send(false, batch, LAST_TIMEOUT);
    }

    /// Whole minutes that servers have been on.
    fn count_server_time(&mut self) {
        let minutes = self.server_time.as_secs() / 60;
        if minutes > 0 {
            self.server_time -= Duration::from_secs(minutes * 60);
            let minutes = u32::try_from(minutes).unwrap_or(u32::MAX);
            self.memory.count(MINUTES, minutes);
        }
    }

    /// Sends one report. Nothing is said if it doesn't work out: it's not the person's problem.
    fn send(&mut self, open: bool, batch: Option<Batch>, timeout: Duration) -> bool {
        let has_batch = batch.is_some();
        let report = Report {
            v: 1,
            session: self.session.clone(),
            app: self.app.clone(),
            os: if cfg!(windows) { "windows" } else { "linux" },
            open,
            live: self.live,
            batch,
        };
        let answer = self
            .agent
            .post(&self.url)
            .config()
            .timeout_global(Some(timeout))
            .build()
            .send_json(&report);
        let status = answer.map(|answer| answer.status().as_u16());
        match status {
            Ok(204) => {
                if has_batch {
                    self.memory.arrived();
                }
                true
            }
            // It will never take this one: keeping it would hold up the rest for ever.
            Ok(400) => {
                self.memory.arrived();
                false
            }
            _ => false,
        }
    }
}

/// What's said at once instead of in the next few minutes, so the live numbers are live.
const SAID_AT_ONCE: [&str; 3] = ["server_started", "server_stopped", "server_crashed"];

/// What may change [`facts`].
const CHANGES_FACTS: [&str; 5] = [
    "world_made",
    "world_deleted",
    "server_started",
    "server_stopped",
    "friend_joined",
];

fn now() -> Timestamp {
    chrono::Utc::now().timestamp()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FriendChange;

    const DAY: i64 = 24 * 3600;
    /// Noon in India, on a Monday.
    const MONDAY: i64 = 1_796_625_000;

    fn facts_of(list: &[(&str, &str, i64)]) -> Facts {
        let mut facts = Facts::new();
        for (field, value, n) in list {
            let values = facts.entry(field.to_string()).or_default();
            values.insert(value.to_string(), *n);
        }
        facts
    }

    fn memory(root: &Path) -> Memory {
        Memory::open(&root.join("data"), Some(root.join("config/stats.json")))
    }

    /// Makes a report and has it arrive.
    fn tell(memory: &mut Memory, now: Timestamp) -> Option<Batch> {
        let batch = memory.batch(now, Some(Facts::new()), &[]);
        memory.arrived();
        batch
    }

    fn steps(batch: &Batch) -> Vec<&str> {
        let steps = batch.changes.get("step");
        steps
            .map(|steps| steps.keys().map(String::as_str).collect())
            .unwrap_or_default()
    }

    #[test]
    fn days_and_weeks_are_india_s() {
        assert_eq!(
            chrono::DateTime::from_timestamp(MONDAY, 0)
                .unwrap()
                .to_rfc3339(),
            "2026-12-07T06:30:00+00:00"
        );
        let today = day_of(MONDAY);
        // From midnight to midnight there: 18:30 the day before to 18:30, by London's clock.
        assert_eq!(day_of(MONDAY - 12 * 3600), today);
        assert_eq!(day_of(MONDAY - 12 * 3600 - 1), today - 1);
        assert_eq!(day_of(MONDAY + 12 * 3600 - 1), today);
        assert_eq!(day_of(MONDAY + 12 * 3600), today + 1);
        assert_eq!(week_of(today - 1), week_of(today) - 1);
        assert_eq!(week_of(today + 6), week_of(today));
        assert_eq!(week_of(today + 7), week_of(today) + 1);
    }

    #[test]
    fn a_pc_is_new_once() {
        let temp = tempfile::tempdir().unwrap();
        let mut memory = memory(temp.path());
        let first = tell(&mut memory, MONDAY).unwrap();
        assert_eq!(
            first.day,
            Some(Day {
                gap: 0,
                days_open: None
            })
        );
        assert!(first.new_hour);
        assert_eq!(steps(&first), ["opened"]);
        // A minute later there's nothing new, and an hour later only the hour.
        assert_eq!(tell(&mut memory, MONDAY + 60), None);
        let later = tell(&mut memory, MONDAY + 3600).unwrap();
        assert_eq!((later.day, later.new_hour), (None, true));
        assert_eq!(later.changes, Facts::new());
    }

    #[test]
    fn reinstalling_does_not_count_twice() {
        let temp = tempfile::tempdir().unwrap();
        // Oreyard is closed and opened again: the folder is still there.
        tell(&mut memory(temp.path()), MONDAY);
        assert_eq!(tell(&mut memory(temp.path()), MONDAY + 60), None);
        // Even with the whole folder deleted, it isn't a new PC, nor another one today, nor
        // one more with this much memory. Its server is gone, though.
        let facts = facts_of(&[("pc.memory", "8", 1), ("server.kind", "paper", 1)]);
        let mut first = memory(temp.path());
        first.batch(MONDAY + 120, Some(facts), &[]).unwrap();
        first.arrived();
        fs::remove_dir_all(temp.path().join("data")).unwrap();
        let mut second = memory(temp.path());
        let facts = facts_of(&[("pc.memory", "8", 1)]);
        let again = second.batch(MONDAY + 180, Some(facts), &[]).unwrap();
        assert_eq!((again.day, again.new_hour), (None, false));
        assert_eq!(again.changes, facts_of(&[("server.kind", "paper", -1)]));
        second.arrived();
        // And the next day it's a day later, as for anyone.
        let next = tell(&mut second, MONDAY + DAY).unwrap();
        assert_eq!(next.day.unwrap().gap, 1);
    }

    #[test]
    fn says_how_long_it_was_away() {
        let temp = tempfile::tempdir().unwrap();
        let mut memory = memory(temp.path());
        let gaps = [0, 1, 4, 40, 400, 401].map(|day| {
            let batch = tell(&mut memory, MONDAY + day * DAY).unwrap();
            (batch.day.as_ref().unwrap().gap, steps(&batch).join(" "))
        });
        let gaps: Vec<(i64, &str)> = gaps.iter().map(|(gap, s)| (*gap, s.as_str())).collect();
        assert_eq!(
            gaps,
            [
                (0, "opened"),
                (1, "stayed_1"),
                (3, ""),
                (LONGEST_GAP, "stayed_28 stayed_7"),
                (LONGEST_GAP, ""),
                (1, ""),
            ]
        );
    }

    #[test]
    fn a_clock_set_back_is_not_another_day() {
        let temp = tempfile::tempdir().unwrap();
        let mut memory = memory(temp.path());
        tell(&mut memory, MONDAY + 90 * DAY);
        // The clock was three months fast, and is put right.
        let batch = tell(&mut memory, MONDAY).unwrap();
        assert_eq!(batch.day, None);
        let next = tell(&mut memory, MONDAY + DAY).unwrap();
        assert_eq!(next.day.unwrap().gap, 1);
    }

    #[test]
    fn counts_the_days_of_a_week() {
        let temp = tempfile::tempdir().unwrap();
        let mut memory = memory(temp.path());
        let mut days_open = |day: i64| {
            let batch = tell(&mut memory, MONDAY + day * DAY).unwrap();
            batch.day.unwrap().days_open
        };
        // Monday, Wednesday, Sunday; then said once, on the next Tuesday.
        assert_eq!(
            [0, 2, 6, 8, 9].map(&mut days_open),
            [None, None, None, Some(3), None]
        );
        // After a week away, that week had none: nothing to say.
        assert_eq!(days_open(23), None);
    }

    #[test]
    fn what_did_not_arrive_is_sent_again_just_the_same() {
        let temp = tempfile::tempdir().unwrap();
        let mut first = memory(temp.path());
        first.count("server_started", 1);
        let lost = first.batch(MONDAY, Some(Facts::new()), &[]).unwrap();
        // No internet; Oreyard is closed, and opened again the next day.
        let mut second = memory(temp.path());
        second.count("server_stopped", 1);
        let again = second.batch(MONDAY + DAY, Some(Facts::new()), &[]).unwrap();
        assert_eq!(again, lost);
        second.arrived();
        // Then what happened since, with a code of its own.
        let rest = second.batch(MONDAY + DAY, Some(Facts::new()), &[]).unwrap();
        assert_ne!(rest.id, lost.id);
        assert_eq!(rest.day.unwrap().gap, 1);
        assert_eq!(rest.events, BTreeMap::from([("server_stopped".into(), 1)]));
    }

    #[test]
    fn the_first_start_is_a_step() {
        let temp = tempfile::tempdir().unwrap();
        let mut memory = memory(temp.path());
        memory.count("server_started", 1);
        let first = tell(&mut memory, MONDAY).unwrap();
        assert_eq!(steps(&first), ["opened", "started_server"]);
        memory.count("server_started", 1);
        let second = tell(&mut memory, MONDAY + 60).unwrap();
        assert_eq!(steps(&second), Vec::<&str>::new());
    }

    #[test]
    fn nothing_is_sent_that_could_not_be_remembered() {
        let temp = tempfile::tempdir().unwrap();
        // The folder can't be made: a file is in its place.
        fs::write(temp.path().join("data"), "").unwrap();
        let mut memory = Memory::open(&temp.path().join("data"), None);
        assert_eq!(memory.batch(MONDAY, Some(Facts::new()), &[]), None);
    }

    #[test]
    fn only_what_changed_is_told() {
        let mut told = Facts::new();
        let one = facts_of(&[("server.minecraft", "26.2", 2), ("pc.servers", "2", 1)]);
        assert_eq!(changes(&mut told, &one), one);
        assert_eq!(changes(&mut told, &one), Facts::new());
        // One of the two is updated.
        let two = facts_of(&[("server.minecraft", "26.2", 1), ("pc.servers", "2", 1)]);
        let mut with_new = two.clone();
        let versions = with_new.get_mut("server.minecraft").unwrap();
        versions.insert("26.3".into(), 1);
        assert_eq!(
            changes(&mut told, &with_new),
            facts_of(&[
                ("server.minecraft", "26.2", -1),
                ("server.minecraft", "26.3", 1)
            ])
        );
        // Everything is deleted.
        changes(&mut told, &Facts::new());
        assert_eq!(told, Facts::new());
    }

    #[test]
    fn a_huge_change_is_told_bit_by_bit() {
        let mut told = Facts::new();
        let many = facts_of(&[("server.kind", "paper", 120)]);
        let told_now: Vec<i64> = (0..4)
            .map(|_| changes(&mut told, &many))
            .map(|changes| changes.get("server.kind").map_or(0, |kind| kind["paper"]))
            .collect();
        assert_eq!(told_now, [50, 50, 20, 0]);
    }

    #[test]
    fn a_part_counts_once_a_day() {
        let temp = tempfile::tempdir().unwrap();
        let mut memory = memory(temp.path());
        tell(&mut memory, MONDAY);
        memory.used("chat");
        memory.used("chat");
        let batch = tell(&mut memory, MONDAY + 60).unwrap();
        assert_eq!(batch.events, BTreeMap::from([("used:chat".into(), 1)]));
        memory.used("chat");
        assert_eq!(tell(&mut memory, MONDAY + 120), None);
        tell(&mut memory, MONDAY + DAY);
        memory.used("chat");
        assert!(tell(&mut memory, MONDAY + DAY + 60).is_some());
    }

    #[test]
    fn turning_it_off_drops_what_was_waiting() {
        let temp = tempfile::tempdir().unwrap();
        let mut memory = memory(temp.path());
        tell(&mut memory, MONDAY);
        memory.count("server_started", 1);
        memory.batch(MONDAY + 60, None, &[]);
        memory.count("server_stopped", 1);
        memory.forget_waiting();
        assert_eq!(tell(&mut memory, MONDAY + 120), None);
    }

    #[test]
    fn europe_is_asked_first() {
        for zone in [
            "Europe/London",
            "Europe/Berlin",
            "Asia/Nicosia",
            "Atlantic/Azores",
        ] {
            assert!(is_european(zone), "{zone}");
        }
        for zone in ["Asia/Kolkata", "Asia/Calcutta", "America/Sao_Paulo", "UTC"] {
            assert!(!is_european(zone), "{zone}");
        }
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        for on in [true, false] {
            oreyard.set_stats(on).unwrap();
            assert_eq!(oreyard.stats_on(), on);
        }
        assert!(oreyard.notifications_on());
    }

    #[test]
    fn nothing_says_who_or_where_it_is() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path().join("Secretfolder"));
        oreyard.set_player_name("Secretowner").unwrap();
        let dir = oreyard.create_test_server("secretserver").unwrap();
        fs::write(
            dir.join(crate::PROPERTIES_FILE),
            "online-mode=false\nmotd=Secretmotd\ndifficulty=Secretdifficulty\nlevel-name=world\n",
        )
        .unwrap();
        oreyard.set_title("secretserver", "Secrettitle").unwrap();
        for friend in ["Secretowner", "Secretfriend"] {
            let add = FriendChange::Add(friend.into());
            oreyard.change_friends("secretserver", &add).unwrap();
        }
        let mut memory = Memory::open(oreyard.root(), None);
        let (facts, steps) = facts(&oreyard, "0.1.3", MONDAY);
        assert_eq!(facts["server.friends"], BTreeMap::from([("1-2".into(), 1)]));
        assert_eq!(
            facts["server.difficulty"],
            BTreeMap::from([("easy".into(), 1)])
        );
        assert_eq!(facts["pc.servers"], BTreeMap::from([("1".into(), 1)]));
        assert_eq!(steps, ["made_server"]);
        let report = Report {
            v: 1,
            session: random_code(),
            app: "0.1.3".into(),
            os: "linux",
            open: true,
            live: Live::default(),
            batch: memory.batch(MONDAY, Some(facts), &steps),
        };
        let sent = serde_json::to_string(&report).unwrap();
        let home = std::env::var("USER").unwrap_or_else(|_| "Secret".into());
        assert!(!sent.to_lowercase().contains("secret"), "{sent}");
        assert!(!sent.contains(&home), "{sent}");
        // Not even whether it's for accounts that were bought.
        assert!(
            !sent.contains("online") && !sent.contains("offline"),
            "{sent}"
        );
    }

    #[test]
    fn ranges_have_no_gaps() {
        let ranges = [(2048, "1-2"), (4096, "2-4")];
        assert_eq!(among(1024, &ranges, "4+"), "1-2");
        assert_eq!(among(2048, &ranges, "4+"), "2-4");
        assert_eq!(among(4096, &ranges, "4+"), "4+");
        for good in ["26.3", "1.21.11"] {
            assert!(is_version(good));
        }
        for bad in ["", "26", "26.3-rc1", "1.2.3.4", "my server"] {
            assert!(!is_version(bad), "{bad}");
        }
    }
}
