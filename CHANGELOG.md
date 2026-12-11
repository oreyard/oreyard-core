# Changelog

What's new in each version of Oreyard, in the [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
style.

## [Unreleased]

## [0.1.6] - 2026-12-12

For the app; the `oreyard` command works as before.

### Added

- A new server can start from a world you already have: from single player, from another server, or
  a .zip of either. In a single-player world, the owner keeps their items.
- The theme and the motion setting the owner picked are kept in `profile.toml`.
- Next to each face, the player's whole figure from the front, cut out of their skin.
- Why someone couldn't join, and whether friends can reach a world through its address.

### Fixed

- Friends without a bought account couldn't join a Vanilla world if they were added while it was
  running.

## [0.1.5] - 2026-12-11

### Security

- Servers no longer run on a Java with the "java4shell" bug (CVE-2026-114938): Oreyard downloads a
  safe one instead. Without internet, the old one runs with the unsafe part turned off.

## [0.1.4] - 2026-12-11

For the app; the `oreyard` command works as before, and shares nothing.

### Fixed

- Anonymous numbers: what's new is shared within 20 seconds, not up to 5 minutes later.

## [0.1.3] - 2026-12-11

For the app; the `oreyard` command works as before, and shares nothing.

### Added

- Anonymous numbers about how Oreyard is used, for the app to share.

## [0.1.2] - 2026-12-11

For the app; the `oreyard` command works as before.

### Added

- How long each player played, day by day.
- Players' faces, cut out of their skins: from Mojang, and in offline mode from TLauncher first.

### Changed

- Oreyard Core has its own address now: https://github.com/oreyard/oreyard-core.

## [0.1.1] - 2026-12-10

### Added

- Windows: the core, and the `oreyard` command, now work there too.

## [0.1.0] - 2026-12-10

The first version, for Linux: the `oreyard` command, and the core that the Oreyard app is built on.

### Added

- `oreyard new`: set up a Paper or Vanilla server with one command, with the right Java for it.
- `oreyard run`: run it with its live console. Ctrl+C stops it safely, so the world is always saved.
- `oreyard backup` and `oreyard restore`: dated backups of the world. A backup is also made by itself
  after someone played.
- `oreyard list` and `oreyard delete`.
- Offline mode (`--offline`) for players without a bought Minecraft account, with the whitelist on.
