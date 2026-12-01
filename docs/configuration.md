# Configuration

Two layers: environment variables, and config files on the volume. The
environment is the source of truth for the *rendered* `server.cfg`; the volume's
`server_custom.cfg` is the source of truth for everything the environment does
not cover.

## Environment variables

Copy `.env.example` to `.env` and edit it. Compose passes each of these through.

| Variable | Default | Renders / does |
|---|---|---|
| `GAME_MANIFEST` | the image's `ARG` | Steam depot manifest id to install. Empty uses the version baked into the image; see [maintenance.md](maintenance.md#updating-the-game). |
| `SERVER_MODE` | `8players` | Mode: `8players` (default 8-player co-op), `sourcemod` (4-player with admin tools), or `vanilla` (pure 4-player). |
| `PORT` | `27015` | `-port` |
| `STEAM_PORT` | `26901` | `-sport` |
| `SERVER_NAME` | `Left 4 Dead 2 Dedicated Server` | `hostname` |
| `RCON_PASSWORD` | random, new on every start | `rcon_password`. When unset, `l4d2d` makes up a 24-character password for that run and logs one line saying so; the Discord map switcher uses it automatically. Set it only if you want to use the remote console from outside. An empty value, or one with a double quote or line break, stops the server from starting. The example passwords from older versions of this project (`ChangeMeRcon123`, `ChangeThisRconPassword123`, `ChangeThisRcon123`) are accepted but logged as a warning: change them. |
| `SERVER_PASSWORD` | `""` | `sv_password`. Leave empty; see below. |
| `DEFAULT_MAP` | `c1m1_hotel` | `+map` |
| `STEAM_GROUP_ID` | `""` | `sv_steamgroup`. Numeric ID, **not** the group URL. Empty disables group advertising. |
| `STEAM_GROUP_EXCLUSIVE` | `0` | `sv_steamgroup_exclusive`. `1` hides the server until a player joins it from a lobby. |
| `SV_CONSISTENCY` | `0` | `sv_consistency`: `0` or `1`. Must stay `0` for more than four survivors. |
| `SV_PURE` | `0` | `sv_pure`: `-1`, `0`, `1` or `2`. |
| `ADMIN_USERS` | `""` | Comma-separated SteamIDs granted root admin in SourceMod (e.g. `STEAM_1:0:12345678, 76561198012345678`). |
| `BLOCK_NO_STEAM_LOGON` | `1` | Loads the plugin that stops the engine dropping players with "No Steam logon". `0` leaves it unlinked; SourceMod modes only, `vanilla` never loads plugins. |
| `EXTRA_ARGS` | `""` | Appended to the `srcds_run` command line. Certain flags are rejected at startup; see [troubleshooting.md](troubleshooting.md#rejected-flags). |
| `DISCORD_TOKEN` | `""` | Bot token for the Discord control bot. Empty turns the bot off. See [discord.md](discord.md). |
| `DISCORD_ALLOWED_USERS` | `""` | Comma-separated Discord user IDs allowed to use the bot. Empty means nobody. |
| `DISCORD_GUILD_ID` | `""` | Discord server ID that gets its own instant copy of the slash commands. Empty: they work in every server the bot is in. DMs with the bot work either way. |
| `MAPS_MAX_SIZE_MB` | `4096` | Largest file `/download-map` will download, and the most a ZIP may unpack to. |
| `RUST_LOG` | `""` | How much `l4d2d` logs, in the [`tracing` filter format](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html). Empty (or invalid) keeps the default, `warn,l4d2d=info`: this program at `info`, libraries at `warn`. `error` is quiet, `info` also shows the Discord library's connection lines. Does not affect the game server's own output. |

Text values that end up inside `server.cfg` (`SERVER_NAME`, `RCON_PASSWORD`,
`SERVER_PASSWORD`, `STEAM_GROUP_ID`, `STEAM_GROUP_EXCLUSIVE`) must not contain a
double quote or a line break; the server refuses to start and names the
variable. `server.cfg` is written readable by its owner only, since it holds the
passwords. `PORT` must be 1 to 65535. In `EXTRA_ARGS`, the checks for the
rejected flags look at the arguments after quotes are removed, and the value
after `+rcon_password` or `+sv_password` is hidden (`***`) wherever
`l4d2d` logs the arguments.

### Admin users

`ADMIN_USERS` populates `addons/sourcemod/configs/admins_simple.ini` on startup:
- Supports Steam2 (`STEAM_1:0:12345678`), Steam64 (`76561198012345678`), and Steam3 (`[U:1:12345678]`).
- Grants full root admin access (`99:z`) by default.
- Custom flags can be passed per user with `@flags` (e.g. `STEAM_1:0:12345678@bce`).
- When running in `vanilla` mode, admin setup is skipped since SourceMod is not loaded.

**Player count is governed by the mode.** The image launches with `+maxplayers 8` in `8players` mode, or `+maxplayers 4` in `sourcemod` and `vanilla` modes; see [eight-players.md](eight-players.md).

> **`SERVER_PASSWORD` is best left empty.** L4D2 has a long-standing bug where
> the password prompt hangs when `sv_allow_lobby_connect_only` is `0`, which is
> what the template sets. `l4d2d` logs a note when it is non-empty.

`GAME_MANIFEST` is the build-time pin that specifies the game depot manifest.
Leaving it empty in `.env` leaves the image's baked version in force.

## Config file precedence

`server.cfg` is regenerated on **every** start. Three inputs are combined, in
this order, and the last one wins:

```text
server.cfg.template          baked into the image
        +
/defaults/server_custom.cfg  image-level cvars (l4dtoolz's, see
                            eight-players.md)
        +
/data/left4dead2/cfg/server_custom.cfg   yours, on the volume
        =
/data/left4dead2/cfg/server.cfg          the file the engine actually reads
```

So:

- **Do not edit `server.cfg`.** It is overwritten every start; `l4d2d`
  logs a warning when it notices your edits are about to be discarded.
- **Do edit `server_custom.cfg`.** It is created on first start, never
  overwritten, and appended verbatim; later values override earlier ones, so
  you can shadow anything the image sets:

  ```bash
  echo 'sv_maxplayers 12' >> data/left4dead2/cfg/server_custom.cfg
  ```

- **No `exec` lines in `server_custom.cfg`.** The engine resolves `exec`
  against the install root, which lives in the image rather than the volume, so
  it silently finds nothing. `l4d2d` appends the file instead; see
  [architecture.md](architecture.md#one-engine-quirk-worth-knowing).

## Cvars the engine does not have

Do not add these: the engine logs `Unknown command` for each and does nothing:

| Cvar | Note |
|---|---|
| `sv_minupdaterate`, `sv_maxupdaterate` | Do not exist in L4D2. They appear in l4dtoolz's tickrate list, but only for servers that register them; the shipped builds do not. |
| `sv_client_min_interp_ratio`, `sv_client_max_interp_ratio` | Also absent. Same list, same story. |
| `sv_hibernate_when_empty` | Absent; L4D2 hibernates automatically and still answers A2S, so nothing is needed to keep an empty server listed. |

A harmless one you will see in every log is
`Unknown command "mat_bloom_scalefactor_scalar"`: the engine asking for a
console variable from its own config. Nothing to do about it.

If you are unsure whether a cvar exists, pass it as a launch argument
(`EXTRA_ARGS="+some_cvar 1"`): the engine reports unknown cvars on the
command line, unlike in a config file, where it stays quiet.

## Custom maps and campaigns

| Content | Path | Kind |
|---|---|---|
| Custom map or campaign (`.vpk`) | `data/left4dead2/addons/` | real files on the volume; the folder the engine mounts addon VPKs from |
| Loose map (`.bsp`) | `data/left4dead2/maps/` | real directory on the volume |
| Campaign rotation | `data/left4dead2/mapcycle.txt` | real file |

All of it is real files on the volume, dropped-in content sitting beside the
stock content rather than replacing it. The Discord bot's `/download-map`
and `/delete-map` commands add and delete the VPKs in `addons/` for you; see
[discord.md](discord.md). New or deleted VPKs take effect on the next restart.

## SourceMod and MetaMod

`data/left4dead2/addons/sourcemod` and `.../metamod` are refreshed from the
overlay the image carries on every start, so an image update does reach a volume
that already has the right game build. Files you add under those names survive
in the meantime, the copy overwrites same-named files and deletes nothing, but
they are **not** durable: an install swap removes the whole of `addons/`,
`left4dead2/cfg` being the only exception. Installing a plugin needs one
deliberate step first.

How to add a plugin, a MetaMod extension, or a custom map, and when a mod
belongs in the image rather than on the volume, is in
[mods.md](mods.md).

## What is not configurable, and why

| Thing | Why |
|---|---|
| Player count | The engine hard-codes MaxClients at 18 and overwrites `maxplayers` on startup. See [eight-players.md](eight-players.md). |
| Game files | Downloaded on the first start of a volume from `GAME_MANIFEST`, then left alone. See [maintenance.md](maintenance.md). |
| Mod versions | Baked per image tag, applied on every start. |
