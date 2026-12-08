//! Everything that can go wrong in the core, as one error type.

use std::path::PathBuf;

/// An error from the Oreyard core. Each variant's `#[error(...)]` line is the message users see.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("could not find your data folder (is $HOME set?)")]
    NoDataDir,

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
}

/// Shorthand: `Result<T>` in the core means `Result<T, Error>`.
pub type Result<T> = std::result::Result<T, Error>;
