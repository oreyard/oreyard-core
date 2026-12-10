<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/oreyard-logo-dark-bg.svg">
    <img src="assets/oreyard-logo-light-bg.svg" alt="Oreyard" width="320">
  </picture>
</p>

<p align="center">Create, run and back up Minecraft servers from your terminal.</p>

Oreyard sets up a Paper or Vanilla server with one command: it downloads the server, checks it, and
gets the right Java for it, so you never install Java by hand. Then it runs the server with its live
console and stops it safely, and it backs up and restores your worlds.

This repository is Oreyard Core: the part of [Oreyard](https://github.com/oreyard/oreyard) that does
the work, and the `oreyard` command, written in Rust. Looking for the app, with windows and buttons?
[Get Oreyard](https://github.com/oreyard/oreyard).

> **Status: early.** For Linux and Windows, Java Edition only (Paper and Vanilla).

## Install

Download the newest version from [Releases](https://github.com/oreyard/oreyard-core/releases): one file for
64-bit Linux or Windows, with nothing else to install. Each release says how.

To build it yourself instead, you need [Rust](https://rustup.rs):

```sh
git clone https://github.com/oreyard/oreyard-core.git
cd oreyard-core
cargo install --path crates/oreyard-cli
```

This installs the `oreyard` command into `~/.cargo/bin`. If your shell can't find it, add that folder
to your `PATH`.

## Use

```sh
oreyard new survival          # asks for the type, the version and Mojang's EULA, then sets it up
oreyard list                  # all servers, and whether each is running
oreyard run survival          # starts it with its live console; Ctrl+C stops it safely
oreyard backup survival       # packs the world into a dated backup
oreyard restore survival      # lists the backups
oreyard restore survival 2026-12-08_19-30-05   # puts one back
oreyard delete survival       # deletes the server; asks whether to keep its backups
```

`oreyard delete` keeps a server's backups unless you say otherwise; `oreyard list` shows them, and
running `oreyard delete <name>` again removes them.

Run `oreyard help` or `oreyard <command> --help` for every option.

**Joining your server:** in Minecraft (the same version as the server), add a server with the address
`localhost`. Others on your network use your computer's local IP address instead.

### Creating servers

`oreyard new` asks for anything you don't give as an option:

```sh
oreyard new survival --type paper --version 26.3 --memory 4096 --accept-eula
```

- `--type paper` or `--type vanilla`. Paper is faster and supports plugins.
- `--version` defaults to the latest full release.
- `--memory` is in megabytes (default 2048).
- `--accept-eula` accepts [Mojang's EULA](https://aka.ms/MinecraftEULA), which every Minecraft server
  needs.
- `--offline` lets players without a bought Minecraft account join (see below).

Downloads are checked against the checksums Mojang and PaperMC publish.

### Running servers

`oreyard run` shows the server's console: type commands like `list`, `say hello` or `op <name>`.
**Ctrl+C** (or closing the terminal) types `stop` for you, so the world is always saved; the server
is never killed. While a server runs, starting it again, backing it up, restoring or deleting it is
refused.

### Backups

Backups hold the world folders and are stored as `.tar.zst` files. Restoring needs the server stopped;
it backs up the current world first, so a restore can always be undone.

When a server stops, Oreyard also backs it up by itself. Each server's `oreyard.toml` decides when
and for how long:

```toml
[backups]
after_stop = "if-played"   # "if-played" (default), "always" or "never"
keep_for = "two-weeks"     # "week", "two-weeks" (default) or "month"
```

Older automatic backups are thinned out: the three newest and everything from the last two days
stay, then the last one of each day until `keep_for` runs out. Backups you make yourself are never
removed.

### Offline mode

`oreyard new <name> --offline` sets `online-mode=false`, so players without a bought Minecraft
account can join. The server can then no longer check anyone's name, so anyone could join under
anyone's name, including yours. Oreyard therefore always turns the **whitelist** on with it. Let each
player in from the server console:

```
whitelist add <name>
```

## Where things live

```
~/.local/share/oreyard/
├── servers/<name>/   the server's files, plus oreyard.toml (type, version, memory, Java)
├── backups/<name>/   dated backups
├── java/<version>/   Java that Oreyard downloaded itself
├── faces/            players' faces, for the app
├── playit/           the app's playit.gg key and addresses
└── profile.toml      the app's settings (your Minecraft name, notifications)
```

On Windows, the folder is `%LOCALAPPDATA%\oreyard`.

Set `OREYARD_HOME` to use another folder, e.g. to try things out:

```sh
OREYARD_HOME=/tmp/oreyard-test oreyard new test
```

### Java

Each Minecraft version needs a particular Java version. Oreyard uses a matching Java from your system
if there is one (`$JAVA_HOME`, your `PATH` or `/usr/lib/jvm`), and otherwise downloads
[Eclipse Temurin](https://adoptium.net) into its own folder.

## Development

The code is a Cargo workspace with two crates:

- `crates/oreyard-core`: the library with all the logic, shared with the app: downloads and Java,
  running and stopping servers, players and the friends list, their faces (from their Minecraft
  skins) and play time, chat, backups, `server.properties`, the launcher's version, PC and server
  usage, playit.gg tunnels, and newer releases of Oreyard.
- `crates/oreyard-cli`: the `oreyard` command, a thin layer over the core.

```sh
cargo test                                   # unit tests, offline
cargo test -p oreyard-core -- --ignored      # also checks the live Mojang, TLauncher, PaperMC and Adoptium APIs
cargo clippy --all-targets
cargo run -p oreyard -- list                 # run without installing
```

## Licence

Oreyard is free software under the [GNU General Public License](LICENSE), version 3 or (at your option)
any later version. You can use, change and share it. If you share it, changed or not, you have to
share its code under the same licence too. It comes with no warranty.

The libraries it is built with have their own licences, listed in
[THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt).

## Not affiliated with Mojang

Oreyard is not an official Minecraft product and is not approved by or associated with Mojang or
Microsoft.
