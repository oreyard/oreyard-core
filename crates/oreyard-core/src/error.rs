//! Everything that can go wrong in the core, as one error type.

use std::path::PathBuf;

use crate::server::ServerKind;

/// An error from the Oreyard core. Each variant's `#[error(...)]` line is the message users see.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("could not find your data folder (is $HOME set?)")]
    NoDataDir,

    #[error("{0}")]
    Playit(String),

    #[error("playit.gg wasn't approved")]
    LinkRefused,

    #[error("connecting to playit.gg was stopped")]
    LinkCancelled,

    #[error("could not read {}: {source}", path.display())]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },

    #[error("could not write {}: {source}", path.display())]
    Write {
        path: PathBuf,
        source: std::io::Error,
    },

    #[error("{} is not a valid oreyard.toml: {source}", path.display())]
    BadConfig {
        path: PathBuf,
        source: toml::de::Error,
    },

    #[error("could not turn the server settings into TOML: {0}")]
    Serialize(#[from] toml::ser::Error),

    #[error("request to {url} failed: {source}")]
    Http {
        url: String,
        // Boxed because `ureq::Error` is large, and every `Result` would carry its size.
        source: Box<ureq::Error>,
    },

    #[error("download from {url} broke off: {source}")]
    Download { url: String, source: std::io::Error },

    #[error("the download from {url} was damaged (checksum mismatch); try again")]
    ChecksumMismatch { url: String },

    #[error("{kind} has no release called \"{version}\" (Oreyard supports full releases only)")]
    UnknownVersion { kind: ServerKind, version: String },

    #[error("Paper {version} has no stable build yet; pick an older version")]
    NoStableBuild { version: String },

    #[error("Minecraft {version} has no server download")]
    NoServerJar { version: String },

    #[error("could not find the latest {0} version")]
    NoLatestVersion(ServerKind),

    #[error("\"{name}\" can't be a server name: {reason}")]
    InvalidName { name: String, reason: &'static str },

    #[error("a server called \"{name}\" already exists")]
    ServerExists { name: String },

    #[error("\"{name}\" still exists; delete it with `oreyard delete {name} --with-backups`")]
    ServerStillExists { name: String },

    #[error("Eclipse Temurin has no Java {major} download for this computer")]
    NoJavaDownload { major: u32 },

    #[error("Oreyard can't download Java for this processor ({0}) yet")]
    UnsupportedPlatform(String),

    #[error("there is no server called \"{name}\" (see `oreyard list`)")]
    NoSuchServer { name: String },

    #[error("\"{name}\" is running or busy (process {pid}); stop it first")]
    AlreadyRunning { name: String, pid: u32 },

    #[error("could not start {}: {source}", path.display())]
    Start {
        path: PathBuf,
        source: std::io::Error,
    },

    #[error("lost track of the server process: {0}")]
    Process(std::io::Error),

    #[error("the server is no longer reading commands")]
    ConsoleClosed,

    #[error("\"{name}\" has no world yet; run it once first")]
    NoWorld { name: String },

    #[error("\"{name}\" has no backup \"{backup}\" (see `oreyard restore {name}`)")]
    NoSuchBackup { name: String, backup: String },

    #[error("{} holds no world folders", path.display())]
    BadBackup { path: PathBuf },

    #[error("\"{name}\" isn't a Minecraft name: use 1 to 16 letters, digits or _")]
    InvalidPlayerName { name: String },

    #[error("no Minecraft account is called \"{name}\"; check the spelling")]
    NoSuchPlayer { name: String },

    #[error("{name} has to be playing for that, or the server has to be stopped")]
    AdminNotPlaying { name: String },

    #[error("{} is not a valid player list: {source}", path.display())]
    BadPlayerFile {
        path: PathBuf,
        source: serde_json::Error,
    },

    #[error("level-name \"{level}\" in server.properties is not a plain folder name")]
    BadLevelName { level: String },

    #[error("{} was installed but does not run", path.display())]
    JavaDoesNotRun { path: PathBuf },

    #[error("could not unpack {}: {source}", path.display())]
    Unpack {
        path: PathBuf,
        source: std::io::Error,
    },

    #[error("there's no Minecraft world in {}", path.display())]
    NoWorldThere { path: PathBuf },

    #[error(
        "that's a world from Minecraft Bedrock (phones and consoles), and a Java server can't open it"
    )]
    BedrockWorld,

    #[error(
        "that world is from a test version of Minecraft ({version}), which Oreyard doesn't have"
    )]
    TestVersionWorld { version: String },

    #[error("the world \"{title}\" is open in Minecraft; close it there first")]
    WorldInUse { title: String },

    #[error("{} isn't a picture Oreyard can read (use a PNG or JPG)", path.display())]
    BadPicture { path: PathBuf },
}

/// Shorthand: `Result<T>` in the core means `Result<T, Error>`.
pub type Result<T> = std::result::Result<T, Error>;
