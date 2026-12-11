//! What the Minecraft launcher on this PC tells us: the player's name, whether their account
//! is a bought one, and the Minecraft version they play. A new server can then match the
//! version friends already have, and its owner doesn't have to type their name.
//!
//! Reads TLauncher's files and the official launcher's. Only names, versions and account
//! types are read; login tokens in the same files are never touched or kept.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// What was found. Every part is optional: there may be no launcher, or only some files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Launcher {
    /// The Minecraft name of the account last chosen in the launcher.
    pub player: Option<String>,
    /// Whether that account is a bought Minecraft account (`false`: TLauncher's own kind).
    pub bought: Option<bool>,
    /// The version last played.
    pub version: Option<GameVersion>,
}

/// A Minecraft version as the launcher names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GameVersion {
    /// "Latest release": whatever the newest full release is.
    Latest,
    /// One version, like `1.21.4` or `26.3`.
    Exact(String),
}

impl Launcher {
    /// Looks in the usual places: `~/.minecraft` and `~/.tlauncher` on Linux, the same folders
    /// in `%APPDATA%` on Windows.
    pub fn detect() -> Launcher {
        match base_dir() {
            Some(base) => Launcher::read(&base.join(".minecraft"), &base.join(".tlauncher")),
            None => Launcher::default(),
        }
    }

    /// Reads the launcher files in `minecraft` (the game folder) and `tlauncher` (TLauncher's
    /// own folder). TLauncher comes first when both are there: someone who installed it
    /// next to the official launcher most likely uses it.
    pub fn read(minecraft: &Path, tlauncher: &Path) -> Launcher {
        let mut found = Launcher::default();
        if let Some((player, bought)) = tlauncher_account(minecraft) {
            found.player = Some(player);
            found.bought = Some(bought);
        } else if let Some(player) = official_account(minecraft) {
            found.player = Some(player);
            // The official launcher only signs in bought accounts.
            found.bought = Some(true);
        }
        found.version = tlauncher_version(tlauncher)
            .or_else(|| official_version(minecraft))
            .and_then(|id| game_version(minecraft, &id));
        found
    }
}

/// Every folder on this PC that launchers keep single-player worlds in, each world in a
/// folder of its own: the official launcher's and TLauncher's, and those of the launchers
/// that give each set of mods its own worlds (Prism, Modrinth, CurseForge).
pub(crate) fn saves_folders() -> Vec<PathBuf> {
    let mut games = Vec::new();
    // Folders that hold a game folder each.
    let mut sets = Vec::new();
    if let Some(base) = base_dir() {
        let minecraft = base.join(".minecraft");
        // TLauncher can keep a game folder for each version.
        sets.push(minecraft.join("versions"));
        games.push(minecraft);
    }
    if let Some(home) = dirs::home_dir() {
        sets.push(home.join("curseforge/minecraft/Instances"));
        if cfg!(target_os = "linux") {
            let flatpak = home.join(".var/app");
            games.push(flatpak.join("com.mojang.Minecraft/.minecraft"));
            sets.push(flatpak.join("org.prismlauncher.PrismLauncher/data/PrismLauncher/instances"));
        }
    }
    // `~/.local/share` on Linux, `%APPDATA%` on Windows.
    if let Some(data) = dirs::data_dir() {
        sets.push(data.join("PrismLauncher/instances"));
        sets.push(data.join("ModrinthApp/profiles"));
    }
    for set in sets {
        for folder in fs::read_dir(set).into_iter().flatten().flatten() {
            let folder = folder.path();
            games.extend([folder.join(".minecraft"), folder.join("minecraft"), folder]);
        }
    }
    games
        .into_iter()
        .map(|game| game.join("saves"))
        .filter(|saves| saves.is_dir())
        .collect()
}

#[cfg(windows)]
fn base_dir() -> Option<PathBuf> {
    // `%APPDATA%` (the "Roaming" folder).
    dirs::config_dir()
}

#[cfg(not(windows))]
fn base_dir() -> Option<PathBuf> {
    dirs::home_dir()
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

/// TLauncher's chosen account: its name, and whether it's a bought one.
fn tlauncher_account(minecraft: &Path) -> Option<(String, bool)> {
    let profiles = read_json(&minecraft.join("TlauncherProfiles.json"))?;
    let selected = profiles.get("selectedAccountUUID")?.as_str()?;
    let account = profiles.get("accounts")?.get(selected)?;
    let name = ["displayName", "username"]
        .iter()
        .find_map(|key| account.get(key)?.as_str())
        .filter(|name| crate::valid_player_name(name))?;
    let kind = account.get("type").and_then(Value::as_str).unwrap_or("");
    let bought = account.get("premiumAccount").and_then(Value::as_bool) == Some(true)
        || matches!(kind, "mojang" | "microsoft");
    Some((name.to_string(), bought))
}

/// The official launcher's active account (newer launchers keep two files with the same shape).
fn official_account(minecraft: &Path) -> Option<String> {
    [
        "launcher_accounts.json",
        "launcher_accounts_microsoft_store.json",
    ]
    .iter()
    .find_map(|file| {
        let accounts = read_json(&minecraft.join(file))?;
        let active = accounts.get("activeAccountLocalId")?.as_str()?;
        let name = accounts
            .get("accounts")?
            .get(active)?
            .get("minecraftProfile")?
            .get("name")?
            .as_str()?;
        crate::valid_player_name(name).then(|| name.to_string())
    })
}

/// The version TLauncher plays: `login.version.game` in its settings.
fn tlauncher_version(tlauncher: &Path) -> Option<String> {
    let text = fs::read_to_string(tlauncher.join("tlauncher-2.0.properties")).ok()?;
    text.lines().find_map(|line| {
        let value = line.strip_prefix("login.version.game=")?.trim();
        (!value.is_empty()).then(|| value.to_string())
    })
}

/// The version of the official launcher's most recently used installation.
fn official_version(minecraft: &Path) -> Option<String> {
    let file = read_json(&minecraft.join("launcher_profiles.json"))?;
    let profiles = file.get("profiles")?.as_object()?;
    profiles
        .values()
        .filter_map(|profile| {
            // Dates are ISO 8601 ("2026-12-08T18:00:00.000Z"), so they sort as text.
            let used = profile
                .get("lastUsed")
                .and_then(Value::as_str)
                .unwrap_or("");
            let id = profile.get("lastVersionId").and_then(Value::as_str)?;
            Some((used.to_string(), id.to_string()))
        })
        .max()
        .map(|(_, id)| id)
}

/// Turns a launcher's version id into the Minecraft version a server needs: modded and
/// tweaked versions ("fabric-loader-0.16.9-1.21.4", "ForgeOptiFine 1.21.10") run on a normal
/// version underneath.
fn game_version(minecraft: &Path, id: &str) -> Option<GameVersion> {
    if id.starts_with("latest-") {
        return Some(GameVersion::Latest);
    }
    // The version's own description says what it builds on, if it builds on anything.
    // (The id is a folder name: it can't lead outside `versions/`.)
    if !id.contains(['/', '\\']) && id != ".." {
        let file = minecraft
            .join("versions")
            .join(id)
            .join(format!("{id}.json"));
        if let Some(info) = read_json(&file) {
            if let Some(parent) = info.get("inheritsFrom").and_then(Value::as_str) {
                return Some(GameVersion::Exact(parent.to_string()));
            }
            if info.get("type").and_then(Value::as_str) == Some("release") {
                return Some(GameVersion::Exact(id.to_string()));
            }
        }
    }
    version_in(id).map(GameVersion::Exact)
}

/// The last thing in `text` that looks like a release number: `1.21.4`, `1.20` or `26.3`.
fn version_in(text: &str) -> Option<String> {
    text.split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .rfind(|part| looks_like_release(part))
        .map(str::to_string)
}

fn looks_like_release(part: &str) -> bool {
    let numbers: Vec<&str> = part.split('.').collect();
    (2..=3).contains(&numbers.len())
        && numbers
            .iter()
            .all(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        // Old versions are 1.x; the new numbering starts at 26.
        && matches!(numbers[0].parse::<u32>(), Ok(1) | Ok(26..=99))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: PathBuf, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn nothing_there() {
        let temp = tempfile::tempdir().unwrap();
        let found = Launcher::read(&temp.path().join("mc"), &temp.path().join("tl"));
        assert_eq!(found, Launcher::default());
    }

    #[test]
    fn tlauncher_account_and_latest_version() {
        let temp = tempfile::tempdir().unwrap();
        let (mc, tl) = (temp.path().join("mc"), temp.path().join("tl"));
        write(
            mc.join("TlauncherProfiles.json"),
            r#"{"clientToken":"x","selectedAccountUUID":"a1","accounts":{
                "a1":{"username":"Riya_09","displayName":"Riya_09","accessToken":"secret",
                      "type":"tlauncher","premiumAccount":false}}}"#,
        );
        write(
            tl.join("tlauncher-2.0.properties"),
            "client=abc\nlogin.version.game=latest-release\n",
        );
        let found = Launcher::read(&mc, &tl);
        assert_eq!(found.player.as_deref(), Some("Riya_09"));
        assert_eq!(found.bought, Some(false));
        assert_eq!(found.version, Some(GameVersion::Latest));
    }

    #[test]
    fn official_launcher() {
        let temp = tempfile::tempdir().unwrap();
        let mc = temp.path().join("mc");
        write(
            mc.join("launcher_accounts.json"),
            r#"{"activeAccountLocalId":"l2","accounts":{
                "l1":{"minecraftProfile":{"name":"Old"}},
                "l2":{"minecraftProfile":{"id":"x","name":"Aman"}}}}"#,
        );
        write(
            mc.join("launcher_profiles.json"),
            r#"{"profiles":{
                "p1":{"lastUsed":"2026-11-01T10:00:00.000Z","lastVersionId":"1.20.4"},
                "p2":{"lastUsed":"2026-12-08T18:00:00.000Z","lastVersionId":"fabric-loader-0.16.9-1.21.4"}}}"#,
        );
        write(
            mc.join("versions/fabric-loader-0.16.9-1.21.4/fabric-loader-0.16.9-1.21.4.json"),
            r#"{"id":"fabric-loader-0.16.9-1.21.4","inheritsFrom":"1.21.4"}"#,
        );
        let found = Launcher::read(&mc, &temp.path().join("tl"));
        assert_eq!(found.player.as_deref(), Some("Aman"));
        assert_eq!(found.bought, Some(true));
        assert_eq!(found.version, Some(GameVersion::Exact("1.21.4".into())));
    }

    #[test]
    fn version_numbers_in_names() {
        assert_eq!(
            version_in("ForgeOptiFine 1.21.10").as_deref(),
            Some("1.21.10")
        );
        assert_eq!(
            version_in("fabric-loader-0.16.9-1.21.4").as_deref(),
            Some("1.21.4")
        );
        assert_eq!(version_in("26.3").as_deref(), Some("26.3"));
        assert_eq!(version_in("my modpack"), None);
    }
}
