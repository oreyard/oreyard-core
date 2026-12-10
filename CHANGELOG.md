# Changelog

What's new in each version of Oreyard, in the [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
style.

## [Unreleased]

## [0.1.1] - 2026-12-10

### Added

- Windows: the core, and the `oreyard` command, now work there too.

## [0.1.0] - 2026-12-10

The first version, for Linux: the `oreyard` command, and the core that Oreyard Desktop is built on.

### Added

- `oreyard new`: set up a Paper or Vanilla server with one command, with the right Java for it.
- `oreyard run`: run it with its live console. Ctrl+C stops it safely, so the world is always saved.
- `oreyard backup` and `oreyard restore`: dated backups of the world. A backup is also made by itself
  after someone played.
- `oreyard list` and `oreyard delete`.
- Offline mode (`--offline`) for players without a bought Minecraft account, with the whitelist on.
