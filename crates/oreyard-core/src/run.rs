//! Running a server: the lock file that marks it as running, starting Java, and its console.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};

use crate::error::{Error, Result};
use crate::java::Java;
use crate::server::Server;
use crate::{JAR_FILE, Oreyard};

/// The file in a server folder that holds the running server's process ID (PID).
pub const LOCK_FILE: &str = "oreyard.lock";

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

    /// Starts a server's Java. Its output goes straight to this program's terminal; commands go
    /// in through [`ServerProcess::console`]. The lock file exists for exactly as long as the
    /// returned [`ServerProcess`] does.
    pub fn start_server(&self, server: &Server, java: &Java) -> Result<ServerProcess> {
        let dir = self.server_dir(&server.name);
        let mut lock = Lock::claim(&dir, &server.name)?;

        let memory = format!("{}M", server.config.memory_mb);
        let mut child = Command::new(&java.path)
            .arg(format!("-Xms{memory}"))
            .arg(format!("-Xmx{memory}"))
            .args(["-jar", JAR_FILE, "nogui"])
            .current_dir(&dir)
            .stdin(Stdio::piped())
            // Its own process group: Ctrl+C in the terminal reaches Oreyard but not Java, so
            // Oreyard decides how the server stops (by typing `stop`), never the terminal.
            .process_group(0)
            .spawn()
            .map_err(|source| Error::Start {
                path: java.path.clone(),
                source,
            })?;

        let stdin = child.stdin.take().expect("stdin was set to piped");
        lock.set_pid(child.id());
        Ok(ServerProcess {
            child,
            console: Console {
                stdin: Arc::new(Mutex::new(stdin)),
            },
            _lock: lock,
        })
    }
}

/// A server whose Java is running.
pub struct ServerProcess {
    child: Child,
    console: Console,
    /// Removes the lock file when the `ServerProcess` goes away.
    _lock: Lock,
}

impl ServerProcess {
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// A handle for typing commands into the server. Clone it to use it from other threads.
    pub fn console(&self) -> Console {
        self.console.clone()
    }

    /// Waits until the server has stopped, then removes the lock file.
    pub fn wait(mut self) -> Result<ExitStatus> {
        self.child.wait().map_err(Error::Process)
    }
}

/// Types commands into a running server's console.
///
/// `Arc` lets several threads own the same console (the keyboard reader and the Ctrl+C
/// handler); `Mutex` makes sure only one of them writes at a time, so lines never mix.
#[derive(Clone)]
pub struct Console {
    stdin: Arc<Mutex<ChildStdin>>,
}

impl Console {
    /// Sends one command, e.g. `"stop"` or `"say hello"`.
    pub fn send(&self, command: &str) -> Result<()> {
        // A panic in another thread while holding the lock doesn't make the pipe unusable.
        let mut stdin = self
            .stdin
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        writeln!(stdin, "{command}")
            .and_then(|()| stdin.flush())
            .map_err(|_| Error::ConsoleClosed)
    }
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
    let proc = PathBuf::from(format!("/proc/{pid}"));
    if !proc.exists() {
        return false;
    }
    let cwd = fs::read_link(proc.join("cwd")).ok();
    let server_dir = fs::canonicalize(server_dir).ok();
    if cwd.is_some() && cwd == server_dir {
        return true;
    }
    let exe = fs::read_link(proc.join("exe")).ok();
    exe.is_some() && exe == fs::read_link("/proc/self/exe").ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::java::JavaSource;
    use crate::server::{CONFIG_FILE, ServerConfig, ServerKind};
    use std::os::unix::fs::PermissionsExt;

    /// A pretend `java` that behaves like a server console: it runs until it reads `stop`.
    fn fake_java(dir: &Path) -> Java {
        let path = dir.join("fake-java");
        let script =
            "#!/bin/sh\nwhile read line; do [ \"$line\" = stop ] && exit 0; done\nexit 3\n";
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        Java {
            path,
            major: 21,
            source: JavaSource::System,
        }
    }

    fn make_server(oreyard: &Oreyard, name: &str) -> Server {
        let config = ServerConfig {
            kind: ServerKind::Paper,
            version: String::from("26.3"),
            memory_mb: 1024,
            java: 21,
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

    #[test]
    fn runs_until_stop_and_removes_the_lock() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let server = make_server(&oreyard, "survival");
        let java = fake_java(temp.path());

        let process = oreyard.start_server(&server, &java).unwrap();
        assert_eq!(oreyard.running_pid("survival"), Some(process.pid()));

        // A second start is refused while the first runs.
        let second = oreyard.start_server(&server, &java).err().unwrap();
        assert!(matches!(second, Error::AlreadyRunning { .. }), "{second}");

        process.console().send("stop").unwrap();
        assert!(process.wait().unwrap().success());
        assert_eq!(oreyard.running_pid("survival"), None);
        assert!(!oreyard.server_dir("survival").join(LOCK_FILE).exists());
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
            .start_server(&server, &fake_java(temp.path()))
            .unwrap();
        process.console().send("stop").unwrap();
        assert!(process.wait().unwrap().success());
    }
}
