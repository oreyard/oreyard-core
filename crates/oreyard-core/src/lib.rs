//! The Oreyard core: the real logic for creating, running and managing Minecraft servers.
//! The `oreyard` command uses it now; the desktop app and the cloud panel will later.

use std::fmt;

/// Which server software a server runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerKind {
    Paper,
    Vanilla,
}

/// Lets a `ServerKind` be printed with `{}`, e.g. `println!("{}", kind)` prints `Paper`.
impl fmt::Display for ServerKind {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let name = match self {
            ServerKind::Paper => "Paper",
            ServerKind::Vanilla => "Vanilla",
        };
        // `pad` (rather than `write!`) respects widths like `{:<10}`, so tables line up.
        f.pad(name)
    }
}

/// One Minecraft server that Oreyard manages.
#[derive(Debug, Clone)]
pub struct Server {
    pub name: String,
    pub kind: ServerKind,
    /// The Minecraft version, e.g. "1.21.4". Text, not a number: it has two dots.
    pub version: String,
    pub running: bool,
}

/// Returns every server Oreyard knows about.
///
/// Step 1: fake data. Step 2 replaces this with reading the real server folders.
pub fn list_servers() -> Vec<Server> {
    vec![
        Server {
            name: String::from("survival"),
            kind: ServerKind::Paper,
            version: String::from("1.21.4"),
            running: true,
        },
        Server {
            name: String::from("creative"),
            kind: ServerKind::Vanilla,
            version: String::from("1.21.4"),
            running: false,
        },
        Server {
            name: String::from("old-world"),
            kind: ServerKind::Vanilla,
            version: String::from("1.20.1"),
            running: false,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_prints_its_name() {
        assert_eq!(ServerKind::Paper.to_string(), "Paper");
        assert_eq!(format!("{:<8}|", ServerKind::Vanilla), "Vanilla |");
    }
}
