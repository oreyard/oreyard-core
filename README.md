<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/oreyard-logo-dark-bg.svg">
    <img src="assets/oreyard-logo-light-bg.svg" alt="Oreyard" width="320">
  </picture>
</p>

<p align="center">Create, run and back up Minecraft servers from your terminal.</p>

> [!IMPORTANT]
> **Oreyard Core has moved into [oreyard/oreyard](https://github.com/oreyard/oreyard)**, with its whole history.
> Its code is now in [`crates/oreyard-core`](https://github.com/oreyard/oreyard/tree/main/crates/oreyard-core),
> and the `oreyard` command comes with the Oreyard app (`oreyard --help`) from version 0.1.10, with nothing else
> to install. This repository is kept read-only; its releases up to 0.1.9 stay here. Please open issues and pull
> requests on [oreyard/oreyard](https://github.com/oreyard/oreyard).

<p align="center">
  <a href="https://oreyard.suraniharsh.com/github"><b>Website</b></a> ·
  <a href="https://github.com/oreyard/oreyard/releases/latest"><b>Download</b></a> ·
  <a href="https://discord.gg/vnRXtwZqG2"><b>Discord</b></a>
</p>

Oreyard sets up a Paper, Vanilla or Fabric server with one command: it downloads the server, checks
it, and gets the right Java for it, so you never install Java by hand. Then it runs the server with
its live console and stops it safely, backs up and restores your worlds, and puts in mods, plugins,
data packs and shaders from Modrinth.

This repository is Oreyard Core: the part of [Oreyard](https://github.com/oreyard/oreyard) that does
the work, and the `oreyard` command, written in Rust. Looking for the app, with windows and buttons?
[Get Oreyard](https://github.com/oreyard/oreyard).

> **Status: early.** For Linux and Windows, Java Edition only (Paper, Vanilla and Fabric).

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

- `--type paper`, `--type vanilla` or `--type fabric`. Paper is faster and supports plugins; Fabric is
  Mojang's server with Fabric Loader, for mods.
- `--version` defaults to the latest full release.
- `--memory` is in megabytes (default 2048).
- `--accept-eula` accepts [Mojang's EULA](https://aka.ms/MinecraftEULA), which every Minecraft server
  needs.
- `--offline` lets players without a bought Minecraft account join (see below).

Downloads are checked against the checksums Mojang, PaperMC, Fabric and Modrinth publish.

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

### Mods

Fabric servers (`--type fabric`) take mods from [Modrinth](https://modrinth.com), by the mod's
name there:

```sh
oreyard mods search survival biomes        # Fabric mods for the server's Minecraft version
oreyard mods add survival biomes-o-plenty  # with the mods it needs, and Fabric API
oreyard mods list survival
oreyard mods update survival
oreyard mods remove survival biomes-o-plenty   # and what was only there for it
```

The server must be stopped; changes count from its next start. Every file is checked against
Modrinth's SHA-512 before it goes in `mods/`, and the world is backed up first (unless the newest
backup already holds it as it is). Oreyard takes the newest release or beta made for the server's
Minecraft version. What it put in is listed in the server's `oreyard-addons.json`; mods you put in
`mods/` yourself are left alone. Mods that only run in players' Minecraft (like Sodium) are listed but
not put in the server.

Players need most mods in their own Minecraft too. `oreyard mods pack survival` saves
`survival.mrpack`, a small file that lists the server's Minecraft version, its Fabric version and
every mod that runs in players' Minecraft. Friends open it in the
[Modrinth App](https://modrinth.com/app) or [Prism Launcher](https://prismlauncher.org), which
download it all from Modrinth.

Paper servers take plugins the same way: `oreyard mods search survival` finds Paper (and Spigot and
Bukkit) plugins for its Minecraft version, and `oreyard mods add survival luckperms` puts one in
`plugins/` with the plugins it needs. Friends need nothing for them, so search leaves out plugins that
need a mod in players' Minecraft.

Data packs work in any server: `oreyard mods add survival terralith --datapack` puts one in the world's
`datapacks` folder (`list`, `search`, `remove` and `update` take `--datapack` too). A server can also
offer players a resource pack: `oreyard mods resourcepack survival low-on-fire` sets it in
`server.properties` with its SHA-1, and Minecraft downloads it from Modrinth when a player joins (they can
say no). Both count from the server's next start.

A world can also have a shader, which changes how it looks in players' Minecraft (light, shadows,
water). `oreyard mods shaders survival` finds them, `oreyard mods shader survival
complementary-reimagined` picks one. The server doesn't change: the shader goes in the friends' pack
with [Iris](https://modrinth.com/mod/iris) and Sodium, turned on. Any type of server can have one,
Vanilla and Paper too, since they let in players whose Minecraft runs Fabric.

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
│                     and oreyard-addons.json (the mods Oreyard put in)
├── backups/<name>/   dated backups
├── java/<version>/   Java that Oreyard downloaded itself
├── faces/            players' faces, for the app
├── playit/           the app's playit.gg key and addresses
├── profile.toml      the app's settings (your Minecraft name, theme, notifications, sharing numbers)
└── stats.json        the anonymous numbers the app has sent
```

On Windows, the folder is `%LOCALAPPDATA%\oreyard`. The `oreyard` command itself sends nothing.

Set `OREYARD_HOME` to use another folder, e.g. to try things out:

```sh
OREYARD_HOME=/tmp/oreyard-test oreyard new test
```

### Java

Each Minecraft version needs a particular Java version. Oreyard uses a matching Java from your system
if there is one (`$JAVA_HOME`, your `PATH` or `/usr/lib/jvm`), and otherwise downloads
[Eclipse Temurin](https://adoptium.net) into its own folder, or
[Azul Zulu](https://www.azul.com/downloads/) if Temurin's download service doesn't work.

## Development

The code is a Cargo workspace with two crates:

- `crates/oreyard-core`: the library with all the logic, shared with the app: downloads and Java,
  running and stopping servers, players and the friends list, their faces (from their Minecraft
  skins) and play time, chat, backups, `server.properties`, the launcher's version, PC and server
  usage, playit.gg tunnels, and newer releases of Oreyard.
- `crates/oreyard-cli`: the `oreyard` command, a thin layer over the core.

```sh
cargo test                                   # unit tests, offline
cargo test -p oreyard-core -- --ignored      # also checks the live Mojang, TLauncher, PaperMC, Adoptium and Azul APIs
cargo clippy --all-targets
cargo run -p oreyard -- list                 # run without installing
```

## AI use

Most of Oreyard's code is written with AI. I decide what goes in and test releases on my own
servers. If something looks wrong, please [open an issue](https://github.com/oreyard/oreyard-core/issues).

## Help and ideas

Questions, ideas, or a world to show off: come to the [Oreyard Discord](https://discord.gg/vnRXtwZqG2).
Found something broken? [Open an issue](https://github.com/oreyard/oreyard-core/issues). Guides about
Minecraft servers are on [the website](https://oreyard.suraniharsh.com/learn).

## Licence

Oreyard is free software under the [GNU General Public License](LICENSE), version 3 or (at your option)
any later version. You can use, change and share it. If you share it, changed or not, you have to
share its code under the same licence too. It comes with no warranty.

The libraries it is built with have their own licences, listed in
[THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt).

## Not affiliated with Mojang

Oreyard is not an official Minecraft product and is not approved by or associated with Mojang or
Microsoft.
