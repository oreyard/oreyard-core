//! Bringing a world that already exists: a single-player one, one from another server, or a
//! download of either (a folder, or a .zip).
//!
//! The world is copied into a new server; the original is only ever read. The copy is laid
//! out the way Minecraft itself does it, which every server knows how to open.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use uuid::Uuid;
use zip::ZipArchive;

use crate::activity::Timestamp;
use crate::error::{Error, Result};
use crate::nbt::{self, Group, Value};
use crate::run::Lock;
use crate::{Oreyard, launcher, platform};

const LEVEL_FILE: &str = "level.dat";
/// Minecraft locks this file in the world it has open.
const LOCK_FILE: &str = "session.lock";
/// The world's folder in a new server.
const WORLD_DIR: &str = "world";
/// Where older Paper versions keep the Nether and the End: in which folder next to the world,
/// and where in it.
const NEXT_TO_IT: [(&str, &str); 2] = [("_nether", "DIM-1"), ("_the_end", "DIM1")];
/// How far into a picked folder to look for a world, and at how many folders at most.
const LOOK_DEEP: usize = 3;
const LOOK_AT: usize = 2_000;
/// A world's `playerdata`, since Minecraft 26.1 and before.
const PLAYER_DIRS: [&str; 2] = ["players/data/", "playerdata/"];
/// What Minecraft with mods calls itself, and what people call it.
const MODS: [(&str, &str); 4] = [
    ("neoforge", "NeoForge"),
    ("forge", "Forge"),
    ("fabric", "Fabric"),
    ("quilt", "Quilt"),
];

/// A world that can be brought into Oreyard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct World {
    /// Its name in Minecraft.
    pub title: String,
    /// The Minecraft version it was last played in. (Worlds older than Minecraft 1.9 don't say.)
    pub version: Option<String>,
    pub last_played: Option<Timestamp>,
    /// It's from a Paper server.
    pub paper: bool,
    /// What it was last played with, if that can have mods: "Forge".
    pub mods: Option<&'static str>,
    /// Whether it's from a server that let in players without a bought account, if that shows.
    pub offline: Option<bool>,
    /// Its picture, 64 pixels square.
    pub icon: Option<PathBuf>,
    source: Source,
}

/// Where a world's files are.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    Folder(PathBuf),
    /// In a .zip, in this folder of it (empty: not in a folder).
    Zip(PathBuf, String),
}

/// A file to copy: which one, where it goes in the server's folder, and how big it is.
struct Copy<From> {
    from: From,
    to: PathBuf,
    size: u64,
}

impl World {
    /// The single-player worlds on this PC, the last played first.
    pub fn on_this_pc() -> Vec<World> {
        World::in_folders(&launcher::saves_folders())
    }

    fn in_folders(saves: &[PathBuf]) -> Vec<World> {
        let mut seen = HashSet::new();
        let mut worlds: Vec<World> = saves
            .iter()
            .flat_map(|saves| fs::read_dir(saves).into_iter().flatten().flatten())
            .filter_map(|entry| entry.path().canonicalize().ok())
            .filter(|folder| seen.insert(folder.clone()))
            .filter_map(|folder| world_in(&folder).ok())
            .collect();
        worlds.sort_by_key(|world| std::cmp::Reverse(world.last_played));
        worlds
    }

    /// The world in what someone picked: its folder, a folder around it, or a .zip.
    pub fn open(path: &Path) -> Result<World> {
        let none = || Error::NoWorldThere {
            path: path.to_path_buf(),
        };
        let path = path.canonicalize().map_err(|_| none())?;
        if path.is_dir() {
            return open_folder(&path, none);
        }
        // Someone who looked for their world may well have picked this file in it.
        if path.file_name().is_some_and(|name| name == LEVEL_FILE) {
            return world_in(path.parent().ok_or_else(none)?);
        }
        open_zip(&path, none)
    }

    /// Where it is, to tell worlds apart.
    pub fn path(&self) -> &Path {
        match &self.source {
            Source::Folder(path) | Source::Zip(path, _) => path,
        }
    }
}

fn open_folder(path: &Path, none: impl Fn() -> Error) -> Result<World> {
    let mut level = vec![path.to_path_buf()];
    let mut looked_at = 0;
    for _ in 0..=LOOK_DEEP {
        let found: Vec<PathBuf> = level
            .iter()
            .filter(|folder| folder.join(LEVEL_FILE).is_file())
            .cloned()
            .collect();
        if !found.is_empty() {
            return best(&found, |folder| world_in(folder), none);
        }
        looked_at += level.len();
        if looked_at > LOOK_AT {
            break;
        }
        level = level
            .iter()
            .flat_map(|folder| fs::read_dir(folder).into_iter().flatten().flatten())
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.path())
            .collect();
    }
    Err(none())
}

fn open_zip(path: &Path, none: impl Fn() -> Error) -> Result<World> {
    let mut zip = read_zip(path).map_err(|_| none())?;
    let names = names_in(&zip);
    let mut found: Vec<String> = names
        .iter()
        .filter_map(|name| match name.strip_suffix(LEVEL_FILE)? {
            "" => Some(String::new()),
            folder => folder.strip_suffix('/').map(str::to_string),
        })
        .collect();
    let depth = |folder: &String| match folder.as_str() {
        "" => 0,
        folder => folder.split('/').count(),
    };
    let Some(top) = found.iter().map(depth).min() else {
        return Err(none());
    };
    found.retain(|folder| depth(folder) == top);
    best(
        &found,
        |folder: &String| world_in_zip(path, &mut zip, &names, folder),
        none,
    )
}

/// The world to take when there are several: not the Nether or the End of another one, and
/// then the last played.
fn best<Place: AsRef<Path>>(
    found: &[Place],
    mut read: impl FnMut(&Place) -> Result<World>,
    none: impl Fn() -> Error,
) -> Result<World> {
    let mut best: Option<World> = None;
    let mut error = None;
    for place in found {
        let path = place.as_ref().to_string_lossy();
        let part_of_another = NEXT_TO_IT.iter().any(|(end, _)| {
            path.strip_suffix(end)
                .is_some_and(|main| found.iter().any(|other| other.as_ref() == Path::new(main)))
        });
        if part_of_another {
            continue;
        }
        match read(place) {
            Ok(world) => {
                if best
                    .as_ref()
                    .is_none_or(|best| world.last_played > best.last_played)
                {
                    best = Some(world);
                }
            }
            Err(why) => error = Some(why),
        }
    }
    best.ok_or_else(|| error.unwrap_or_else(none))
}

/// The world in this very folder.
fn world_in(folder: &Path) -> Result<World> {
    let none = || Error::NoWorldThere {
        path: folder.to_path_buf(),
    };
    let level_file = folder.join(LEVEL_FILE);
    if !level_file.is_file() {
        return Err(none());
    }
    let Some(level) = nbt::unzip(&level_file).and_then(|bytes| nbt::read(&bytes)) else {
        return Err(if folder.join("db").is_dir() {
            Error::BedrockWorld
        } else {
            none()
        });
    };
    let players = PLAYER_DIRS
        .iter()
        .flat_map(|dir| {
            fs::read_dir(folder.join(dir))
                .into_iter()
                .flatten()
                .flatten()
        })
        .map(|entry| entry.file_name().to_string_lossy().into_owned());
    let icon = folder.join("icon.png");
    let name = folder.file_name().unwrap_or_default().to_string_lossy();
    Ok(World {
        icon: icon.is_file().then_some(icon),
        ..world(&level, &name, players, Source::Folder(folder.into()))?
    })
}

/// The world in this folder of a .zip.
fn world_in_zip(
    path: &Path,
    zip: &mut ZipArchive<BufReader<File>>,
    names: &[String],
    folder: &str,
) -> Result<World> {
    let inside = |name: &str| match folder {
        "" => name.to_string(),
        folder => format!("{folder}/{name}"),
    };
    let level_file = inside(LEVEL_FILE);
    // Found by its place: its name may be written with `\` in the zip.
    let level = names
        .iter()
        .position(|name| *name == level_file)
        .and_then(|index| zip.by_index(index).ok())
        .and_then(nbt::unzip_bytes)
        .and_then(|bytes| nbt::read(&bytes));
    let Some(level) = level else {
        let db = inside("db/");
        return Err(if names.iter().any(|name| name.starts_with(&db)) {
            Error::BedrockWorld
        } else {
            Error::NoWorldThere { path: path.into() }
        });
    };
    let players = PLAYER_DIRS.iter().flat_map(|dir| {
        let dir = inside(dir);
        names
            .iter()
            .filter_map(move |name| Some(name.strip_prefix(&dir)?.to_string()))
    });
    let file = path.file_stem().unwrap_or_default().to_string_lossy();
    let name = match folder.rsplit('/').next() {
        None | Some("" | WORLD_DIR) => &file,
        Some(name) => name,
    };
    let source = Source::Zip(path.into(), folder.to_string());
    world(&level, name, players, source)
}

/// What a `level.dat` says. `name` is for a world without one, and `players` are the names
/// of its player files.
fn world(
    level: &Group,
    name: &str,
    players: impl Iterator<Item = String>,
    source: Source,
) -> Result<World> {
    let version = level.text(&["Data", "Version", "Name"]).map(str::to_string);
    if level.whole(&["Data", "Version", "Snapshot"]) == Some(1) {
        return Err(Error::TestVersionWorld {
            version: version.unwrap_or_default(),
        });
    }
    let title = level.text(&["Data", "LevelName"]).map(without_colors);
    let brands = level.list(&["Data", "ServerBrands"]).unwrap_or_default();
    let mods = MODS.iter().find(|(brand, _)| {
        brands
            .iter()
            .any(|value| matches!(value, Value::Text(text) if text == brand))
    });
    // The IDs of players on a server show how it knew them: made from the name alone
    // (version 3), or given out by Mojang (version 4).
    let (mut made, mut given) = (0, 0);
    if owner(level).is_none() {
        for file in players {
            let id = file
                .strip_suffix(".dat")
                .and_then(|id| Uuid::parse_str(id).ok());
            match id.map(|id| id.get_version_num()) {
                Some(3) => made += 1,
                Some(4) => given += 1,
                _ => {}
            }
        }
    }
    Ok(World {
        title: title
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| name.to_string()),
        version,
        last_played: level
            .whole(&["Data", "LastPlayed"])
            .filter(|time| *time > 0)
            .map(|time| time / 1000),
        paper: level.text(&["Data", "Bukkit.Version"]).is_some(),
        mods: mods.map(|(_, name)| *name),
        offline: (made != given).then_some(made > given),
        icon: None,
        source,
    })
}

/// A name without Minecraft's colour codes (`§a`) and the spaces around it.
fn without_colors(text: &str) -> String {
    let mut clean = String::new();
    let mut letters = text.chars();
    while let Some(letter) = letters.next() {
        if letter == '§' {
            letters.next();
        } else if !letter.is_control() {
            clean.push(letter);
        }
    }
    clean.trim().to_string()
}

/// The ID of whoever plays this world in single player.
fn owner(level: &Group) -> Option<Uuid> {
    // Since 26.1, and before.
    id(level.list(&["Data", "singleplayer_uuid"]))
        .or_else(|| id(level.list(&["Data", "Player", "UUID"])))
        .or_else(|| {
            // Before 1.16.
            let most = level.whole(&["Data", "Player", "UUIDMost"])?;
            let least = level.whole(&["Data", "Player", "UUIDLeast"])?;
            Some(Uuid::from_u64_pair(most as u64, least as u64))
        })
}

/// A player's ID, which Minecraft writes as four numbers.
fn id(numbers: Option<&[Value]>) -> Option<Uuid> {
    let [
        Value::Whole(a),
        Value::Whole(b),
        Value::Whole(c),
        Value::Whole(d),
    ] = numbers?
    else {
        return None;
    };
    let mut bytes = [0; 16];
    for (place, number) in bytes.chunks_mut(4).zip([a, b, c, d]) {
        place.copy_from_slice(&(*number as i32).to_be_bytes());
    }
    Some(Uuid::from_bytes(bytes))
}

impl Oreyard {
    /// Copies `world` into a server that has none yet, with its game mode, difficulty and
    /// picture. `on_progress` gets the bytes copied so far and how many there are in all, and
    /// gives back whether to go on. Gives back whether it did.
    ///
    /// After [`Oreyard::welcome_owner`], call [`Oreyard::keep_owner_items`] too.
    pub fn bring_world(
        &self,
        name: &str,
        world: &World,
        on_progress: impl FnMut(u64, u64) -> bool,
    ) -> Result<bool> {
        let version = self.server(name)?.config.version;
        let dir = self.server_dir(name);
        let _lock = Lock::claim(&dir, name)?;
        // Fails if there is a world already: nothing is ever copied over one.
        let to = dir.join(WORLD_DIR);
        fs::create_dir(&to).map_err(|source| Error::Write {
            path: to.clone(),
            source,
        })?;
        let all = match &world.source {
            Source::Folder(folder) => copy_folder(folder, &dir, &world.title, on_progress)?,
            Source::Zip(zip, inside) => copy_zip(zip, inside, &dir, on_progress)?,
        };
        if !all {
            return Ok(false);
        }

        // Only a few settings, and the world runs without them: what can't be read is left.
        if let Some(level) = nbt::unzip(&to.join(LEVEL_FILE)).and_then(|bytes| nbt::read(&bytes)) {
            for (key, value) in settings(&level, &version) {
                self.set_server_property(name, key, &value)?;
            }
        }
        // A picture that can't be read is no reason to stop, either.
        let icon = to.join("icon.png");
        if icon.is_file() {
            let _ = self.set_server_icon(name, &icon);
        }
        Ok(true)
    }

    /// In a world from single player, the owner keeps their items, place and achievements.
    /// A server doesn't look for them where single player keeps them, and often knows the
    /// owner by another ID.
    pub fn keep_owner_items(&self, name: &str, player: &str) -> Result<()> {
        let Some(new) = self
            .friend_id(name, player)
            .and_then(|id| Uuid::parse_str(&id).ok())
        else {
            return Ok(());
        };
        let world = self.server_dir(name).join(WORLD_DIR);
        let Some(bytes) = nbt::unzip(&world.join(LEVEL_FILE)) else {
            return Ok(());
        };
        let Some(level) = nbt::read(&bytes) else {
            return Ok(());
        };
        let old = owner(&level);
        // Where everything about players is: since 26.1 in a folder of its own.
        let (players, data, items) = match level.group(&["Data", "Player"]) {
            Some(player) => {
                let items = [&nbt::FILE_START, &bytes[player.place.clone()]].concat();
                (world.clone(), "playerdata", items)
            }
            None => {
                let players = world.join("players");
                let file = old.map(|old| players.join(format!("data/{old}.dat")));
                let Some(items) = file.and_then(|file| nbt::unzip(&file)) else {
                    return Ok(());
                };
                (players, "data", items)
            }
        };
        let items = match old {
            Some(old) => with_id(items, old, new),
            None => items,
        };
        let path = players.join(data).join(format!("{new}.dat"));
        write_zipped(&path, &items).map_err(|source| Error::Write { path, source })?;
        if let Some(old) = old.filter(|old| *old != new) {
            for kind in ["advancements", "stats"] {
                let from = players.join(kind).join(format!("{old}.json"));
                if from.is_file() {
                    let path = players.join(kind).join(format!("{new}.json"));
                    fs::copy(from, &path).map_err(|source| Error::Write { path, source })?;
                }
            }
        }
        Ok(())
    }
}

/// The world's own settings, as `server.properties` has them.
fn settings(level: &Group, version: &str) -> Vec<(&'static str, String)> {
    const DIFFICULTIES: [&str; 4] = ["peaceful", "easy", "normal", "hard"];
    const MODES: [&str; 4] = ["survival", "creative", "adventure", "spectator"];
    // Before 1.14, servers only know the numbers.
    let numbers = version
        .strip_prefix("1.")
        .and_then(|rest| rest.split('.').next()?.parse::<u32>().ok())
        .is_some_and(|minor| minor < 14);
    let value = |names: [&str; 4], number: i64| {
        let name = names.get(usize::try_from(number).ok()?)?;
        Some(if numbers {
            number.to_string()
        } else {
            name.to_string()
        })
    };

    let mut settings = Vec::new();
    // Minecraft 26 keeps the difficulty in a group, as text.
    let difficulty = match level.text(&["Data", "difficulty_settings", "difficulty"]) {
        Some(name) => DIFFICULTIES
            .iter()
            .position(|known| *known == name)
            .map(|number| number as i64),
        None => level.whole(&["Data", "Difficulty"]),
    };
    if let Some(difficulty) = difficulty.and_then(|number| value(DIFFICULTIES, number)) {
        settings.push(("difficulty", difficulty));
    }
    if let Some(mode) = level
        .whole(&["Data", "GameType"])
        .and_then(|number| value(MODES, number))
    {
        settings.push(("gamemode", mode));
    }
    let hardcore = level
        .whole(&["Data", "difficulty_settings", "hardcore"])
        .or_else(|| level.whole(&["Data", "hardcore"]));
    if hardcore == Some(1) {
        settings.push(("hardcore", "true".to_string()));
    }
    settings
}

/// A player's file with another ID in it. Minecraft goes by the ID in the file, so one that
/// doesn't match the file's name would make them someone else.
fn with_id(mut items: Vec<u8>, old: Uuid, new: Uuid) -> Vec<u8> {
    let (old_most, old_least) = old.as_u64_pair();
    let (new_most, new_least) = new.as_u64_pair();
    // How it's written since 1.16, and before that in two halves, each after its name.
    let written = |id: Uuid| id.as_bytes().to_vec();
    let half = |name: &str, half: u64| [name.as_bytes(), &half.to_be_bytes()].concat();
    for (from, to) in [
        (written(old), written(new)),
        (half("UUIDMost", old_most), half("UUIDMost", new_most)),
        (half("UUIDLeast", old_least), half("UUIDLeast", new_least)),
    ] {
        let mut at = 0;
        while at + from.len() <= items.len() {
            if items[at..].starts_with(&from) {
                items[at..at + to.len()].copy_from_slice(&to);
                at += to.len();
            } else {
                at += 1;
            }
        }
    }
    items
}

fn write_zipped(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let mut gz = flate2::write::GzEncoder::new(File::create(path)?, flate2::Compression::default());
    gz.write_all(bytes)?;
    gz.finish()?;
    Ok(())
}

fn copy_folder(
    folder: &Path,
    server_dir: &Path,
    title: &str,
    on_progress: impl FnMut(u64, u64) -> bool,
) -> Result<bool> {
    if platform::is_locked(&folder.join(LOCK_FILE)) {
        return Err(Error::WorldInUse {
            title: title.to_string(),
        });
    }
    let world = server_dir.join(WORLD_DIR);
    let mut copies = Vec::new();
    files_in(folder, &world, &mut copies)?;
    copies.retain(|copy| copy.to != world.join(LOCK_FILE));
    // The Nether and the End of an older Paper server, unless the world has its own.
    for (end, place) in NEXT_TO_IT {
        let mut next = folder.as_os_str().to_owned();
        next.push(end);
        let next = Path::new(&next).join(place);
        if next.is_dir() && !folder.join(place).join("region").is_dir() {
            files_in(&next, &world.join(place), &mut copies)?;
        }
    }
    copy_all(
        &copies,
        |from, write| {
            let mut file = File::open(from).map_err(|source| Error::Read {
                path: from.clone(),
                source,
            })?;
            write(&mut file)
        },
        on_progress,
    )
}

/// Every file in a folder, and where it goes in `to`. Links are left out: what they lead to
/// isn't part of the world.
fn files_in(folder: &Path, to: &Path, copies: &mut Vec<Copy<PathBuf>>) -> Result<()> {
    let mut folders = vec![(folder.to_path_buf(), to.to_path_buf())];
    while let Some((folder, to)) = folders.pop() {
        let read_error = |source| Error::Read {
            path: folder.clone(),
            source,
        };
        for entry in fs::read_dir(&folder).map_err(read_error)? {
            let entry = entry.map_err(read_error)?;
            let kind = entry.file_type().map_err(read_error)?;
            let to = to.join(entry.file_name());
            if kind.is_dir() {
                folders.push((entry.path(), to));
            } else if kind.is_file() {
                copies.push(Copy {
                    from: entry.path(),
                    to,
                    size: entry.metadata().map_or(0, |meta| meta.len()),
                });
            }
        }
    }
    Ok(())
}

fn copy_zip(
    path: &Path,
    inside: &str,
    server_dir: &Path,
    on_progress: impl FnMut(u64, u64) -> bool,
) -> Result<bool> {
    let unpack_error = |source: io::Error| Error::Unpack {
        path: path.to_path_buf(),
        source,
    };
    let mut zip = read_zip(path).map_err(unpack_error)?;
    let names = names_in(&zip);
    let mut copies = Vec::new();
    for (index, name) in names.iter().enumerate() {
        let Some(place) = place_in_world(name, inside, &names) else {
            continue;
        };
        let file = zip.by_index(index).map_err(|e| unpack_error(e.into()))?;
        if file.is_file() && !file.is_symlink() {
            copies.push(Copy {
                from: index,
                to: server_dir.join(WORLD_DIR).join(place),
                size: file.size(),
            });
        }
    }
    copy_all(
        &copies,
        |index, write| {
            let file = zip.by_index(*index).map_err(|e| unpack_error(e.into()))?;
            let size = file.size();
            // Never more than it said it is.
            write(&mut file.take(size))
        },
        on_progress,
    )
}

fn read_zip(path: &Path) -> io::Result<ZipArchive<BufReader<File>>> {
    Ok(ZipArchive::new(BufReader::new(File::open(path)?))?)
}

/// The name of every file in a .zip, with its folders, in their order there. A name that can't
/// be read is empty.
fn names_in(zip: &ZipArchive<BufReader<File>>) -> Vec<String> {
    zip.file_names()
        // Some programs write `\` in a zip, which should have only `/`.
        .map(|name| name.map_or_else(|_| String::new(), |name| name.replace('\\', "/")))
        .collect()
}

/// Where in the world's folder a file of a .zip goes, if it's part of the world in the folder
/// `inside`.
fn place_in_world(name: &str, inside: &str, names: &[String]) -> Option<PathBuf> {
    let in_folder = |folder: &str| match folder {
        "" => Some(name),
        folder => name.strip_prefix(folder)?.strip_prefix('/'),
    };
    let place = in_folder(inside).or_else(|| {
        let (end, part) = NEXT_TO_IT
            .iter()
            .find(|(end, _)| !inside.is_empty() && name.starts_with(&format!("{inside}{end}/")))?;
        // As in a folder: only if the world doesn't have its own.
        let own = format!("{inside}/{part}/region/");
        if names.iter().any(|name| name.starts_with(&own)) {
            return None;
        }
        in_folder(&format!("{inside}{end}")).filter(|place| place.starts_with(&format!("{part}/")))
    })?;
    // Every part a plain name: nothing lands outside the world.
    let plain = |part: &str| !matches!(part, "" | "." | "..") && !part.contains([':', '\0']);
    (place != LOCK_FILE && place.split('/').all(plain)).then(|| PathBuf::from(place))
}

/// Copies every file. `open` gives a file's contents to the function it's given.
fn copy_all<From>(
    copies: &[Copy<From>],
    mut open: impl FnMut(&From, &mut dyn FnMut(&mut dyn Read) -> Result<bool>) -> Result<bool>,
    mut on_progress: impl FnMut(u64, u64) -> bool,
) -> Result<bool> {
    let total = copies.iter().map(|copy| copy.size).sum();
    let mut done = 0;
    let mut buffer = vec![0; 256 * 1024];
    for copy in copies {
        let write_error = |source| Error::Write {
            path: copy.to.clone(),
            source,
        };
        if let Some(folder) = copy.to.parent() {
            fs::create_dir_all(folder).map_err(write_error)?;
        }
        let go_on = open(&copy.from, &mut |from| {
            let mut to = File::create(&copy.to).map_err(write_error)?;
            loop {
                if !on_progress(done, total) {
                    return Ok(false);
                }
                let count = from.read(&mut buffer).map_err(write_error)?;
                if count == 0 {
                    return Ok(true);
                }
                to.write_all(&buffer[..count]).map_err(write_error)?;
                done += count as u64;
            }
        })?;
        if !go_on {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nbt::testing::*;
    use crate::players::{FriendChange, offline_uuid};

    const OLD: &str = "1305c65f-1962-11f0-9dbe-9c6b00470e68";

    /// An Oreyard with one server, "smp", that has no world yet.
    fn oreyard() -> (tempfile::TempDir, Oreyard) {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path().join("home"));
        oreyard.create_test_server("smp").unwrap();
        oreyard
            .set_server_property("smp", "online-mode", "false")
            .unwrap();
        (temp, oreyard)
    }

    fn numbers(id: &str) -> Vec<i32> {
        let id = Uuid::parse_str(id).unwrap();
        id.as_bytes()
            .chunks(4)
            .map(|part| i32::from_be_bytes(part.try_into().unwrap()))
            .collect()
    }

    fn version(name: &str, test: u8) -> Vec<u8> {
        group("Version", &[text("Name", name), byte("Snapshot", test)])
    }

    /// A world's `level.dat`, as it is on disk.
    fn level_dat(values: &[Vec<u8>]) -> Vec<u8> {
        zipped(&level(values))
    }

    fn write(folder: &Path, files: &[(&str, &[u8])]) {
        for (name, bytes) in files {
            let path = folder.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
    }

    fn write_zip(path: &Path, files: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, bytes) in files {
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file(*name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    /// Every file in the server's world, by its place in it.
    fn brought(oreyard: &Oreyard) -> Vec<String> {
        let world = oreyard.server_dir("smp").join("world");
        let mut copies = Vec::new();
        files_in(&world, Path::new(""), &mut copies).unwrap();
        let mut files: Vec<String> = copies
            .iter()
            .map(|copy| copy.to.to_string_lossy().replace('\\', "/"))
            .collect();
        files.sort();
        files
    }

    #[test]
    fn a_single_player_world_comes_with_its_owners_items() {
        let (temp, oreyard) = oreyard();
        let save = temp.path().join("saves/Sunny Hills");
        let level = level_dat(&[
            text("LevelName", "§aSunny §lHills "),
            version("1.21.10", 0),
            long("LastPlayed", 1_789_899_112_707),
            byte("Difficulty", 3),
            byte("GameType", 1),
            byte("hardcore", 1),
            texts("ServerBrands", &["forge"]),
            group("Player", &[ints("UUID", &numbers(OLD)), long("Gold", 64)]),
        ]);
        write(
            &save,
            &[
                ("level.dat", &level),
                ("session.lock", b"x"),
                ("region/r.0.0.mca", b"blocks"),
                ("DIM-1/region/r.0.0.mca", b"nether"),
                (&format!("stats/{OLD}.json"), b"{}"),
            ],
        );
        let world = World::open(&save).unwrap();
        assert_eq!(world.title, "Sunny Hills");
        assert_eq!(world.version.as_deref(), Some("1.21.10"));
        assert_eq!(world.last_played, Some(1_789_899_112));
        assert_eq!(world.mods, Some("Forge"));
        assert_eq!((world.paper, world.offline), (false, None));
        // The same one, picked by the folder around it or a file in it.
        let same = |picked: PathBuf| assert_eq!(World::open(&picked).unwrap(), world);
        same(temp.path().join("saves"));
        same(save.join("level.dat"));
        assert_eq!(
            World::in_folders(&[temp.path().join("saves")]),
            std::slice::from_ref(&world)
        );

        let mut progress = Vec::new();
        let all = oreyard.bring_world("smp", &world, |done, total| {
            progress.push((done, total));
            true
        });
        assert!(all.unwrap());
        let (done, total) = *progress.last().unwrap();
        assert_eq!(done, total);
        let setting = |key| oreyard.server_property("smp", key).unwrap();
        assert_eq!(setting("difficulty"), "hard");
        assert_eq!(setting("gamemode"), "creative");
        assert_eq!(setting("hardcore"), "true");

        let add = FriendChange::Add("Riya".into());
        oreyard.change_friends("smp", &add).unwrap();
        oreyard.keep_owner_items("smp", "Riya").unwrap();
        let new = offline_uuid("Riya");
        assert_eq!(
            brought(&oreyard),
            [
                "DIM-1/region/r.0.0.mca".to_string(),
                "level.dat".into(),
                format!("playerdata/{new}.dat"),
                "region/r.0.0.mca".into(),
                format!("stats/{OLD}.json"),
                format!("stats/{new}.json"),
            ]
        );
        let file = oreyard
            .server_dir("smp")
            .join(format!("world/playerdata/{new}.dat"));
        let player = nbt::read(&nbt::unzip(&file).unwrap()).unwrap();
        assert_eq!(id(player.list(&["UUID"])).unwrap().to_string(), new);
        assert_eq!(player.whole(&["Gold"]), Some(64));
        // The original is as it was.
        assert_eq!(fs::read(save.join("level.dat")).unwrap(), level);
        assert!(save.join("session.lock").exists());
    }

    #[test]
    fn the_owners_items_where_minecraft_26_keeps_them() {
        let (temp, oreyard) = oreyard();
        let save = temp.path().join("New World");
        let level = level_dat(&[
            version("26.3", 0),
            ints("singleplayer_uuid", &numbers(OLD)),
            group("difficulty_settings", &[text("difficulty", "hard")]),
        ]);
        let items = zipped(&group("", &[ints("UUID", &numbers(OLD))]));
        write(
            &save,
            &[
                ("level.dat", &level),
                (&format!("players/data/{OLD}.dat"), &items),
                (&format!("players/advancements/{OLD}.json"), b"{}"),
            ],
        );
        let world = World::open(&save).unwrap();
        // No name of its own: its folder's.
        assert_eq!(world.title, "New World");
        assert!(oreyard.bring_world("smp", &world, |_, _| true).unwrap());
        assert_eq!(
            oreyard.server_property("smp", "difficulty").as_deref(),
            Some("hard")
        );
        let add = FriendChange::Add("Riya".into());
        oreyard.change_friends("smp", &add).unwrap();
        oreyard.keep_owner_items("smp", "Riya").unwrap();
        let new = offline_uuid("Riya");
        let files = brought(&oreyard);
        assert!(files.contains(&format!("players/advancements/{new}.json")));
        let file = oreyard
            .server_dir("smp")
            .join(format!("world/players/data/{new}.dat"));
        let player = nbt::read(&nbt::unzip(&file).unwrap()).unwrap();
        assert_eq!(id(player.list(&["UUID"])).unwrap().to_string(), new);
    }

    #[test]
    fn before_1_16_an_id_is_two_halves() {
        let id = |id: &str| Uuid::parse_str(id).unwrap();
        let (old, new) = (id(OLD), id(&offline_uuid("Riya")));
        let halves = |id: Uuid| {
            let (most, least) = id.as_u64_pair();
            let halves = [
                long("UUIDMost", most as i64),
                long("UUIDLeast", least as i64),
            ];
            level(&[group("Player", &halves)])
        };
        assert_eq!(owner(&nbt::read(&halves(old)).unwrap()), Some(old));
        assert_eq!(with_id(halves(old), old, new), halves(new));
    }

    #[test]
    fn a_server_in_a_zip_comes_with_its_nether_and_end() {
        let (temp, oreyard) = oreyard();
        let zip = temp.path().join("Old server.zip");
        let level = level_dat(&[
            text("LevelName", "world"),
            version("1.20.4", 0),
            text("Bukkit.Version", "Paper"),
        ]);
        let player = format!("home/world/playerdata/{}.dat", offline_uuid("Riya"));
        write_zip(
            &zip,
            &[
                ("home/server.properties", b""),
                ("home/world/level.dat", &level),
                ("home/world/session.lock", b""),
                ("home/world/region/r.0.0.mca", &[7; 300_000]),
                (&player, b""),
                ("home/world_nether/level.dat", &level),
                ("home/world_nether/DIM-1/region/r.0.0.mca", b"nether"),
                ("home/world_the_end/DIM1/region/r.0.0.mca", b"end"),
                ("home/world_the_end/uid.dat", b""),
                ("home/world_other/level.dat.txt", b""),
            ],
        );
        let world = World::open(&zip).unwrap();
        assert!(world.paper);
        assert_eq!(world.offline, Some(true));
        assert!(oreyard.bring_world("smp", &world, |_, _| true).unwrap());
        let files = [
            "DIM-1/region/r.0.0.mca",
            "DIM1/region/r.0.0.mca",
            "level.dat",
            &player["home/world/".len()..],
            "region/r.0.0.mca",
        ];
        assert_eq!(brought(&oreyard), files);
        let blocks = oreyard.server_dir("smp").join("world/region/r.0.0.mca");
        assert_eq!(fs::read(blocks).unwrap(), [7; 300_000]);
        // The same server in a folder comes out the same.
        let folder = temp.path().join("unpacked");
        ZipArchive::new(File::open(&zip).unwrap())
            .unwrap()
            .extract(&folder)
            .unwrap();
        oreyard.delete_server("smp", true).unwrap();
        oreyard.create_test_server("smp").unwrap();
        let world = World::open(&folder).unwrap();
        assert!(oreyard.bring_world("smp", &world, |_, _| true).unwrap());
        assert_eq!(brought(&oreyard), files);
    }

    #[test]
    fn nothing_in_a_zip_lands_outside_the_world() {
        let names = |name: &str, inside: &str| {
            place_in_world(name, inside, &[]).map(|path| path.to_string_lossy().into_owned())
        };
        assert_eq!(names("region/a", ""), Some("region/a".into()));
        assert_eq!(names("w/region/a", "w"), Some("region/a".into()));
        for bad in [
            "w/../a",
            "w//etc/passwd",
            "w/./a",
            "w/C:/a",
            "w_nether/DIM-1/../../a",
            "/a",
            "other/a",
            "w",
            "w/",
            "",
        ] {
            assert_eq!(names(bad, "w"), None, "{bad}");
        }
        assert_eq!(names("/etc/passwd", ""), None);
        assert_eq!(names("../a", ""), None);

        let (temp, oreyard) = oreyard();
        let zip = temp.path().join("bad.zip");
        let level = level_dat(&[text("LevelName", "Bad")]);
        write_zip(
            &zip,
            &[
                ("level.dat", &level),
                ("../../../escaped", b"x"),
                ("..\\escaped", b"x"),
                ("region\\r.0.0.mca", b"fine"),
            ],
        );
        let world = World::open(&zip).unwrap();
        assert!(oreyard.bring_world("smp", &world, |_, _| true).unwrap());
        assert_eq!(brought(&oreyard), ["level.dat", "region/r.0.0.mca"]);
    }

    #[test]
    fn says_why_a_world_cant_come() {
        let temp = tempfile::tempdir().unwrap();
        let folder = |name: &str, level: &[u8]| {
            let folder = temp.path().join(name);
            write(&folder, &[("level.dat", level)]);
            folder
        };
        let test = folder("test", &level_dat(&[version("26.4-snapshot-2", 1)]));
        assert!(matches!(
            World::open(&test),
            Err(Error::TestVersionWorld { version }) if version == "26.4-snapshot-2"
        ));
        let bedrock = folder("bedrock", b"\x0a\0\0\0");
        fs::create_dir(bedrock.join("db")).unwrap();
        assert!(matches!(World::open(&bedrock), Err(Error::BedrockWorld)));
        let zip = temp.path().join("phone.mcworld");
        write_zip(&zip, &[("level.dat", b"\x0a"), ("db/CURRENT", b"")]);
        assert!(matches!(World::open(&zip), Err(Error::BedrockWorld)));

        let broken = folder("broken", b"nothing");
        let text = temp.path().join("notes.txt");
        fs::write(&text, "hello").unwrap();
        let empty = temp.path().join("empty");
        fs::create_dir(&empty).unwrap();
        for path in [&broken, &text, &empty, &temp.path().join("gone")] {
            assert!(matches!(World::open(path), Err(Error::NoWorldThere { .. })));
        }
    }

    #[test]
    fn copying_can_be_stopped_and_never_goes_over_a_world() {
        let (temp, oreyard) = oreyard();
        let save = temp.path().join("save");
        write(&save, &[("level.dat", &level_dat(&[]))]);
        let world = World::open(&save).unwrap();
        assert!(!oreyard.bring_world("smp", &world, |_, _| false).unwrap());
        assert!(oreyard.bring_world("smp", &world, |_, _| true).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_world_thats_open_in_minecraft_is_left_alone() {
        let (temp, oreyard) = oreyard();
        let save = temp.path().join("save");
        write(
            &save,
            &[("level.dat", &level_dat(&[])), ("session.lock", b"")],
        );
        let world = World::open(&save).unwrap();
        let file = File::open(save.join("session.lock")).unwrap();
        file.lock().unwrap();
        assert!(matches!(
            oreyard.bring_world("smp", &world, |_, _| true),
            Err(Error::WorldInUse { .. })
        ));
    }

    #[test]
    fn old_servers_know_settings_by_number() {
        let bytes = level(&[byte("Difficulty", 2), byte("GameType", 0)]);
        let level = nbt::read(&bytes).unwrap();
        let of = |version| settings(&level, version);
        assert_eq!(
            of("1.21.10"),
            [
                ("difficulty", "normal".to_string()),
                ("gamemode", "survival".into())
            ]
        );
        assert_eq!(of("26.3"), of("1.14"));
        assert_eq!(
            of("1.12.2"),
            [
                ("difficulty", "2".to_string()),
                ("gamemode", "0".to_string())
            ]
        );
    }
}
