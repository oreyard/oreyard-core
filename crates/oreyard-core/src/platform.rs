//! What differs between Linux and Windows: starting programs, asking about running ones, and
//! moving files.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{fs, io};

/// Windows: don't open a black console window for the program.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A program to start. It never shows a window of its own.
pub(crate) fn command(program: impl AsRef<OsStr>) -> Command {
    #[cfg_attr(not(windows), expect(unused_mut))]
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Keeps Ctrl+C in a terminal away from a program Oreyard starts there.
pub(crate) fn away_from_ctrl_c(command: &mut Command) {
    // Its own process group. On Windows, having no window (see [`command`]) already does it.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = command;
}

/// Options every server's Java gets. On Windows, Java would otherwise write (and read) its
/// console in the PC's old character set, which breaks names and chat in most languages.
/// The `sun.` ones are the same thing for Java 8 to 18.
pub(crate) const JAVA_OPTIONS: &[&str] = if cfg!(windows) {
    &[
        "-Dfile.encoding=UTF-8",
        "-Dstdin.encoding=UTF-8",
        "-Dstdout.encoding=UTF-8",
        "-Dstderr.encoding=UTF-8",
        "-Dsun.stdout.encoding=UTF-8",
        "-Dsun.stderr.encoding=UTF-8",
    ]
} else {
    &[]
};

/// A running program.
pub(crate) struct Program {
    /// The folder it works in.
    pub folder: Option<PathBuf>,
    /// The file it was started from.
    pub file: Option<PathBuf>,
}

/// The running program with this process ID, if there is one.
#[cfg(target_os = "linux")]
pub(crate) fn program(pid: u32) -> Option<Program> {
    let proc = PathBuf::from(format!("/proc/{pid}"));
    proc.exists().then(|| Program {
        folder: fs::read_link(proc.join("cwd")).ok(),
        file: fs::read_link(proc.join("exe")).ok(),
    })
}

/// The running program with this process ID, if there is one.
#[cfg(not(target_os = "linux"))]
pub(crate) fn program(pid: u32) -> Option<Program> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    let pid = Pid::from_u32(pid);
    let mut system = System::new().ok()?;
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing()
            .with_cwd(UpdateKind::Always)
            .with_exe(UpdateKind::Always),
    );
    system.process(pid).map(|process| Program {
        folder: process.cwd().map(Path::to_path_buf),
        file: process.exe().map(Path::to_path_buf),
    })
}

/// The file this program was started from, as [`program`] gives it.
pub(crate) fn this_program() -> Option<PathBuf> {
    program(std::process::id())?.file
}

/// Moves a file or folder. On Windows, the virus scanner often holds new files open for a
/// moment, and moving them fails until it's done: this waits for it, a few seconds at most.
pub(crate) fn rename(from: &Path, to: &Path) -> io::Result<()> {
    let mut tries = 0;
    loop {
        match fs::rename(from, to) {
            Err(error)
                if cfg!(windows)
                    && error.kind() == io::ErrorKind::PermissionDenied
                    && tries < 20 =>
            {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            result => return result,
        }
    }
}

/// Does another program hold this file locked? (Minecraft locks `session.lock` in the world it
/// has open.)
#[cfg(target_os = "linux")]
pub(crate) fn is_locked(file: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;

    let (Ok(meta), Ok(locks)) = (fs::metadata(file), fs::read_to_string("/proc/locks")) else {
        return false;
    };
    // "1: POSIX  ADVISORY  WRITE 4242 103:02:1966081 0 EOF": which file is after the last `:`.
    let inode = meta.ino().to_string();
    locks.lines().any(|lock| {
        lock.split_whitespace()
            .any(|part| part.matches(':').count() == 2 && part.rsplit(':').next() == Some(&inode))
    })
}

/// Does another program hold this file locked? (Minecraft locks `session.lock` in the world it
/// has open.)
#[cfg(windows)]
pub(crate) fn is_locked(file: &Path) -> bool {
    /// "The process cannot access the file because another process has locked a portion of it."
    const ERROR_LOCK_VIOLATION: i32 = 33;
    fs::read(file).is_err_and(|error| error.raw_os_error() == Some(ERROR_LOCK_VIOLATION))
}

/// Not known on other systems.
#[cfg(not(any(target_os = "linux", windows)))]
pub(crate) fn is_locked(_file: &Path) -> bool {
    false
}

/// For tests in every module: writes a small program that can be started right away.
///
/// A shell writes the file, not this process. Linux refuses to start a file that anything
/// still has open for writing ("Text file busy"), and whatever this process has open is for a
/// moment also open in every program the other tests start.
#[cfg(all(test, unix))]
pub(crate) fn write_program(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let status = Command::new("sh")
        .args(["-c", r#"printf %s "$2" > "$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .arg(text)
        .status()
        .unwrap();
    assert!(status.success());
}
