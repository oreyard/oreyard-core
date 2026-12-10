//! Where server jars come from: Mojang's version data for Vanilla, PaperMC's Fill API for Paper.
//!
//! Checked against the live APIs on 2026-12-08:
//! - Mojang: <https://piston-meta.mojang.com/mc/game/version_manifest_v2.json>, then each
//!   version's own JSON, which has the server jar (with SHA-1) and the Java major version.
//! - Paper: <https://fill.papermc.io/v3/>. Its docs require a User-Agent naming the program
//!   and a contact URL, and say to use only STABLE builds.
//! - Java: Adoptium's API <https://api.adoptium.net/v3/> for Eclipse Temurin runtimes (JRE).

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use serde::Deserialize;
use sha1::Digest;

use crate::error::{Error, Result};
use crate::platform;
use crate::server::ServerKind;

const MOJANG_MANIFEST: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const PAPER_API: &str = "https://fill.papermc.io/v3/projects/paper";
const ADOPTIUM_API: &str = "https://api.adoptium.net/v3";
const MOJANG_PROFILES: &str = "https://api.mojang.com/users/profiles/minecraft";
const MOJANG_SESSIONS: &str = "https://sessionserver.mojang.com/session/minecraft/profile";
/// TLauncher's skins, by player name: where TLauncher itself gets them.
const TLAUNCHER_SKINS: &str = "https://auth.tlauncher.org/skin/profile/texture/login";
/// The SHA-256 of the skin TLauncher gives players who haven't picked one. Showing it would
/// make them all look the same.
const TLAUNCHER_DEFAULT_SKIN: &str =
    "c6caec3fb1e84c20a319354a82a7adaebedcd81e41e8a3263a3a2ec79ea841e2";
/// How long a skin may take: it's only a picture.
const SKIN_TIMEOUT: Duration = Duration::from_secs(20);
/// A skin is a few kB. Anything much bigger isn't one.
const MAX_SKIN_BYTES: u64 = 1024 * 1024;
const USER_AGENT: &str = concat!(
    "oreyard/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/oreyard/oreyard)"
);

/// A server jar ready to download: where it is, how to check it, and which Java it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerJar {
    pub kind: ServerKind,
    pub version: String,
    pub url: String,
    pub checksum: Checksum,
    /// Size in bytes, used for the progress bar.
    pub size: u64,
    /// The Java major version the server needs, e.g. 25.
    pub java: u32,
}

/// A Java runtime ready to download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JavaDownload {
    pub major: u32,
    /// Temurin's name for the release, e.g. "jdk-25.0.5.1+2".
    pub release: String,
    pub url: String,
    pub checksum: Checksum,
    /// Size in bytes, used for the progress bar.
    pub size: u64,
}

/// The expected hash of a download, as lowercase hex. Mojang publishes SHA-1, Paper SHA-256.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checksum {
    Sha1(String),
    Sha256(String),
}

/// Talks to Mojang and PaperMC. Keep one around: it reuses connections between requests.
pub struct Catalog {
    agent: ureq::Agent,
}

impl Default for Catalog {
    fn default() -> Self {
        Catalog::new()
    }
}

impl Catalog {
    pub fn new() -> Catalog {
        let config = ureq::Agent::config_builder()
            .user_agent(USER_AGENT)
            .timeout_connect(Some(Duration::from_secs(15)))
            .build();
        Catalog {
            agent: config.into(),
        }
    }

    /// The newest full release of a server type (never a snapshot or release candidate).
    pub fn latest_version(&self, kind: ServerKind) -> Result<String> {
        match kind {
            ServerKind::Vanilla => Ok(self.mojang_manifest()?.latest.release),
            ServerKind::Paper => {
                // Paper lists versions newest first, pre-releases included. Pick the newest
                // full release that already has a stable build.
                let list: PaperVersionList = self.get_json(&format!("{PAPER_API}/versions"))?;
                for entry in list.versions {
                    let id = entry.version.id;
                    if is_full_release(&id) && self.paper_stable_build(&id)?.is_some() {
                        return Ok(id);
                    }
                }
                Err(Error::NoLatestVersion(kind))
            }
        }
    }

    /// Every full release of Minecraft, newest first ("26.4", "26.3", … "1.0"), from
    /// Mojang's list. Snapshots and old betas are left out.
    pub fn release_versions(&self) -> Result<Vec<String>> {
        Ok(releases(self.mojang_manifest()?))
    }

    /// Finds the server jar for one version, checking that the version exists.
    pub fn find_jar(&self, kind: ServerKind, version: &str) -> Result<ServerJar> {
        match kind {
            ServerKind::Vanilla => self.vanilla_jar(version),
            ServerKind::Paper => self.paper_jar(version),
        }
    }

    /// Downloads a server jar to `dest`. See [`Catalog::download_file`].
    pub fn download(
        &self,
        jar: &ServerJar,
        dest: &Path,
        on_progress: impl FnMut(u64),
    ) -> Result<()> {
        self.download_file(&jar.url, &jar.checksum, dest, on_progress)
    }

    /// Downloads `url` to `dest`, checking its checksum. Calls `on_progress(bytes_so_far)` as
    /// it goes. Writes to `<dest>.part` first, so `dest` only ever holds a complete, checked file.
    pub fn download_file(
        &self,
        url: &str,
        checksum: &Checksum,
        dest: &Path,
        on_progress: impl FnMut(u64),
    ) -> Result<()> {
        let mut response = self.agent.get(url).call().map_err(|e| http_error(url, e))?;
        let mut body = response.body_mut().as_reader();

        let mut part = dest.as_os_str().to_owned();
        part.push(".part");
        let part = PathBuf::from(part);
        let mut file = File::create(&part).map_err(|source| Error::Write {
            path: part.clone(),
            source,
        })?;

        let result = copy_verified(&mut body, &mut file, checksum, on_progress, url, &part)
            .and_then(|()| {
                platform::rename(&part, dest).map_err(|source| Error::Write {
                    path: dest.to_path_buf(),
                    source,
                })
            });
        if result.is_err() {
            let _ = fs::remove_file(&part);
        }
        result
    }

    /// Finds Eclipse Temurin's Java runtime (JRE) of one major version for this computer.
    pub fn find_java(&self, major: u32) -> Result<JavaDownload> {
        let arch = match std::env::consts::ARCH {
            "x86_64" => "x64",
            "aarch64" => "aarch64",
            other => return Err(Error::UnsupportedPlatform(other.to_string())),
        };
        let os = if cfg!(windows) { "windows" } else { "linux" };
        let url = format!(
            "{ADOPTIUM_API}/assets/latest/{major}/hotspot?architecture={arch}&image_type=jre&os={os}&vendor=eclipse"
        );
        let assets: Vec<AdoptiumAsset> = self.get_json(&url)?;
        let asset = assets
            .into_iter()
            .next()
            .ok_or(Error::NoJavaDownload { major })?;
        let package = asset.binary.package;
        Ok(JavaDownload {
            major,
            release: asset.release_name,
            url: package.link,
            checksum: Checksum::Sha256(package.checksum),
            size: package.size,
        })
    }

    fn vanilla_jar(&self, version: &str) -> Result<ServerJar> {
        let unknown = || Error::UnknownVersion {
            kind: ServerKind::Vanilla,
            version: version.to_string(),
        };
        let manifest = self.mojang_manifest()?;
        let entry = manifest
            .versions
            .into_iter()
            .find(|v| v.id == version && v.kind == "release")
            .ok_or_else(unknown)?;

        let details: MojangVersion = self.get_json(&entry.url)?;
        let server = details.downloads.server.ok_or_else(|| Error::NoServerJar {
            version: version.to_string(),
        })?;
        Ok(ServerJar {
            kind: ServerKind::Vanilla,
            version: version.to_string(),
            url: server.url,
            checksum: Checksum::Sha1(server.sha1),
            size: server.size,
            // Very old versions don't say; they all ran on Java 8.
            java: details.java_version.map_or(8, |j| j.major_version),
        })
    }

    fn paper_jar(&self, version: &str) -> Result<ServerJar> {
        let unknown = || Error::UnknownVersion {
            kind: ServerKind::Paper,
            version: version.to_string(),
        };
        let info: PaperVersionEntry = self
            .get_json(&format!("{PAPER_API}/versions/{version}"))
            .map_err(|e| if is_not_found(&e) { unknown() } else { e })?;
        let build = self
            .paper_stable_build(version)?
            .ok_or_else(|| Error::NoStableBuild {
                version: version.to_string(),
            })?;
        let file = build
            .downloads
            .get("server:default")
            .ok_or_else(|| Error::NoServerJar {
                version: version.to_string(),
            })?;
        Ok(ServerJar {
            kind: ServerKind::Paper,
            version: version.to_string(),
            url: file.url.clone(),
            checksum: Checksum::Sha256(file.checksums.sha256.clone()),
            size: file.size,
            java: info.version.java.version.minimum,
        })
    }

    /// The newest STABLE build of a Paper version, if it has one.
    fn paper_stable_build(&self, version: &str) -> Result<Option<PaperBuild>> {
        let builds: Vec<PaperBuild> =
            self.get_json(&format!("{PAPER_API}/versions/{version}/builds"))?;
        Ok(newest_stable(builds))
    }

    fn mojang_manifest(&self) -> Result<MojangManifest> {
        self.get_json(MOJANG_MANIFEST)
    }

    /// Looks up a Minecraft account by name at Mojang: its exact name (with the right capital
    /// letters) and its ID, or `None` if no account has that name. This is what a server in
    /// online mode does itself when someone is added to its whitelist.
    pub fn lookup_player(&self, name: &str) -> Result<Option<(String, String)>> {
        #[derive(Deserialize)]
        struct Profile {
            id: String,
            name: String,
        }
        let url = format!("{MOJANG_PROFILES}/{name}");
        match self.agent.get(&url).call() {
            // Mojang answers "not found" with 404 (or, in the past, an empty 204).
            Ok(response) if response.status() == 204 => Ok(None),
            Ok(mut response) => {
                let profile: Profile = response
                    .body_mut()
                    .read_json()
                    .map_err(|e| http_error(&url, e))?;
                Ok(Some((profile.name, dashed_uuid(&profile.id))))
            }
            Err(ureq::Error::StatusCode(404)) => Ok(None),
            Err(e) => Err(http_error(&url, e)),
        }
    }

    /// A player's skin, as the bytes of its PNG, or `None` if the account is gone or has none.
    /// `uuid`: their account's ID.
    pub(crate) fn player_skin(&self, uuid: &str) -> Result<Option<Vec<u8>>> {
        let url = format!("{MOJANG_SESSIONS}/{}", uuid.replace('-', ""));
        let profile: SkinProfile = match self.agent.get(&url).call() {
            Ok(response) if response.status() == 204 => return Ok(None),
            Ok(mut response) => response
                .body_mut()
                .read_json()
                .map_err(|e| http_error(&url, e))?,
            Err(ureq::Error::StatusCode(404)) => return Ok(None),
            Err(e) => return Err(http_error(&url, e)),
        };
        match profile.skin_url() {
            Some(url) => self.download_skin(&url).map(Some),
            None => Ok(None),
        }
    }

    /// The skin of the TLauncher player with this name, as the bytes of its PNG, or `None` if
    /// there's no such player or they haven't picked one.
    pub(crate) fn tlauncher_skin(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let url = format!("{TLAUNCHER_SKINS}/{name}");
        let answer: serde_json::Value = self
            .agent
            .get(&url)
            .config()
            .timeout_global(Some(SKIN_TIMEOUT))
            .build()
            .call()
            .and_then(|mut response| response.body_mut().read_json())
            .map_err(|e| http_error(&url, e))?;
        let Some(url) = tlauncher_skin_url(&answer) else {
            return Ok(None);
        };
        let skin = self.download_skin(&url)?;
        let default = hex::encode(sha2::Sha256::digest(&skin)) == TLAUNCHER_DEFAULT_SKIN;
        Ok((!default).then_some(skin))
    }

    fn download_skin(&self, url: &str) -> Result<Vec<u8>> {
        self.agent
            .get(url)
            .config()
            .timeout_global(Some(SKIN_TIMEOUT))
            .build()
            .call()
            .and_then(|mut response| {
                response
                    .body_mut()
                    .with_config()
                    .limit(MAX_SKIN_BYTES)
                    .read_to_vec()
            })
            .map_err(|e| http_error(url, e))
    }

    pub(crate) fn get_json<T: serde::de::DeserializeOwned>(&self, url: &str) -> Result<T> {
        self.agent
            .get(url)
            .call()
            .and_then(|mut response| response.body_mut().read_json())
            .map_err(|e| http_error(url, e))
    }
}

/// Copies `reader` into `writer` while hashing it, then checks the hash against `expected`.
fn copy_verified(
    reader: &mut impl Read,
    writer: &mut impl Write,
    expected: &Checksum,
    mut on_progress: impl FnMut(u64),
    url: &str,
    dest: &Path,
) -> Result<()> {
    let mut hasher = Hasher::new(expected);
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|source| Error::Download {
            url: url.to_string(),
            source,
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        writer.write_all(&buf[..n]).map_err(|source| Error::Write {
            path: dest.to_path_buf(),
            source,
        })?;
        total += n as u64;
        on_progress(total);
    }
    writer.flush().map_err(|source| Error::Write {
        path: dest.to_path_buf(),
        source,
    })?;

    let wanted = match expected {
        Checksum::Sha1(hex) | Checksum::Sha256(hex) => hex,
    };
    if hasher.finish_hex() != wanted.to_ascii_lowercase() {
        return Err(Error::ChecksumMismatch {
            url: url.to_string(),
        });
    }
    Ok(())
}

/// What Mojang says about an account. Its pictures are in a property, as JSON in base64.
#[derive(Deserialize)]
struct SkinProfile {
    #[serde(default)]
    properties: Vec<SkinProperty>,
}

#[derive(Deserialize)]
struct SkinProperty {
    name: String,
    value: String,
}

impl SkinProfile {
    /// Where the account's skin is.
    fn skin_url(&self) -> Option<String> {
        let packed = self.properties.iter().find(|p| p.name == "textures")?;
        let json = base64::prelude::BASE64_STANDARD
            .decode(&packed.value)
            .ok()?;
        let json: serde_json::Value = serde_json::from_slice(&json).ok()?;
        let url = json.pointer("/textures/SKIN/url")?.as_str()?;
        https_from("textures.minecraft.net", url)
    }
}

/// Where a TLauncher player's skin is. Its answer is `{"SKIN": {"url": "http://…"}}`, or `{}`
/// when there is none.
fn tlauncher_skin_url(answer: &serde_json::Value) -> Option<String> {
    let url = answer.pointer("/SKIN/url")?.as_str()?;
    https_from("auth.tlauncher.org", url)
}

/// The same address over `https:`, if it's on that server. (Both Mojang and TLauncher still
/// write `http:`.)
fn https_from(host: &str, url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    let path = rest.strip_prefix(host)?.strip_prefix('/')?;
    Some(format!("https://{host}/{path}"))
}

/// Either hash, picked to match the checksum we have to compare against.
enum Hasher {
    Sha1(sha1::Sha1),
    Sha256(sha2::Sha256),
}

impl Hasher {
    fn new(expected: &Checksum) -> Hasher {
        match expected {
            Checksum::Sha1(_) => Hasher::Sha1(sha1::Sha1::new()),
            Checksum::Sha256(_) => Hasher::Sha256(sha2::Sha256::new()),
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Hasher::Sha1(h) => h.update(bytes),
            Hasher::Sha256(h) => h.update(bytes),
        }
    }

    fn finish_hex(self) -> String {
        let bytes: Vec<u8> = match self {
            Hasher::Sha1(h) => h.finalize().to_vec(),
            Hasher::Sha256(h) => h.finalize().to_vec(),
        };
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// "26.3" and "1.21.4" are full releases; "26.4-rc-2" and "1.21.9-pre4" are not.
/// The releases in Mojang's list, in its order (newest first).
fn releases(manifest: MojangManifest) -> Vec<String> {
    manifest
        .versions
        .into_iter()
        .filter(|entry| entry.kind == "release")
        .map(|entry| entry.id)
        .collect()
}

fn is_full_release(version: &str) -> bool {
    !version.contains('-')
}

/// Builds come newest first; the first STABLE one is the one to use.
fn newest_stable(builds: Vec<PaperBuild>) -> Option<PaperBuild> {
    builds.into_iter().find(|b| b.channel == "STABLE")
}

/// Mojang writes IDs without dashes; the server's files have them (8-4-4-4-12).
fn dashed_uuid(id: &str) -> String {
    if id.len() != 32 || id.contains('-') {
        return id.to_string();
    }
    format!(
        "{}-{}-{}-{}-{}",
        &id[..8],
        &id[8..12],
        &id[12..16],
        &id[16..20],
        &id[20..]
    )
}

fn http_error(url: &str, source: ureq::Error) -> Error {
    Error::Http {
        url: url.to_string(),
        source: Box::new(source),
    }
}

fn is_not_found(error: &Error) -> bool {
    matches!(error, Error::Http { source, .. } if matches!(**source, ureq::Error::StatusCode(404)))
}

// The JSON shapes below hold only the fields Oreyard uses; serde ignores the rest.

#[derive(Deserialize)]
struct MojangManifest {
    latest: MojangLatest,
    versions: Vec<MojangManifestEntry>,
}

#[derive(Deserialize)]
struct MojangLatest {
    release: String,
}

#[derive(Deserialize)]
struct MojangManifestEntry {
    id: String,
    /// "release", "snapshot", "old_beta" or "old_alpha".
    #[serde(rename = "type")]
    kind: String,
    url: String,
}

#[derive(Deserialize)]
struct MojangVersion {
    #[serde(rename = "javaVersion")]
    java_version: Option<MojangJava>,
    downloads: MojangDownloads,
}

#[derive(Deserialize)]
struct MojangJava {
    #[serde(rename = "majorVersion")]
    major_version: u32,
}

#[derive(Deserialize)]
struct MojangDownloads {
    server: Option<MojangFile>,
}

#[derive(Deserialize)]
struct MojangFile {
    sha1: String,
    size: u64,
    url: String,
}

#[derive(Deserialize)]
struct PaperVersionList {
    versions: Vec<PaperVersionEntry>,
}

#[derive(Deserialize)]
struct PaperVersionEntry {
    version: PaperVersionInfo,
}

#[derive(Deserialize)]
struct PaperVersionInfo {
    id: String,
    java: PaperJava,
}

#[derive(Deserialize)]
struct PaperJava {
    version: PaperJavaVersion,
}

#[derive(Deserialize)]
struct PaperJavaVersion {
    minimum: u32,
}

#[derive(Deserialize)]
struct PaperBuild {
    /// "STABLE", "BETA" or "ALPHA".
    channel: String,
    downloads: HashMap<String, PaperFile>,
}

#[derive(Deserialize)]
struct PaperFile {
    checksums: PaperChecksums,
    size: u64,
    url: String,
}

#[derive(Deserialize)]
struct PaperChecksums {
    sha256: String,
}

#[derive(Deserialize)]
struct AdoptiumAsset {
    release_name: String,
    binary: AdoptiumBinary,
}

#[derive(Deserialize)]
struct AdoptiumBinary {
    package: AdoptiumPackage,
}

#[derive(Deserialize)]
struct AdoptiumPackage {
    link: String,
    /// SHA-256, as hex.
    checksum: String,
    size: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA1_OF_HELLO: &str = "aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d";
    const SHA256_OF_HELLO: &str =
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    fn copy(expected: &Checksum) -> (Result<()>, Vec<u8>, u64) {
        let mut out = Vec::new();
        let mut seen = 0;
        let result = copy_verified(
            &mut "hello".as_bytes(),
            &mut out,
            expected,
            |n| seen = n,
            "test",
            Path::new("test"),
        );
        (result, out, seen)
    }

    #[test]
    fn skins_come_from_where_they_should() {
        let answer = |url: &str| serde_json::json!({ "SKIN": { "url": url } });
        assert_eq!(
            tlauncher_skin_url(&answer("http://auth.tlauncher.org/skin/skin_steve.png")).as_deref(),
            Some("https://auth.tlauncher.org/skin/skin_steve.png")
        );
        assert_eq!(tlauncher_skin_url(&serde_json::json!({})), None);
        for elsewhere in [
            "http://example.com/skin.png",
            "http://auth.tlauncher.org.example.com/skin.png",
            "file://auth.tlauncher.org/skin.png",
        ] {
            assert_eq!(tlauncher_skin_url(&answer(elsewhere)), None);
        }

        let json = r#"{"textures":{"SKIN":{"url":"http://textures.minecraft.net/texture/7fd9"}}}"#;
        let profile = SkinProfile {
            properties: vec![SkinProperty {
                name: "textures".into(),
                value: base64::prelude::BASE64_STANDARD.encode(json),
            }],
        };
        assert_eq!(
            profile.skin_url().as_deref(),
            Some("https://textures.minecraft.net/texture/7fd9")
        );
    }

    #[test]
    fn only_releases_are_listed() {
        let manifest: MojangManifest = serde_json::from_str(
            r#"{"latest": {"release": "26.4"}, "versions": [
                {"id": "26.5-snapshot-1", "type": "snapshot", "url": "x"},
                {"id": "26.4", "type": "release", "url": "x"},
                {"id": "26.4-rc-2", "type": "snapshot", "url": "x"},
                {"id": "26.3", "type": "release", "url": "x"},
                {"id": "b1.7.3", "type": "old_beta", "url": "x"}
            ]}"#,
        )
        .unwrap();
        assert_eq!(releases(manifest), ["26.4", "26.3"]);
    }

    #[test]
    fn copy_checks_sha1_and_sha256() {
        let (result, out, seen) = copy(&Checksum::Sha1(SHA1_OF_HELLO.into()));
        assert!(result.is_ok());
        assert_eq!(out, b"hello");
        assert_eq!(seen, 5);
        assert!(copy(&Checksum::Sha256(SHA256_OF_HELLO.into())).0.is_ok());
        assert!(
            copy(&Checksum::Sha256(SHA256_OF_HELLO.to_uppercase()))
                .0
                .is_ok()
        );
    }

    #[test]
    fn copy_rejects_wrong_checksum() {
        let (result, _, _) = copy(&Checksum::Sha1(SHA256_OF_HELLO.into()));
        assert!(matches!(result, Err(Error::ChecksumMismatch { .. })));
    }

    #[test]
    fn full_releases() {
        assert!(is_full_release("26.3"));
        assert!(is_full_release("1.21.4"));
        assert!(!is_full_release("26.4-rc-2"));
        assert!(!is_full_release("1.21.9-pre4"));
    }

    #[test]
    fn picks_newest_stable_build() {
        let json = r#"[
            {"id": 3, "channel": "ALPHA", "downloads": {}},
            {"id": 2, "channel": "STABLE", "downloads": {"server:default":
                {"checksums": {"sha256": "ab"}, "size": 1, "url": "https://example/2.jar"}}},
            {"id": 1, "channel": "STABLE", "downloads": {}}
        ]"#;
        let builds: Vec<PaperBuild> = serde_json::from_str(json).unwrap();
        let build = newest_stable(builds).unwrap();
        assert_eq!(
            build.downloads["server:default"].url,
            "https://example/2.jar"
        );

        let alpha_only: Vec<PaperBuild> =
            serde_json::from_str(r#"[{"channel": "ALPHA", "downloads": {}}]"#).unwrap();
        assert!(newest_stable(alpha_only).is_none());
    }

    /// Talks to the real APIs, so it is skipped by default. Run it with:
    /// `cargo test -p oreyard-core -- --ignored`
    #[test]
    #[ignore]
    fn live_apis_resolve_latest_versions() {
        let catalog = Catalog::new();
        for kind in [ServerKind::Vanilla, ServerKind::Paper] {
            let version = catalog.latest_version(kind).unwrap();
            let jar = catalog.find_jar(kind, &version).unwrap();
            assert!(jar.url.starts_with("https://"), "{jar:?}");
            assert!(jar.java >= 8, "{jar:?}");
        }
        let missing = catalog.find_jar(ServerKind::Paper, "9.9.9").unwrap_err();
        assert!(matches!(missing, Error::UnknownVersion { .. }), "{missing}");

        let java = catalog.find_java(21).unwrap();
        assert!(java.url.ends_with(".tar.gz"), "{java:?}");
    }
}
