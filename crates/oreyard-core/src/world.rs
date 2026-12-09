//! Facts about a server's world, for the "Your world" card: how old it is, and which day it
//! is in the game.
//!
//! The day comes from the world's `level.dat`, a file in Minecraft's own "NBT" format: named
//! values (numbers, text, lists, groups of values), packed into bytes and gzipped. Only one
//! number is needed, so this reads just enough NBT to find it and skips the rest.

use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::UNIX_EPOCH;

use flate2::read::GzDecoder;

use crate::Oreyard;
use crate::activity::Timestamp;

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
    let file = fs::File::open(level_dat).ok()?;
    let mut bytes = Vec::new();
    GzDecoder::new(file).read_to_end(&mut bytes).ok()?;
    let ticks =
        find_long(&bytes, &["Data", "DayTime"]).or_else(|| find_long(&bytes, &["Data", "Time"]))?;
    Some(ticks.max(0) / TICKS_PER_DAY + 1)
}

// NBT tag types: each value starts with one of these bytes.
const END: u8 = 0;
const BYTE: u8 = 1;
const SHORT: u8 = 2;
const INT: u8 = 3;
const LONG: u8 = 4;
const FLOAT: u8 = 5;
const DOUBLE: u8 = 6;
const BYTE_ARRAY: u8 = 7;
const STRING: u8 = 8;
const LIST: u8 = 9;
const COMPOUND: u8 = 10;
const INT_ARRAY: u8 = 11;
const LONG_ARRAY: u8 = 12;

/// Finds a whole number by its path of names, like `["Data", "Time"]`, in NBT bytes.
fn find_long(bytes: &[u8], path: &[&str]) -> Option<i64> {
    let mut reader = Reader { bytes, at: 0 };
    // The file is one group (compound) with a name, usually empty.
    if reader.byte()? != COMPOUND {
        return None;
    }
    reader.text()?;
    reader.find(path)
}

/// Reads NBT bytes from the front, one piece at a time. Every read checks the length first,
/// so a broken file gives `None`, never a crash.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take(&mut self, count: usize) -> Option<&[u8]> {
        let end = self.at.checked_add(count)?;
        let slice = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(slice)
    }

    fn byte(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn u16(&mut self) -> Option<usize> {
        let b = self.take(2)?;
        Some(usize::from(u16::from_be_bytes([b[0], b[1]])))
    }

    /// A length or count: NBT writes them as 4-byte numbers; a negative one means a bad file.
    fn count(&mut self) -> Option<usize> {
        let b = self.take(4)?;
        usize::try_from(i32::from_be_bytes([b[0], b[1], b[2], b[3]])).ok()
    }

    fn long(&mut self) -> Option<i64> {
        let b = self.take(8)?;
        Some(i64::from_be_bytes(b.try_into().ok()?))
    }

    /// A name or text: its length in 2 bytes, then the letters.
    fn text(&mut self) -> Option<String> {
        let length = self.u16()?;
        Some(String::from_utf8_lossy(self.take(length)?).into_owned())
    }

    /// Inside a group: looks through its values for `path[0]`, then goes into that one.
    fn find(&mut self, path: &[&str]) -> Option<i64> {
        let (wanted, rest) = path.split_first()?;
        loop {
            let kind = self.byte()?;
            if kind == END {
                return None;
            }
            let name = self.text()?;
            if name == *wanted {
                return match (kind, rest.is_empty()) {
                    (LONG, true) => self.long(),
                    (INT, true) => {
                        let b = self.take(4)?;
                        Some(i64::from(i32::from_be_bytes([b[0], b[1], b[2], b[3]])))
                    }
                    (COMPOUND, false) => self.find(rest),
                    _ => None,
                };
            }
            self.skip(kind)?;
        }
    }

    /// Steps over one value of the given type.
    fn skip(&mut self, kind: u8) -> Option<()> {
        match kind {
            BYTE => self.take(1).map(drop),
            SHORT => self.take(2).map(drop),
            INT | FLOAT => self.take(4).map(drop),
            LONG | DOUBLE => self.take(8).map(drop),
            BYTE_ARRAY => {
                let count = self.count()?;
                self.take(count).map(drop)
            }
            INT_ARRAY => {
                let count = self.count()?;
                self.take(count.checked_mul(4)?).map(drop)
            }
            LONG_ARRAY => {
                let count = self.count()?;
                self.take(count.checked_mul(8)?).map(drop)
            }
            STRING => self.text().map(drop),
            LIST => {
                let item = self.byte()?;
                let count = self.count()?;
                for _ in 0..count {
                    self.skip(item)?;
                }
                Some(())
            }
            COMPOUND => loop {
                let inner = self.byte()?;
                if inner == END {
                    return Some(());
                }
                self.text()?;
                self.skip(inner)?;
            },
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Builds NBT bytes by hand: a root group holding `Data`, which holds the given values.
    fn level(values: &[u8]) -> Vec<u8> {
        let mut bytes = vec![COMPOUND, 0, 0];
        bytes.extend([COMPOUND, 0, 4]);
        bytes.extend(b"Data");
        bytes.extend(values);
        bytes.extend([END, END]);
        bytes
    }

    fn named(kind: u8, name: &str) -> Vec<u8> {
        let mut bytes = vec![kind];
        bytes.extend((name.len() as u16).to_be_bytes());
        bytes.extend(name.as_bytes());
        bytes
    }

    fn long_value(name: &str, value: i64) -> Vec<u8> {
        let mut bytes = named(LONG, name);
        bytes.extend(value.to_be_bytes());
        bytes
    }

    #[test]
    fn finds_a_number_past_other_values() {
        let mut values = named(STRING, "LevelName");
        values.extend([0, 5]);
        values.extend(b"world");
        // A list of two ints, and a group with a byte inside: both must be skipped whole.
        values.extend(named(LIST, "Pos"));
        values.extend([INT, 0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 2]);
        values.extend(named(COMPOUND, "Version"));
        values.extend(named(BYTE, "Snapshot"));
        values.extend([0, END]);
        values.extend(long_value("Time", 24_000 * 213 + 500));
        let bytes = level(&values);
        assert_eq!(
            find_long(&bytes, &["Data", "Time"]),
            Some(24_000 * 213 + 500)
        );
        assert_eq!(find_long(&bytes, &["Data", "DayTime"]), None);
        assert_eq!(find_long(&bytes, &["Data", "LevelName"]), None);
    }

    #[test]
    fn a_broken_file_gives_nothing() {
        let bytes = level(&long_value("Time", 5));
        for cut in 0..bytes.len() - 3 {
            // Cut short anywhere before the number ends: no answer, no panic.
            assert_eq!(find_long(&bytes[..cut], &["Data", "Time"]), None);
        }
        assert_eq!(
            find_long(
                &[COMPOUND, 0, 0, LIST, 0, 1, b'x', INT, 255, 255, 255, 255],
                &["x"]
            ),
            None
        );
    }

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
        let write = |values: &[u8]| {
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            gz.write_all(&level(values)).unwrap();
            fs::write(&path, gz.finish().unwrap()).unwrap();
        };
        write(&long_value("Time", 2090));
        assert_eq!(game_day(&path), Some(1));
        let mut values = long_value("Time", 24_000 * 9);
        values.extend(long_value("DayTime", 24_000 * 213 + 10));
        write(&values);
        assert_eq!(game_day(&path), Some(214));
        assert_eq!(game_day(&temp.path().join("missing.dat")), None);
    }
}
