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

/// What Java's program is called.
const JAVA: &str = if cfg!(windows) { "java.exe" } else { "java" };

impl Oreyard {
    /// The folder holding the Java versions Oreyard downloaded: `java/<major>/`.
    pub fn java_dir(&self) -> PathBuf {
        self.root.join("java")
    }

    /// Finds a Java for a server that needs Java `needed`: one Oreyard installed earlier, or
    /// one already on the system.
    ///
    /// It must be exactly that major version, or the LTS that [`java_to_install`] would pick.
    /// "Newer is fine" is not safe: old Minecraft versions break on newer Java.
    pub fn find_java(&self, needed: u32) -> Option<Java> {
        let wanted = [needed, java_to_install(needed)];

        for major in wanted {
            let path = self
                .java_dir()
                .join(major.to_string())
                .join("bin")
                .join(JAVA);
            if path.is_file() && java_major(&path) == Some(major) {
                return Some(Java {
                    path,
                    major,
                    source: JavaSource::Oreyard,
                });
            }
        }

        system_java_candidates().into_iter().find_map(|path| {
            let major = java_major(&path)?;
            wanted.contains(&major).then_some(Java {
                path,
                major,
                source: JavaSource::System,
            })
        })
    }

    /// Downloads and unpacks a Temurin Java into `java/<major>/`.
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
        let dest = java_dir.join(major.to_string());
        let java_path = dest.join("bin").join(JAVA);
        // A leftover folder that doesn't hold a working Java is replaced.
        if dest.exists() && java_major(&java_path) != Some(major) {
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
        match java_major(&java_path) {
            Some(found) if found == major => Ok(Java {
                path: java_path,
                major,
                source: JavaSource::Oreyard,
            }),
            _ => Err(Error::JavaDoesNotRun { path: java_path }),
        }
    }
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
        if let Ok(entries) = fs::read_dir(folder) {
            let mut jvms: Vec<PathBuf> = entries
                .filter_map(|entry| entry.ok().map(|e| e.path().join("bin").join(JAVA)))
                .collect();
            jvms.sort();
            candidates.extend(jvms);
        }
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

/// Runs `java -version` and returns its major version, or `None` if it doesn't run.
fn java_major(java: &Path) -> Option<u32> {
    let output = platform::command(java).arg("-version").output().ok()?;
    // Java prints its version to stderr, not stdout.
    let text = String::from_utf8_lossy(&output.stderr);
    // Windows still has 32-bit Javas around, which can't give a server enough memory.
    if cfg!(windows) && !text.contains("64-Bit") {
        return None;
    }
    parse_java_major(&text)
}

/// Reads the major version from `java -version` output, e.g. `openjdk version "21.0.5"` is 21.
/// Java 8 and older call themselves "1.8.0_402", so a leading "1." is skipped.
fn parse_java_major(output: &str) -> Option<u32> {
    let start = output.find("version \"")? + "version \"".len();
    let rest = &output[start..];
    let version = &rest[..rest.find('"')?];
    let mut numbers = version.split(|c: char| !c.is_ascii_digit());
    let first: u32 = numbers.next()?.parse().ok()?;
    if first == 1 {
        numbers.next()?.parse().ok()
    } else {
        Some(first)
    }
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
        let cases = [
            ("openjdk version \"21.0.5\" 2024-10-15", Some(21)),
            ("openjdk version \"17.0.21.1\" 2026-11-17", Some(17)),
            ("java version \"1.8.0_402\"", Some(8)),
            ("openjdk version \"25-ea\" 2025-09-16", Some(25)),
            (
                "Picked up JAVA_TOOL_OPTIONS: -Xmx1g\nopenjdk version \"11.0.2\"",
                Some(11),
            ),
            ("command not found", None),
        ];
        for (output, major) in cases {
            assert_eq!(parse_java_major(output), major, "{output}");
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

    #[cfg(unix)]
    #[test]
    fn finds_java_oreyard_installed() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let path = oreyard.java_dir().join("17/bin/java");
        write_program(&path, &fake_java_script("17.0.9"));

        // Minecraft 1.17 asks for Java 16; the installed 17 is the right fallback.
        let java = oreyard.find_java(16).unwrap();
        assert_eq!(java.path, path);
        assert_eq!(java.major, 17);
        assert_eq!(java.source, JavaSource::Oreyard);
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
        let major = (0..50).find_map(|_| {
            java_major(&java).or_else(|| {
                std::thread::sleep(std::time::Duration::from_millis(20));
                None
            })
        });
        assert_eq!(major, Some(21));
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
