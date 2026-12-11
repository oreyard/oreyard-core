//! Finding the right Java on this computer, and installing Eclipse Temurin when it is missing.

use std::collections::HashSet;
use std::env;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use crate::Oreyard;
use crate::catalog::{Catalog, JavaDownload};
use crate::error::{Error, Result};
use crate::platform;

/// A Java that can run a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Java {
    /// The `java` program itself.
    pub path: PathBuf,
    pub major: u32,
    pub source: JavaSource,
    /// Without the security bugs that Oreyard knows of (see [`is_safe`]).
    pub safe: bool,
}

/// Where a Java came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JavaSource {
    /// Already on this computer.
    System,
    /// Downloaded by Oreyard into its own `java/` folder.
    Oreyard,
}

/// The Java major version to download for a server that needs `needed`.
///
/// Temurin only keeps long-term-support (LTS) versions: 8, 11, 17, 21, 25, then one every four
/// versions. A server that needs a non-LTS version (Minecraft 1.17 asks for 16) gets the next
/// LTS up, which runs it fine.
pub fn java_to_install(needed: u32) -> u32 {
    match needed {
        0..=8 => 8,
        9..=11 => 11,
        12..=17 => 17,
        n => 17 + (n - 17).div_ceil(4) * 4,
    }
}

/// Does this version of Java have the fix for CVE-2026-114938 ("java4shell")? With it missing,
/// a stranger can take over the PC through the server, on some processors. Java 16 and older
/// never had that bug; of the rest, only the versions here were fixed.
/// <https://adoptium.net/news/2026/11/temurin-november-2026-cspu-java4shell>
fn is_safe(version: &[u32]) -> bool {
    let fixed: &[u32] = match version.first() {
        Some(17) => &[17, 0, 21, 1],
        Some(21) => &[21, 0, 13, 1],
        Some(25) => &[25, 0, 5, 1],
        Some(27) => &[27, 0, 1, 1],
        Some(major) => return *major <= 16 || *major >= 28,
        None => return false,
    };
    version >= fixed
}

/// Turns off the part of Java that the bug in [`is_safe`] is in, for a Java without the fix.
pub(crate) const WITHOUT_THE_BUG: &str = "-XX:-UseBASE64Intrinsics";

/// What Java's program is called.
const JAVA: &str = if cfg!(windows) { "java.exe" } else { "java" };

impl Oreyard {
    /// The folder holding the Java versions Oreyard downloaded, each in a folder of its own.
    pub fn java_dir(&self) -> PathBuf {
        self.root.join("java")
    }

    /// A Java for a server that needs Java `needed`. If there's no safe one here yet, `install`
    /// gets the version it's asked for; if that fails (no internet), an older one will do, and
    /// [`Oreyard::start_server`] turns off the part of it that isn't safe.
    pub fn java_for<E>(
        &self,
        needed: u32,
        install: impl FnOnce(u32) -> std::result::Result<Java, E>,
    ) -> std::result::Result<Java, E> {
        let mut unsafe_one = None;
        for java in self.javas(needed) {
            if java.safe {
                return Ok(java);
            }
            unsafe_one.get_or_insert(java);
        }
        install(java_to_install(needed)).or_else(|error| unsafe_one.ok_or(error))
    }

    /// Every Java here that can run a server needing Java `needed`, the best first: the ones
    /// Oreyard installed, then the system's.
    ///
    /// It must be exactly that major version, or the LTS that [`java_to_install`] would pick.
    /// "Newer is fine" is not safe: old Minecraft versions break on newer Java.
    fn javas(&self, needed: u32) -> impl Iterator<Item = Java> {
        let wanted = [needed, java_to_install(needed)];
        let check = move |path: PathBuf, source| {
            let version = java_version(&path)?;
            let major = version[0];
            wanted.contains(&major).then(|| Java {
                safe: is_safe(&version),
                path,
                major,
                source,
            })
        };
        let mut ours: Vec<Java> = programs_in(&self.java_dir())
            .into_iter()
            .filter_map(|path| check(path, JavaSource::Oreyard))
            .collect();
        ours.sort_by_key(|java| java.major != needed);
        // The system's are only tried once Oreyard's own turn out not to do.
        let system = std::iter::once_with(system_java_candidates)
            .flatten()
            .filter_map(move |path| check(path, JavaSource::System));
        ours.into_iter().chain(system)
    }

    /// Downloads and unpacks a Temurin Java into a folder of its own in `java/`.
    /// `on_progress(bytes_so_far)` follows the download; unpacking comes after it.
    pub fn install_java(
        &self,
        download: &JavaDownload,
        catalog: &Catalog,
        on_progress: impl FnMut(u64),
    ) -> Result<Java> {
        let java_dir = self.java_dir();
        fs::create_dir_all(&java_dir).map_err(|source| Error::Write {
            path: java_dir.clone(),
            source,
        })?;

        let major = download.major;
        let installed = |path: &Path| {
            let version = java_version(path).filter(|version| version[0] == major)?;
            Some(Java {
                path: path.to_path_buf(),
                major,
                source: JavaSource::Oreyard,
                safe: is_safe(&version),
            })
        };
        // A folder for each release: an older one may be running a server right now.
        let dest = java_dir.join(folder_name(&download.release));
        let java_path = dest.join("bin").join(JAVA);
        // A leftover folder that doesn't hold a working Java is replaced.
        if dest.exists() && installed(&java_path).is_none() {
            fs::remove_dir_all(&dest).map_err(|source| Error::Write {
                path: dest.clone(),
                source,
            })?;
        }

        if !dest.exists() {
            let archive = java_dir.join(format!(".download-{major}"));
            let unpacking = java_dir.join(format!(".unpacking-{major}"));
            let result = catalog
                .download_file(&download.url, &download.checksum, &archive, on_progress)
                .and_then(|()| unpack_java(&archive, &unpacking, &dest));
            let _ = fs::remove_file(&archive);
            let _ = fs::remove_dir_all(&unpacking);
            result?;
        }

        // Prove it runs before calling it installed.
        let java = installed(&java_path).ok_or(Error::JavaDoesNotRun { path: java_path })?;
        if java.safe {
            self.remove_unsafe_javas(major);
        }
        Ok(java)
    }

    /// Removes the unsafe Javas that Oreyard once installed, now that there's a safe one. Not
    /// while a server is on: it may be using one.
    fn remove_unsafe_javas(&self, major: u32) {
        let Ok(servers) = self.list_servers() else {
            return;
        };
        if servers
            .iter()
            .any(|server| self.running_pid(&server.name).is_some())
        {
            return;
        }
        for path in programs_in(&self.java_dir()) {
            let unsafe_one = java_version(&path)
                .is_some_and(|version| version[0] == major && !is_safe(&version));
            // `java/<version>/bin/java`
            if unsafe_one && let Some(folder) = path.parent().and_then(Path::parent) {
                let _ = fs::remove_dir_all(folder);
            }
        }
    }
}

/// The folder for a release: "jdk-25.0.5.1+2" goes into `jdk-25.0.5.1-2/`.
fn folder_name(release: &str) -> String {
    release
        .chars()
        .map(|c| match c {
            '0'..='9' | 'a'..='z' | 'A'..='Z' | '.' | '-' => c,
            _ => '-',
        })
        .collect()
}

/// The Javas in a folder that has each of them in a folder of its own, the newest first as far
/// as their names tell.
fn programs_in(folder: &Path) -> Vec<PathBuf> {
    let mut programs: Vec<PathBuf> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        // `.unpacking-25`: not finished.
        .filter(|path| {
            !path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with('.'))
        })
        .map(|path| path.join("bin").join(JAVA))
        .filter(|path| path.is_file())
        .collect();
    programs.sort();
    programs.reverse();
    programs
}

/// Unpacks a Temurin download into `unpacking/`, then moves its single top folder
/// (e.g. `jdk-25.0.5.1+2-jre/`) to `dest`.
fn unpack_java(archive: &Path, unpacking: &Path, dest: &Path) -> Result<()> {
    let unpack_error = |source| Error::Unpack {
        path: archive.to_path_buf(),
        source,
    };
    let _ = fs::remove_dir_all(unpacking);
    extract(archive, unpacking).map_err(unpack_error)?;

    let mut top: Vec<PathBuf> = fs::read_dir(unpacking)
        .map_err(unpack_error)?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .collect();
    let root = match top.len() {
        1 if top[0].is_dir() => top.remove(0),
        _ => unpacking.to_path_buf(),
    };
    platform::rename(&root, dest).map_err(|source| Error::Write {
        path: dest.to_path_buf(),
        source,
    })
}

/// Unpacks an archive: a `.tar.gz`. Entries that would land outside `into` are refused, so a
/// bad archive can't write anywhere else.
#[cfg(not(windows))]
fn extract(archive: &Path, into: &Path) -> io::Result<()> {
    tar::Archive::new(flate2::read::GzDecoder::new(File::open(archive)?)).unpack(into)
}

/// Unpacks an archive: a `.zip`, on Windows. Entries that would land outside `into` are
/// refused, so a bad archive can't write anywhere else.
#[cfg(windows)]
fn extract(archive: &Path, into: &Path) -> io::Result<()> {
    zip::ZipArchive::new(File::open(archive)?)
        .and_then(|mut zip| zip.extract(into))
        .map_err(io::Error::other)
}

/// Every `java` program worth trying, in order: `$JAVA_HOME`, each folder on `$PATH`, then
/// the folders Java is usually installed in. The same program reached by two paths (symlinks)
/// is listed once.
fn system_java_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(home) = env::var_os("JAVA_HOME") {
        candidates.push(PathBuf::from(home).join("bin").join(JAVA));
    }
    if let Some(path) = env::var_os("PATH") {
        candidates.extend(env::split_paths(&path).map(|dir| dir.join(JAVA)));
    }
    for folder in java_folders() {
        candidates.extend(programs_in(&folder));
    }

    let mut seen = HashSet::new();
    candidates
        .into_iter()
        .filter(|path| path.is_file())
        .filter(|path| seen.insert(fs::canonicalize(path).unwrap_or_else(|_| path.clone())))
        .collect()
}

/// The folders Java is usually installed in, each version in a folder of its own.
#[cfg(not(windows))]
fn java_folders() -> Vec<PathBuf> {
    vec![PathBuf::from("/usr/lib/jvm")]
}

/// The folders Java is usually installed in, each version in a folder of its own: on Windows,
/// one for each company that makes a Java.
#[cfg(windows)]
fn java_folders() -> Vec<PathBuf> {
    let Some(programs) = env::var_os("ProgramFiles") else {
        return Vec::new();
    };
    [
        "Eclipse Adoptium",
        "Java",
        "Microsoft",
        "Zulu",
        "Amazon Corretto",
        "BellSoft",
    ]
    .map(|maker| PathBuf::from(&programs).join(maker))
    .into()
}

/// Runs `java -version` and returns its version, or `None` if it doesn't run.
fn java_version(java: &Path) -> Option<Vec<u32>> {
    let output = platform::command(java).arg("-version").output().ok()?;
    // Java prints its version to stderr, not stdout.
    let text = String::from_utf8_lossy(&output.stderr);
    // Windows still has 32-bit Javas around, which can't give a server enough memory.
    if cfg!(windows) && !text.contains("64-Bit") {
        return None;
    }
    parse_java_version(&text)
}

/// Reads the version from `java -version` output: `openjdk version "21.0.5"` is 21, 0, 5. There
/// is always at least the major version. Java 8 and older call themselves "1.8.0_402", so a
/// leading "1." is skipped.
fn parse_java_version(output: &str) -> Option<Vec<u32>> {
    let start = output.find("version \"")? + "version \"".len();
    let rest = &output[start..];
    let version = &rest[..rest.find('"')?];
    let mut numbers: Vec<u32> = version
        .split(|c: char| !c.is_ascii_digit())
        .map_while(|number| number.parse().ok())
        .collect();
    if numbers.len() > 1 && numbers[0] == 1 {
        numbers.remove(0);
    }
    (!numbers.is_empty()).then_some(numbers)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::platform::write_program;

    /// A pretend `java` that prints a version, like the real one does.
    #[cfg(unix)]
    fn fake_java_script(version: &str) -> String {
        format!("#!/bin/sh\necho 'openjdk version \"{version}\" 2026-10-21' >&2\n")
    }

    #[test]
    fn reads_java_versions() {
        let cases: [(&str, &[u32]); 6] = [
            ("openjdk version \"21.0.5\" 2024-10-15", &[21, 0, 5]),
            ("openjdk version \"17.0.21.1\" 2026-11-17", &[17, 0, 21, 1]),
            ("java version \"1.8.0_402\"", &[8, 0, 402]),
            ("openjdk version \"25-ea\" 2025-09-16", &[25]),
            (
                "Picked up JAVA_TOOL_OPTIONS: -Xmx1g\nopenjdk version \"11.0.2\"",
                &[11, 0, 2],
            ),
            ("command not found", &[]),
        ];
        for (output, version) in cases {
            let found = parse_java_version(output).unwrap_or_default();
            assert_eq!(found, version, "{output}");
        }
    }

    #[test]
    fn knows_which_java_is_safe() {
        let safe = |version: &str| {
            is_safe(&parse_java_version(&format!("openjdk version \"{version}\"")).unwrap())
        };
        for version in [
            "1.8.0_402",
            "11.0.2",
            "16.0.2",
            "17.0.21.1",
            "17.0.22",
            "21.0.13.1",
            "21.0.14",
            "25.0.5.1",
            "25.1",
            "27.0.1.1",
            "28",
            "29.0.3",
        ] {
            assert!(safe(version), "{version}");
        }
        for version in [
            "17", "17.0.9", "17.0.21", "18.0.2", "21-ea", "21.0.13", "24.0.2", "25.0.5", "26.0.2",
            "27",
        ] {
            assert!(!safe(version), "{version}");
        }
    }

    #[test]
    fn installs_lts_versions_only() {
        let cases = [
            (8, 8),
            (11, 11),
            (16, 17),
            (17, 17),
            (21, 21),
            (22, 25),
            (25, 25),
            (26, 29),
        ];
        for (needed, installed) in cases {
            assert_eq!(java_to_install(needed), installed, "needed {needed}");
        }
    }

    /// No such version exists, so the PC that runs the tests doesn't have it either.
    #[cfg(unix)]
    const NOWHERE: u32 = 99;

    /// `java/<folder>/bin/java` that says it's `version`.
    #[cfg(unix)]
    fn installed(oreyard: &Oreyard, folder: &str, version: &str) -> PathBuf {
        let path = oreyard.java_dir().join(folder).join("bin/java");
        write_program(&path, &fake_java_script(version));
        path
    }

    #[cfg(unix)]
    #[test]
    fn finds_java_oreyard_installed() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        installed(&oreyard, "25", "25.0.6");
        // 0.1.4 and older called the folder just "17".
        let path = installed(&oreyard, "17", "17.0.22");

        // Minecraft 1.17 asks for Java 16; the installed 17 is the right fallback.
        let java = oreyard.java_for(16, |_| Err("nothing to install")).unwrap();
        assert_eq!(java.path, path);
        assert_eq!(java.major, 17);
        assert_eq!(java.source, JavaSource::Oreyard);
        assert!(java.safe);
    }

    #[cfg(unix)]
    #[test]
    fn an_unsafe_java_is_the_last_resort() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let old = installed(&oreyard, "18", "18.0.2");

        // A safe one gets installed instead,
        let new = Java {
            path: PathBuf::from("new"),
            major: 21,
            source: JavaSource::Oreyard,
            safe: true,
        };
        let got = oreyard.java_for(18, |major| {
            assert_eq!(major, 21);
            Ok::<_, &str>(new.clone())
        });
        // (unless the PC running this test has a safe 21 itself)
        assert!(got.unwrap().safe);

        // and without internet, the old one has to do.
        let without = oreyard.java_for(18, |_| Err("no internet")).unwrap();
        assert!(without.safe || without.path == old, "{without:?}");

        assert_eq!(
            oreyard.java_for(NOWHERE, |_| Err("no internet")),
            Err("no internet")
        );
    }

    #[cfg(unix)]
    #[test]
    fn removes_unsafe_javas_of_that_version() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let old = installed(&oreyard, "21", "21.0.13");
        let new = installed(&oreyard, "jdk-21.0.13.1-2", "21.0.13.1");
        let other = installed(&oreyard, "17", "17.0.9");
        oreyard.remove_unsafe_javas(21);
        assert!(!old.exists() && new.exists() && other.exists());
    }

    #[cfg(unix)]
    #[test]
    fn unpacks_temurin_layout() {
        let temp = tempfile::tempdir().unwrap();

        // Build a small archive shaped like Temurin's: one top folder holding bin/java.
        let source = temp.path().join("source/jdk-21.0.5+11-jre/bin/java");
        write_program(&source, &fake_java_script("21.0.5"));
        let archive = temp.path().join("java.tar.gz");
        let gz = flate2::write::GzEncoder::new(
            File::create(&archive).unwrap(),
            flate2::Compression::fast(),
        );
        let mut tar = tar::Builder::new(gz);
        tar.append_dir_all(
            "jdk-21.0.5+11-jre",
            temp.path().join("source/jdk-21.0.5+11-jre"),
        )
        .unwrap();
        tar.into_inner().unwrap().finish().unwrap();

        let dest = temp.path().join("java/21");
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        unpack_java(&archive, &temp.path().join("java/.unpacking-21"), &dest).unwrap();

        // Other tests may have kept the new file busy for a moment (see `write_program`).
        let java = dest.join("bin/java");
        let version = (0..50).find_map(|_| {
            java_version(&java).or_else(|| {
                std::thread::sleep(std::time::Duration::from_millis(20));
                None
            })
        });
        assert_eq!(version, Some(vec![21, 0, 5]));
    }

    #[cfg(windows)]
    #[test]
    fn unpacks_temurin_layout() {
        use std::io::Write;

        // A small archive shaped like Temurin's: one top folder holding bin/java.exe.
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("java.zip");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        zip.start_file(
            "jdk-21.0.5+11-jre/bin/java.exe",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(b"a program").unwrap();
        zip.finish().unwrap();

        let dest = temp.path().join("java/21");
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        unpack_java(&archive, &temp.path().join("java/.unpacking-21"), &dest).unwrap();
        assert_eq!(
            fs::read_to_string(dest.join("bin").join(JAVA)).unwrap(),
            "a program"
        );
    }
}
