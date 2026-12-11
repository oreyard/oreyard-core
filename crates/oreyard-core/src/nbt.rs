//! Minecraft's own "NBT" format, which `level.dat` is in: named values (numbers, text, lists,
//! groups of values), packed into bytes and gzipped. This only reads it.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::ops::Range;
use std::path::Path;

use flate2::read::GzDecoder;

/// Far more than any real `level.dat` unpacks to, so a bad one can't fill the memory.
const MOST_BYTES: u64 = 64 * 1024 * 1024;
/// How deep groups may lie in each other: Minecraft's own limit.
const MOST_DEEP: u32 = 512;

// Each value starts with one of these bytes: what kind it is.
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

/// The start of an NBT file: a group, with an empty name.
pub(crate) const FILE_START: [u8; 3] = [COMPOUND, 0, 0];

#[derive(Debug)]
pub(crate) enum Value {
    Whole(i64),
    Text(String),
    List(Vec<Value>),
    Group(Group),
    /// Nothing Oreyard needs: numbers with a fraction, long rows of numbers.
    Other,
}

#[derive(Debug)]
pub(crate) struct Group {
    values: HashMap<String, Value>,
    /// Where it is in the file, without its name.
    pub place: Range<usize>,
}

impl Group {
    /// A value by its path of names, like `["Data", "Version", "Name"]`.
    pub fn get(&self, path: &[&str]) -> Option<&Value> {
        let (first, rest) = path.split_first()?;
        match self.values.get(*first)? {
            value if rest.is_empty() => Some(value),
            Value::Group(group) => group.get(rest),
            _ => None,
        }
    }

    pub fn whole(&self, path: &[&str]) -> Option<i64> {
        match self.get(path)? {
            Value::Whole(number) => Some(*number),
            _ => None,
        }
    }

    pub fn text(&self, path: &[&str]) -> Option<&str> {
        match self.get(path)? {
            Value::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn list(&self, path: &[&str]) -> Option<&[Value]> {
        match self.get(path)? {
            Value::List(list) => Some(list),
            _ => None,
        }
    }

    pub fn group(&self, path: &[&str]) -> Option<&Group> {
        match self.get(path)? {
            Value::Group(group) => Some(group),
            _ => None,
        }
    }
}

/// An NBT file's bytes, unpacked.
pub(crate) fn unzip(file: &Path) -> Option<Vec<u8>> {
    unzip_bytes(fs::File::open(file).ok()?)
}

pub(crate) fn unzip_bytes(file: impl Read) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    GzDecoder::new(file)
        .take(MOST_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(bytes)
}

/// Reads everything in an unpacked NBT file.
pub(crate) fn read(bytes: &[u8]) -> Option<Group> {
    let mut reader = Reader { bytes, at: 0 };
    if reader.byte()? != COMPOUND {
        return None;
    }
    reader.text()?;
    reader.group(0)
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

    /// A whole number of this many bytes.
    fn whole(&mut self, bytes: usize) -> Option<i64> {
        let bytes = self.take(bytes)?;
        // The first byte holds the sign.
        let start = i64::from(*bytes.first()? as i8);
        Some(
            bytes[1..]
                .iter()
                .fold(start, |n, b| (n << 8) | i64::from(*b)),
        )
    }

    /// A length or count: a 4-byte number; a negative one means a bad file.
    fn count(&mut self) -> Option<usize> {
        usize::try_from(self.whole(4)?).ok()
    }

    /// A name or text: its length in 2 bytes, then the letters.
    fn text(&mut self) -> Option<String> {
        let length = usize::from(u16::from_be_bytes(self.take(2)?.try_into().ok()?));
        Some(String::from_utf8_lossy(self.take(length)?).into_owned())
    }

    /// What comes after a group's name: its values, up to the end mark.
    fn group(&mut self, deep: u32) -> Option<Group> {
        let start = self.at;
        let mut values = HashMap::new();
        loop {
            let kind = self.byte()?;
            if kind == END {
                let place = start..self.at;
                return Some(Group { values, place });
            }
            let name = self.text()?;
            values.insert(name, self.value(kind, deep + 1)?);
        }
    }

    fn value(&mut self, kind: u8, deep: u32) -> Option<Value> {
        if deep > MOST_DEEP {
            return None;
        }
        Some(match kind {
            BYTE => Value::Whole(self.whole(1)?),
            SHORT => Value::Whole(self.whole(2)?),
            INT => Value::Whole(self.whole(4)?),
            LONG => Value::Whole(self.whole(8)?),
            FLOAT => self.other(4)?,
            DOUBLE => self.other(8)?,
            BYTE_ARRAY => {
                let count = self.count()?;
                self.other(count)?
            }
            LONG_ARRAY => {
                let count = self.count()?;
                self.other(count.checked_mul(8)?)?
            }
            STRING => Value::Text(self.text()?),
            // A list of whole numbers, for what Oreyard uses it for (a player's ID).
            INT_ARRAY => {
                let count = self.count()?;
                self.list(INT, count, deep)?
            }
            LIST => {
                let item = self.byte()?;
                let count = self.count()?;
                self.list(item, count, deep)?
            }
            COMPOUND => Value::Group(self.group(deep)?),
            _ => return None,
        })
    }

    fn list(&mut self, kind: u8, count: usize, deep: u32) -> Option<Value> {
        // Every value takes at least a byte, except those of an empty list.
        if count > self.bytes.len() - self.at {
            return None;
        }
        (0..count)
            .map(|_| self.value(kind, deep + 1))
            .collect::<Option<_>>()
            .map(Value::List)
    }

    fn other(&mut self, bytes: usize) -> Option<Value> {
        self.take(bytes).map(|_| Value::Other)
    }
}

/// For tests in every module: NBT made by hand.
#[cfg(test)]
pub(crate) mod testing {
    use std::io::Write;

    use super::*;

    /// A value with its name.
    fn named(kind: u8, name: &str, value: &[u8]) -> Vec<u8> {
        let length = (name.len() as u16).to_be_bytes();
        [&[kind], &length[..], name.as_bytes(), value].concat()
    }

    pub fn long(name: &str, value: i64) -> Vec<u8> {
        named(LONG, name, &value.to_be_bytes())
    }

    pub fn byte(name: &str, value: u8) -> Vec<u8> {
        named(BYTE, name, &[value])
    }

    pub fn text(name: &str, value: &str) -> Vec<u8> {
        let length = (value.len() as u16).to_be_bytes();
        named(STRING, name, &[&length[..], value.as_bytes()].concat())
    }

    pub fn ints(name: &str, values: &[i32]) -> Vec<u8> {
        let mut value = (values.len() as u32).to_be_bytes().to_vec();
        value.extend(values.iter().flat_map(|n| n.to_be_bytes()));
        named(INT_ARRAY, name, &value)
    }

    pub fn texts(name: &str, values: &[&str]) -> Vec<u8> {
        let mut value = vec![STRING];
        value.extend((values.len() as u32).to_be_bytes());
        for text in values {
            value.extend((text.len() as u16).to_be_bytes());
            value.extend(text.as_bytes());
        }
        named(LIST, name, &value)
    }

    pub fn group(name: &str, values: &[Vec<u8>]) -> Vec<u8> {
        named(COMPOUND, name, &[&values.concat()[..], &[END]].concat())
    }

    /// A whole `level.dat`, not zipped: `Data`, holding these values.
    pub fn level(values: &[Vec<u8>]) -> Vec<u8> {
        group("", &[group("Data", values)])
    }

    pub fn zipped(bytes: &[u8]) -> Vec<u8> {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(bytes).unwrap();
        gz.finish().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    #[test]
    fn reads_every_kind_of_value() {
        let bytes = level(&[
            text("LevelName", "Sunny Hills"),
            ints("UUID", &[1, -2]),
            texts("ServerBrands", &["vanilla", "forge"]),
            group("Version", &[text("Name", "1.21.10"), byte("Snapshot", 0)]),
            byte("hardcore", 1),
            long("Time", -5),
            named_double("x"),
        ]);
        let all = read(&bytes).unwrap();
        assert_eq!(all.text(&["Data", "LevelName"]), Some("Sunny Hills"));
        assert_eq!(all.text(&["Data", "Version", "Name"]), Some("1.21.10"));
        assert_eq!(all.whole(&["Data", "hardcore"]), Some(1));
        assert_eq!(all.whole(&["Data", "Time"]), Some(-5));
        assert!(matches!(
            all.list(&["Data", "UUID"]),
            Some([Value::Whole(1), Value::Whole(-2)])
        ));
        assert!(matches!(
            all.list(&["Data", "ServerBrands"]),
            Some([Value::Text(_), Value::Text(b)]) if b == "forge"
        ));
        assert!(all.get(&["Data", "missing"]).is_none());
        assert!(all.get(&["Data", "Time", "deeper"]).is_none());

        // A group's bytes, with the start of a file before them, are a file of their own.
        let place = all.group(&["Data", "Version"]).unwrap().place.clone();
        let version = [&FILE_START, &bytes[place]].concat();
        assert_eq!(read(&version).unwrap().text(&["Name"]), Some("1.21.10"));
    }

    fn named_double(name: &str) -> Vec<u8> {
        [
            &[DOUBLE, 0, name.len() as u8],
            name.as_bytes(),
            &[0x3f, 0xf0, 0, 0, 0, 0, 0, 0],
        ]
        .concat()
    }

    #[test]
    fn a_broken_file_gives_nothing() {
        let bytes = level(&[long("Time", 5), texts("List", &["a"])]);
        for cut in 0..bytes.len() {
            assert!(read(&bytes[..cut]).is_none(), "cut at {cut}");
        }
        // A list that says it's endless.
        let endless = [COMPOUND, 0, 0, LIST, 0, 1, b'x', END, 127, 255, 255, 255];
        assert!(read(&endless).is_none());
        // Groups in groups, without end.
        let deep: Vec<u8> = [COMPOUND, 0, 0].repeat(100_000);
        assert!(read(&deep).is_none());
    }
}
