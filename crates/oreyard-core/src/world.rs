//! Facts about a server's world, for the "Your world" card: how old it is, and which day it
//! is in the game.
//!
//! The day comes from the world's `level.dat`, a file in Minecraft's own format (see `nbt.rs`).

use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use crate::activity::Timestamp;
use crate::{Oreyard, nbt};

/// Minecraft's day is 24000 ticks (20 minutes).
const TICKS_PER_DAY: i64 = 24_000;

/// What's known about a world; each part may be missing (a world not made yet, a file that
/// can't be read).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorldFacts {
    /// When the world's folder was made.
    pub created: Option<Timestamp>,
    /// The day in the game, counting from 1 (the world's first day).
    pub day: Option<i64>,
    /// How much room the world takes on disk, in bytes, the Nether and the End included.
    pub size_bytes: Option<u64>,
}

impl Oreyard {
    pub fn world_facts(&self, name: &str) -> WorldFacts {
        let level = self
            .server_property(name, "level-name")
            .filter(|level| !level.is_empty())
            .unwrap_or_else(|| "world".to_string());
        let dir = self.server_dir(name);
        let world = dir.join(&level);
        // Paper keeps the Nether and the End in folders of their own, next to the world.
        let size_bytes = folder_size(&world).map(|size| {
            size + ["_nether", "_the_end"]
                .iter()
                .filter_map(|end| folder_size(&dir.join(format!("{level}{end}"))))
                .sum::<u64>()
        });
        WorldFacts {
            created: created(&world),
            day: game_day(&world.join("level.dat")),
            size_bytes,
        }
    }
}

/// The size of everything in a folder, in bytes, or `None` if there's no such folder.
/// Links are not followed, so nothing outside is counted (or counted twice).
fn folder_size(path: &Path) -> Option<u64> {
    let mut size = 0;
    let mut folders = vec![fs::read_dir(path).ok()?];
    while let Some(entries) = folders.pop() {
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                folders.extend(fs::read_dir(entry.path()).ok());
            } else if kind.is_file() {
                size += entry.metadata().map_or(0, |meta| meta.len());
            }
        }
    }
    Some(size)
}

/// When a folder was made, if the system keeps that (Windows and most Linux systems do).
fn created(path: &Path) -> Option<Timestamp> {
    let time = fs::metadata(path).ok()?.created().ok()?;
    let secs = time.duration_since(UNIX_EPOCH).ok()?.as_secs();
    Timestamp::try_from(secs).ok()
}

/// The day in the game, from `level.dat`. Older versions keep the time of day (`DayTime`);
/// since 26.1 there is only the world's age (`Time`), which counts the same way unless
/// someone changed the time with a command.
fn game_day(level_dat: &Path) -> Option<i64> {
    let level = nbt::read(&nbt::unzip(level_dat)?)?;
    let ticks = level
        .whole(&["Data", "DayTime"])
        .or_else(|| level.whole(&["Data", "Time"]))?;
    Some(ticks.max(0) / TICKS_PER_DAY + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nbt::testing::*;

    #[test]
    fn the_size_counts_paper_s_nether_and_end_folders() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        oreyard.create_test_server("smp").unwrap();
        let dir = oreyard.server_dir("smp");
        assert_eq!(oreyard.world_facts("smp").size_bytes, None);
        fs::create_dir_all(dir.join("world/region")).unwrap();
        fs::write(dir.join("world/level.dat"), [0; 100]).unwrap();
        fs::write(dir.join("world/region/r.0.0.mca"), [0; 4000]).unwrap();
        fs::create_dir_all(dir.join("world_nether")).unwrap();
        fs::write(dir.join("world_nether/level.dat"), [0; 20]).unwrap();
        assert_eq!(oreyard.world_facts("smp").size_bytes, Some(4120));
    }

    #[test]
    fn the_day_counts_from_one_and_prefers_the_time_of_day() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("level.dat");
        let write = |values: &[Vec<u8>]| fs::write(&path, zipped(&level(values))).unwrap();
        write(&[long("Time", 2090)]);
        assert_eq!(game_day(&path), Some(1));
        write(&[long("Time", 24_000 * 9), long("DayTime", 24_000 * 213 + 10)]);
        assert_eq!(game_day(&path), Some(214));
        fs::write(&path, "not a level.dat").unwrap();
        assert_eq!(game_day(&path), None);
        assert_eq!(game_day(&temp.path().join("missing.dat")), None);
    }
}
