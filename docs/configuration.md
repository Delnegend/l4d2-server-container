# Configuration

Put common settings in `.env`. Put any other game setting (a "cvar", a console
variable) in `data/left4dead2/cfg/server_custom.cfg`. Never edit `server.cfg`:
`l4d2d` writes it again at every start.

| File | Use it for | You edit it? |
|---|---|---|
| `.env` (copy of `.env.example`) | The variables below | Yes |
| `data/left4dead2/cfg/server_custom.cfg` | Any other cvar | Yes. Created on first start, never overwritten. |
| `data/left4dead2/cfg/server.cfg` | What the engine actually reads | No. Written by `l4d2d` on every start, with `server_custom.cfg` appended. |

## Environment variables

Compose passes the variables listed in `compose.yml`, plus everything else in
`.env`. A variable that is not in these tables is ignored.

### Server

| Variable | Default | What it does |
|---|---|---|
| `PORT` | `27015` | Game port (`-port`). Must be 1 to 65535. |
| `STEAM_PORT` | `26901` | Steam port (`-sport`). |
| `SERVER_NAME` | `Left 4 Dead 2 Dedicated Server` | `hostname`, the name in the server list. |
| `SERVER_PASSWORD` | `""` | `sv_password`. Leave empty (see below). |
| `STEAM_GROUP_ID` | `""` | `sv_steamgroup`. The numeric ID, **not** the group URL. Empty turns group listing off. |
| `STEAM_GROUP_EXCLUSIVE` | `0` | `sv_steamgroup_exclusive`. `1` hides the server until a player joins it from a lobby. |
| `ADMIN_USERS` | `""` | SteamIDs that get SourceMod admin. See [Admin users](#admin-users). |
| `EXTRA_ARGS` | `""` | Added to the end of the `srcds_run` command line. See [Rejected flags](#rejected-flags-in-extra_args). |

### Discord bot

| Variable | Default | What it does |
|---|---|---|
| `DISCORD_TOKEN` | `""` | Bot token. Empty turns the bot off. Setup: [discord.md](discord.md). |
| `DISCORD_ALLOWED_USERS` | `""` | Discord user IDs allowed to use the bot, separated by commas. Empty means nobody. A value that is not a number stops the start. |
| `DISCORD_GUILD_ID` | `""` | One Discord server that gets the slash commands instantly. Empty: every server the bot is in. DMs work either way. |
| `IDLE_STOP_MINUTES` | `30` | Stops the game server after this many minutes with nobody on it. It stays stopped (the container and the bot keep running) until `/restart` in Discord starts it again. `0` turns it off. Ignored without a Discord bot and at least one allowed user, because nobody could wake it. See [discord.md](discord.md#commands). |
| `MAPS_MAX_TOTAL_MB` | `10240` | Most all custom maps together may take up (10 GB). Counts the `.vpk` files in `addons/`. `/download-map` refuses what does not fit. No per-map limit. Must be a whole number above 0. |

### Other

| Variable | Default | What it does |
|---|---|---|
| `RUST_LOG` | `""` | How much `l4d2d` (this container's own program) logs, in the [`tracing` filter format](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html). Empty or invalid keeps `warn,l4d2d=info`. `error` is quiet. Does not affect the game's own output. |
| `GITHUB_TOKEN` | unset | Optional. Sent with the start-up check for a new game release. Not in `.env.example`. Hidden from the game process. |
| `L4D2_IMAGE` | `ghcr.io/delnegend/l4d2-server-container:latest` | Read by `compose.yml` only, to pick the image. Not passed to the container. |
| `DATA_DIR`, `OVERLAY_DIR` | `/data`, `/opt/l4d2-overlay` | Paths inside the container. Do not set. |

### Value rules

- `SERVER_NAME`, `SERVER_PASSWORD`, `STEAM_GROUP_ID` and
  `STEAM_GROUP_EXCLUSIVE` must not contain a double quote or a line break. The
  server refuses to start and names the variable.
- `server.cfg` is readable by its owner only, since it holds passwords.

### Mods

MetaMod, SourceMod, Left 4 DHooks and the No-Steam-logon plugin (it bypasses "No
Steam logon" drops) always load. `l4dtoolz` and the 5+ survivor plugins load only
in the 8-player mode.

The **player mode** (4 players, the default, or 8 players) is not a variable.
It is chosen in Discord with `/mode`, saved in `.mode` on the data volume, and
applied by restarting the server. See [discord.md](discord.md#mode).

## Fixed settings (not variables)

| Setting | Value | To change it |
|---|---|---|
| Start map | `c1m1_hotel` | Use `/change-map` once the server is up. |
| `rcon_password` | Random, 24 characters, new at every start | Cannot. Only `l4d2d` uses it, for map switching. Do not set `rcon_password` in `server_custom.cfg` or `EXTRA_ARGS`: it would replace the generated one and `/change-map` could no longer log in. |
| `sv_consistency`, `sv_pure` | `0` | Put the cvar in `server_custom.cfg`, which is added last and wins. Both checks can reject custom models and sounds; `sv_consistency` also breaks 5+ survivor play. |
| `sv_voiceenable` | `0` | Cannot. In-game voice is off on purpose; enabling it in `EXTRA_ARGS` or `server_custom.cfg` stops the start. |
| Player count | 8 | See [eight-players.md](eight-players.md). |
| Game files | Newest `vanilla-*` release of `Delnegend/l4d2-server-container` on GitHub | Checked at every start; installed when it differs from the volume. If GitHub cannot be reached, an existing install is used as is. See [maintenance.md](maintenance.md). |
| Mod versions | Baked per image tag | Applied on every start. |

## Admin users

When `ADMIN_USERS` is not empty, it is written to
`addons/sourcemod/configs/admins_simple.ini` at every start.

- Accepts Steam2 (`STEAM_1:0:12345678`), Steam64 (`76561198012345678`) and Steam3 (`[U:1:12345678]`) IDs, separated by commas.
- Each user gets full root admin (`99:z`) by default.
- Custom flags go after `@`: `STEAM_1:0:12345678@bce`.

## SERVER_PASSWORD

Leave it empty. L4D2 has a long-standing bug where the password prompt hangs
when `sv_allow_lobby_connect_only` is `0`, which is what `l4d2d` writes.
`l4d2d` logs a warning when the variable is not empty.

## VAC is off

`l4d2d` always starts the server with `-insecure`, which turns VAC (Valve
Anti-Cheat) off. Why: the Linux game client crashes often on VAC servers, and
the Windows client under Proton makes players disable their mods to join one.
Normal: the log says `VAC secure mode disabled`, and the server still answers
queries and shows in the Steam group list. There is no setting to turn VAC back
on.

## In-game voice is off

`l4d2d` always starts the server with `+sv_voiceenable 0` and writes
`sv_voiceenable 0` in `server.cfg`, turning in-game voice chat off. Why: to
close the Source 1 voice codec attack surface. Setting `sv_voiceenable` to any
non-zero value in `EXTRA_ARGS` or `server_custom.cfg` (including via `sm_cvar`)
refuses to start the server.

## Rejected flags in EXTRA_ARGS

The server refuses to start if `EXTRA_ARGS` contains `-nomaster`, `-lan`,
`sv_lan 1` (each keeps the server out of the public list) or `sv_voiceenable 1`
(in-game voice is forbidden). Details:
[troubleshooting.md](troubleshooting.md#rejected-flags).

- The check runs after quotes are removed, so `"-nomaster"` and `sv_voiceenable "1"` are caught too.
- Setting `sv_voiceenable` to a non-zero value in `server_custom.cfg` is refused with the same banner.
- In `l4d2d` logs, the value after `+rcon_password`, `+sv_password` or `+password` is shown as `***`.

## Config file precedence

`l4d2d` writes `server.cfg` on **every** start, then appends your
`server_custom.cfg` at the very end. The last value wins, so yours overrides
everything above it.

```text
generated by l4d2d (in this order):
  name and passwords, region, visibility, rates,
  sv_consistency 0, sv_pure 0, sv_voiceenable 0, logging,
  sv_force_unreserved 1, sv_maxplayers 8, precache_all_survivors 1
        +
/data/left4dead2/cfg/server_custom.cfg   yours, on the volume, added last
        =
/data/left4dead2/cfg/server.cfg          the file the engine actually reads
```

- **Do not edit `server.cfg`.** `l4d2d` logs a warning when it is about to discard your edits.
- **Do edit `server_custom.cfg`.** It is appended as is, so later values override earlier ones:

  ```bash
  echo 'sv_maxplayers 12' >> data/left4dead2/cfg/server_custom.cfg
  ```

- **No `exec` lines in `server_custom.cfg`.** The engine looks for them in the
  install root, which is not on the volume, so it silently finds nothing. See
  [architecture.md](architecture.md#one-engine-quirk-worth-knowing).

## Cvars the engine does not have

Do not add these. The engine logs `Unknown command` and does nothing.

| Cvar | Note |
|---|---|
| `sv_minupdaterate`, `sv_maxupdaterate` | Do not exist in L4D2. They appear in l4dtoolz's tickrate list only for servers that register them; the shipped builds do not. |
| `sv_client_min_interp_ratio`, `sv_client_max_interp_ratio` | Also absent, same story. |
| `sv_hibernate_when_empty` | Absent. L4D2 hibernates by itself and still answers server-list queries, so an empty server stays listed. |

`Unknown command "mat_bloom_scalefactor_scalar"` appears in every log. The
engine is asking for one of its own variables. Ignore it.

To test whether a cvar exists, pass it as `EXTRA_ARGS="+some_cvar 1"`. The
engine reports unknown cvars on the command line but stays quiet in a config
file.

## Custom maps and campaigns

| Content | Path |
|---|---|
| Custom map or campaign (`.vpk`) | `data/left4dead2/addons/` |
| Loose map (`.bsp`) | `data/left4dead2/maps/` |
| Campaign rotation | `data/left4dead2/mapcycle.txt` |

- All of these are real files on the volume, next to the stock content.
- `/download-map` and `/delete-map` add and remove the VPKs in `addons/` for you ([discord.md](discord.md)).
- New or deleted VPKs take effect on the next restart.

## SourceMod and MetaMod

On every start, `l4d2d` links the image's mod files into `data/left4dead2/addons/`
(as symlinks into `/opt/l4d2-overlay`). An image update therefore reaches an
existing volume.

- A file you add under `addons/sourcemod` or `addons/metamod` stays, unless it has the same name as an image file (then the link replaces it).
- Game updates unpack over the install and delete nothing, so your files survive them.

To add a plugin, an extension or a map, and to decide between the volume and
the image, see [mods.md](mods.md).
