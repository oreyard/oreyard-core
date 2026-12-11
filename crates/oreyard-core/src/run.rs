//! Running a server: the lock file that marks it as running, starting Java, reading its
//! console output, knowing what state it is in, and stopping it safely.
//!
//! The core never prints anything. Everything the server writes comes out as
//! [`ServerEvent`]s, so the command can print them and the desktop app can show them in a window.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

use crate::error::{Error, Result};
use crate::java::{Java, WITHOUT_THE_BUG};
use crate::platform;
use crate::server::Server;
use crate::{JAR_FILE, Oreyard};

/// The file in a server folder that holds the running server's process ID (PID).
pub const LOCK_FILE: &str = "oreyard.lock";

/// What a running server is doing. It only moves forward: starting, running, stopping, and
/// then one of the two ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerState {
    /// Java has started; the world is loading.
    Starting,
    /// The server said it's ready: players can join.
    Running,
    /// A `stop` is under way; the world is being saved.
    Stopping,
    /// It stopped the normal way, after a `stop`.
    Stopped,
    /// It ended without being stopped, or with an error. `code` is Java's exit code, if it had one.
    Crashed { code: Option<i32> },
}

impl ServerState {
    /// Has the server ended (stopped or crashed)?
    pub fn is_over(self) -> bool {
        matches!(self, ServerState::Stopped | ServerState::Crashed { .. })
    }
}

/// Something that happened in a running server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEvent {
    /// One line of console output.
    Line(String),
    /// The server moved to a new state.
    State(ServerState),
}

impl Oreyard {
    /// The process ID of the server's Java, if the server is running right now.
    ///
    /// There is no background service keeping track, so this reads the lock file and checks
    /// that the process is still alive. A lock left behind by a crash counts as not running.
    pub fn running_pid(&self, name: &str) -> Option<u32> {
        let dir = self.server_dir(name);
        let pid = read_pid(&dir.join(LOCK_FILE))?;
        is_server_process(pid, &dir).then_some(pid)
    }

    /// Starts a server's Java. What it prints arrives through [`ServerProcess::events`];
    /// commands go in through [`ServerProcess::console`]. The lock file exists until Java has
    /// ended.
    pub fn start_server(&self, server: &Server, java: &Java) -> Result<ServerProcess> {
        let dir = self.server_dir(&server.name);
        let mut lock = Lock::claim(&dir, &server.name)?;
        // Not worth staying off for: the server says so itself if a list can't be read.
        let _ = self.fix_offline_ids(&server.name);

        let memory = format!("{}M", server.config.memory_mb);
        let mut command = platform::command(&java.path);
        // Ctrl+C in the terminal reaches Oreyard but not Java, so Oreyard decides how the
        // server stops (by typing `stop`), never the terminal.
        platform::away_from_ctrl_c(&mut command);
        let mut child = command
            .args(platform::JAVA_OPTIONS)
            .args((!java.safe).then_some(WITHOUT_THE_BUG))
            .arg(format!("-Xms{memory}"))
            .arg(format!("-Xmx{memory}"))
            .args(["-jar", JAR_FILE, "nogui"])
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|source| Error::Start {
                path: java.path.clone(),
                source,
            })?;
        lock.set_pid(child.id());

        let stdin = child.stdin.take().expect("stdin was set to piped");
        let stdout = child.stdout.take().expect("stdout was set to piped");
        let stderr = child.stderr.take().expect("stderr was set to piped");

        let (sender, events) = mpsc::channel();
        let console = Console {
            shared: Arc::new(Shared {
                pid: child.id(),
                stdin: Mutex::new(stdin),
                status: Mutex::new(Status {
                    state: ServerState::Starting,
                    stop_requested: false,
                    events: Some(sender),
                }),
            }),
        };
        console
            .shared
            .status()
            .emit(ServerEvent::State(ServerState::Starting));

        // Two readers (normal output and error output) and one watcher that waits for the end.
        let readers = [
            read_output(stdout, console.clone()),
            read_output(stderr, console.clone()),
        ];
        let pid = child.id();
        let watcher = console.clone();
        thread::spawn(move || watch(child, readers, lock, watcher));

        Ok(ServerProcess {
            pid,
            console,
            events,
        })
    }
}

/// A server whose Java is running.
pub struct ServerProcess {
    pid: u32,
    console: Console,
    events: Receiver<ServerEvent>,
}

impl ServerProcess {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// A handle for typing commands and stopping the server. Clone it to use it from other
    /// threads.
    pub fn console(&self) -> Console {
        self.console.clone()
    }

    /// Everything the server does, in order: output lines and state changes. Each call waits
    /// for the next event; the iteration ends after the last state (stopped or crashed).
    pub fn events(&self) -> impl Iterator<Item = ServerEvent> + '_ {
        self.events.iter()
    }

    /// Waits until the server has ended, skipping its output, and says how it ended.
    pub fn wait(self) -> ServerState {
        let mut last = self.console.state();
        for event in self.events.iter() {
            if let ServerEvent::State(state) = event {
                last = state;
            }
        }
        last
    }
}

/// Types commands into a running server and stops it.
///
/// Every clone shares the same server: `Arc` lets several threads own it (the keyboard
/// reader, the Ctrl+C handler, the output readers), and each `Mutex` lets one of them at a
/// time change what it guards, so lines never mix and states never jump back.
#[derive(Clone)]
pub struct Console {
    shared: Arc<Shared>,
}

struct Shared {
    pid: u32,
    stdin: Mutex<ChildStdin>,
    status: Mutex<Status>,
}

struct Status {
    state: ServerState,
    /// Someone asked for a stop. Kept so a `stop` lost during startup can be sent again.
    stop_requested: bool,
    /// Where events go. `None` once the server has ended, which closes the channel.
    events: Option<Sender<ServerEvent>>,
}

impl Shared {
    fn status(&self) -> MutexGuard<'_, Status> {
        // A panic in another thread while holding the lock doesn't make the status unusable.
        self.status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Status {
    fn emit(&self, event: ServerEvent) {
        if let Some(events) = &self.events {
            // Nobody listening any more is fine: the server keeps running regardless.
            let _ = events.send(event);
        }
    }

    fn set_state(&mut self, state: ServerState) {
        if self.state != state && !self.state.is_over() {
            self.state = state;
            self.emit(ServerEvent::State(state));
        }
    }
}

impl Console {
    /// The server's process (its Java).
    pub fn pid(&self) -> u32 {
        self.shared.pid
    }

    /// Sends one command, e.g. `"say hello"`.
    pub fn send(&self, command: &str) -> Result<()> {
        let mut stdin = self
            .shared
            .stdin
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        writeln!(stdin, "{command}")
            .and_then(|()| stdin.flush())
            .map_err(|_| Error::ConsoleClosed)
    }

    /// Stops the server safely: types `stop`, which saves the world first. It never kills
    /// Java. Calling it again sends `stop` again, which does no harm.
    ///
    /// A `stop` that arrives while the server is still starting can get lost (Paper 26.3
    /// fails on it), so it is sent once more as soon as the server says it's ready.
    pub fn stop(&self) -> Result<()> {
        {
            let mut status = self.shared.status();
            status.stop_requested = true;
            if matches!(status.state, ServerState::Starting | ServerState::Running) {
                status.set_state(ServerState::Stopping);
            }
        }
        self.send("stop")
    }

    /// What the server is doing right now.
    pub fn state(&self) -> ServerState {
        self.shared.status().state
    }

    /// Handles one line of output: passes it on and notices when the server is ready or
    /// stopping.
    fn on_line(&self, line: String) {
        let message = log_message(&line);
        let ready = message.starts_with("Done (") && message.contains("For help, type");
        let stopping = message == "Stopping server" || message == "Stopping the server";

        let mut resend_stop = false;
        {
            let mut status = self.shared.status();
            status.emit(ServerEvent::Line(line));
            if ready {
                if status.stop_requested {
                    resend_stop = true;
                } else {
                    status.set_state(ServerState::Running);
                }
            }
            if stopping {
                status.set_state(ServerState::Stopping);
            }
        }
        // Outside the status lock: writing to Java can wait, and nothing else should.
        if resend_stop {
            let _ = self.send("stop");
        }
    }
}

/// The text after the log prefix, e.g. `Done (8.2s)! …` from
/// `[19:38:44] [Server thread/INFO]: Done (8.2s)! …`. A player's chat always starts with their
/// name in `<…>`, so chat can never look like one of the server's own messages.
pub(crate) fn log_message(line: &str) -> &str {
    line.split_once("]: ").map_or(line, |(_, message)| message)
}

/// The line without terminal colour codes and other control characters. Paper colours some
/// lines (`ESC[38;2;255;255;85m` before a join, `ESC[0m` after it); left in, they'd hide what
/// the line says and show up as boxes, and in a terminal they could do more than colour.
pub(crate) fn plain_text(line: &str) -> String {
    let mut text = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.next() {
                // CSI, e.g. colours: `ESC [`, numbers and `;`, then one letter that ends it.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC, e.g. a window title: ends with BEL or `ESC \`.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                // Anything else is ESC plus one character.
                _ => {}
            }
        } else if c == '\t' || !c.is_control() {
            text.push(c);
        }
    }
    text
}

/// Reads one of Java's outputs line by line on its own thread, until Java closes it.
fn read_output(output: impl Read + Send + 'static, console: Console) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(output);
        let mut bytes = Vec::new();
        loop {
            bytes.clear();
            match reader.read_until(b'\n', &mut bytes) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    // Not every Java writes valid UTF-8; a bad byte becomes "�" instead of an error.
                    let line = String::from_utf8_lossy(&bytes);
                    console.on_line(plain_text(line.trim_end_matches(['\r', '\n'])));
                }
            }
        }
    })
}

/// Waits for Java to end, then reports how it ended and closes the event channel.
fn watch(mut child: Child, readers: [JoinHandle<()>; 2], lock: Lock, console: Console) {
    // Readers first: when Java ends, they finish its last lines, so no output gets lost.
    for reader in readers {
        let _ = reader.join();
    }
    let exit = child.wait();
    // The server has really ended: it's no longer running for anyone who asks.
    drop(lock);

    let mut status = console.shared.status();
    let end = match exit {
        Ok(exit) if exit.success() && status.state == ServerState::Stopping => ServerState::Stopped,
        Ok(exit) => ServerState::Crashed { code: exit.code() },
        Err(_) => ServerState::Crashed { code: None },
    };
    status.set_state(end);
    // Dropping the last sender ends `ServerProcess::events`.
    status.events = None;
}

/// The lock file of one server while it runs.
pub(crate) struct Lock {
    path: PathBuf,
}

impl Lock {
    /// Creates the lock file, or fails if the server is already running.
    ///
    /// `create_new` only succeeds if the file doesn't exist yet, so of two `oreyard run`s
    /// started at the same moment, exactly one wins. Until Java has started, the lock holds
    /// this program's own PID.
    pub(crate) fn claim(dir: &Path, name: &str) -> Result<Lock> {
        let path = dir.join(LOCK_FILE);
        // Two tries: the first may find a stale lock and remove it.
        for _ in 0..2 {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    writeln!(file, "{}", std::process::id()).map_err(|source| Error::Write {
                        path: path.clone(),
                        source,
                    })?;
                    return Ok(Lock { path });
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                    if let Some(pid) = read_pid(&path).filter(|&pid| is_server_process(pid, dir)) {
                        return Err(Error::AlreadyRunning {
                            name: name.to_string(),
                            pid,
                        });
                    }
                    // Left behind by a crash: nothing runs there any more.
                    let _ = fs::remove_file(&path);
                }
                Err(source) => return Err(Error::Write { path, source }),
            }
        }
        Err(Error::AlreadyRunning {
            name: name.to_string(),
            pid: read_pid(&path).unwrap_or(0),
        })
    }

    /// Records the server's Java PID once it has started.
    fn set_pid(&mut self, pid: u32) {
        // If this fails, the lock still holds Oreyard's own PID, which is alive as long as the
        // server is, so the server still shows as running.
        let _ = fs::write(&self.path, format!("{pid}\n"));
    }
}

impl Drop for Lock {
    /// Runs automatically when the `Lock` goes away, including on errors.
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn read_pid(path: &Path) -> Option<u32> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Is `pid` alive and really this server? After a crash, the same PID can later be given to
/// some unrelated program, so being alive isn't enough. It must be either the server's Java
/// (its working folder is the server folder) or an `oreyard` that is still starting it.
fn is_server_process(pid: u32, server_dir: &Path) -> bool {
    let Some(program) = platform::program(pid) else {
        return false;
    };
    let same = |a: Option<PathBuf>, b: Option<PathBuf>| a.is_some() && a == b;
    let exact = |path: PathBuf| fs::canonicalize(path).ok();
    same(
        program.folder.and_then(exact),
        exact(server_dir.to_path_buf()),
    ) || same(program.file, platform::this_program())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_colour_codes() {
        // The real line from Paper 26.3, colours and all.
        let line = "[17:02:35 INFO]: \u{1b}[38;2;255;255;85msuraniharsh00 joined the game\u{1b}[0m";
        assert_eq!(
            plain_text(line),
            "[17:02:35 INFO]: suraniharsh00 joined the game"
        );
        assert_eq!(
            crate::players::player_event(&plain_text(line)),
            Some(crate::players::PlayerEvent::Joined("suraniharsh00".into()))
        );
    }

    #[test]
    fn removes_other_control_codes() {
        assert_eq!(plain_text("a\u{1b}]0;title\u{7}b"), "ab");
        assert_eq!(plain_text("a\u{1b}]0;title\u{1b}\\b"), "ab");
        assert_eq!(plain_text("bell\u{7} and\ttab"), "bell and\ttab");
        assert_eq!(
            plain_text("plain [line] <Riya> hi"),
            "plain [line] <Riya> hi"
        );
        assert_eq!(plain_text("cut off \u{1b}[38;2"), "cut off ");
    }
    use crate::java::JavaSource;
    use crate::server::{CONFIG_FILE, ServerConfig, ServerKind};

    const DONE: &str = r#"[12:00:00] [Server thread/INFO]: Done (0.1s)! For help, type "help""#;

    /// A pretend `java`: a small script that acts like a server. `unix` is a shell script, in
    /// which `$DONE` is the line a real server prints when it's ready; `windows` is the same
    /// in PowerShell.
    fn fake_java(dir: &Path, name: &str, unix: &str, windows: &str) -> Java {
        #[cfg(unix)]
        let path = {
            let _ = windows;
            let path = dir.join(name);
            platform::write_program(&path, &format!("#!/bin/sh\nDONE='{DONE}'\n{unix}\n"));
            path
        };
        #[cfg(windows)]
        let path = {
            let _ = unix;
            let script = dir.join(format!("{name}.ps1"));
            fs::write(&script, format!("$DONE = '{DONE}'\r\n{windows}\r\n")).unwrap();
            let path = dir.join(format!("{name}.cmd"));
            let run = "powershell -NoProfile -ExecutionPolicy Bypass -File";
            let text = format!("@{run} \"{}\"\r\n", script.display());
            fs::write(&path, text).unwrap();
            path
        };
        Java {
            path,
            major: 21,
            source: JavaSource::System,
            safe: true,
        }
    }

    /// Behaves like a server: says it's ready, then runs until it reads `stop`.
    fn server_java(dir: &Path) -> Java {
        fake_java(
            dir,
            "server-java",
            r#"echo "$DONE"
while read line; do
  if [ "$line" = stop ]; then echo '[12:00:01] [Server thread/INFO]: Stopping server'; exit 0; fi
  echo "[12:00:01] [Server thread/INFO]: got $line"
done
exit 3"#,
            r#"[Console]::WriteLine($DONE)
while ($null -ne ($line = [Console]::ReadLine())) {
  if ($line -eq 'stop') { [Console]::WriteLine('[12:00:01] [Server thread/INFO]: Stopping server'); exit 0 }
  [Console]::WriteLine("[12:00:01] [Server thread/INFO]: got $line")
}
exit 3"#,
        )
    }

    fn make_server(oreyard: &Oreyard, name: &str) -> Server {
        let config = ServerConfig {
            kind: ServerKind::Paper,
            version: String::from("26.3"),
            memory_mb: 1024,
            java: 21,
            title: None,
            backups: Default::default(),
        };
        let dir = oreyard.server_dir(name);
        fs::create_dir_all(&dir).unwrap();
        config.save(&dir.join(CONFIG_FILE)).unwrap();
        Server {
            name: name.to_string(),
            config,
            running: false,
        }
    }

    fn states(events: &[ServerEvent]) -> Vec<ServerState> {
        events
            .iter()
            .filter_map(|event| match event {
                ServerEvent::State(state) => Some(*state),
                ServerEvent::Line(_) => None,
            })
            .collect()
    }

    fn lines(events: &[ServerEvent]) -> Vec<&str> {
        events
            .iter()
            .filter_map(|event| match event {
                ServerEvent::Line(line) => Some(line.as_str()),
                ServerEvent::State(_) => None,
            })
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn an_unsafe_java_runs_without_its_bug() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let server = make_server(&oreyard, "survival");
        for safe in [true, false] {
            let java = Java {
                safe,
                ..fake_java(temp.path(), "java", r#"echo "$@""#, "")
            };
            let process = oreyard.start_server(&server, &java).unwrap();
            let events: Vec<ServerEvent> = process.events().collect();
            let options = lines(&events).join(" ");
            assert_eq!(options.contains("-XX:-UseBASE64Intrinsics"), !safe);
            assert!(options.ends_with("-jar server.jar nogui"), "{options}");
        }
    }

    #[test]
    fn runs_until_stop_and_removes_the_lock() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let server = make_server(&oreyard, "survival");
        let java = server_java(temp.path());

        let process = oreyard.start_server(&server, &java).unwrap();
        assert_eq!(oreyard.running_pid("survival"), Some(process.pid()));

        // A second start is refused while the first runs.
        let second = oreyard.start_server(&server, &java).err().unwrap();
        assert!(matches!(second, Error::AlreadyRunning { .. }), "{second}");

        let console = process.console();
        let mut events = Vec::new();
        for event in process.events() {
            // Once it's ready, type a command, then stop it.
            if event == ServerEvent::State(ServerState::Running) {
                console.send("list").unwrap();
                console.stop().unwrap();
            }
            events.push(event);
        }

        use ServerState::*;
        assert_eq!(states(&events), [Starting, Running, Stopping, Stopped]);
        assert_eq!(
            lines(&events),
            [
                DONE,
                "[12:00:01] [Server thread/INFO]: got list",
                "[12:00:01] [Server thread/INFO]: Stopping server",
            ]
        );
        assert_eq!(console.state(), Stopped);
        assert_eq!(oreyard.running_pid("survival"), None);
        assert!(!oreyard.server_dir("survival").join(LOCK_FILE).exists());
    }

    #[test]
    fn stop_lost_during_startup_is_sent_again() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let server = make_server(&oreyard, "slow");
        // Like Paper 26.3: the first line typed while starting is swallowed.
        let java = fake_java(
            temp.path(),
            "slow-java",
            r#"read swallowed
echo "$DONE"
while read line; do [ "$line" = stop ] && exit 0; done
exit 3"#,
            r#"$null = [Console]::ReadLine()
[Console]::WriteLine($DONE)
while ($null -ne ($line = [Console]::ReadLine())) { if ($line -eq 'stop') { exit 0 } }
exit 3"#,
        );

        let process = oreyard.start_server(&server, &java).unwrap();
        process.console().stop().unwrap();
        assert_eq!(process.wait(), ServerState::Stopped);
    }

    #[test]
    fn ending_without_stop_is_a_crash() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let server = make_server(&oreyard, "broken");
        let java = fake_java(
            temp.path(),
            "crash-java",
            "echo 'Exception in thread main' >&2\nexit 1",
            "[Console]::Error.WriteLine('Exception in thread main')\nexit 1",
        );

        let process = oreyard.start_server(&server, &java).unwrap();
        let events: Vec<_> = process.events().collect();
        // Error output arrives too.
        assert_eq!(lines(&events), ["Exception in thread main"]);
        assert_eq!(
            states(&events),
            [
                ServerState::Starting,
                ServerState::Crashed { code: Some(1) }
            ]
        );
        assert_eq!(oreyard.running_pid("broken"), None);
    }

    #[test]
    fn chat_does_not_look_like_the_server() {
        assert_eq!(log_message(DONE), r#"Done (0.1s)! For help, type "help""#);
        assert_eq!(
            log_message("[12:00:00] [Server thread/INFO]: <Steve> Stopping server"),
            "<Steve> Stopping server"
        );
        assert_eq!(log_message("no prefix"), "no prefix");
    }

    #[test]
    fn stale_lock_is_not_running() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let server = make_server(&oreyard, "crashed");
        let lock = oreyard.server_dir("crashed").join(LOCK_FILE);

        // A PID that doesn't exist (Linux PIDs stay below 2^22).
        fs::write(&lock, "4999999\n").unwrap();
        assert_eq!(oreyard.running_pid("crashed"), None);
        // PID 1 exists but is not this server.
        fs::write(&lock, "1\n").unwrap();
        assert_eq!(oreyard.running_pid("crashed"), None);

        // Starting replaces the stale lock.
        let process = oreyard
            .start_server(&server, &server_java(temp.path()))
            .unwrap();
        process.console().stop().unwrap();
        assert_eq!(process.wait(), ServerState::Stopped);
    }
}
