# Troubleshooting

Find your symptom, then follow the fix. Most "invisible server" problems come
from one of a few settings, and the log tells you which.

| What you see | Go to |
|---|---|
| Players can connect by IP but the server is not in the browser or Steam group list | [The server is not showing up](#the-server-is-not-showing-up) |
| The container exits at start with a banner or an `EXTRA_ARGS` message | [Rejected flags](#rejected-flags) |
| The container stops, loops, or never finishes the first start | [The server will not start](#the-server-will-not-start) |
| A log line looks alarming | [Reading the boot log](#reading-the-boot-log) |
| `data/` is far bigger or different than you expected | [The volume is not what you expect](#the-volume-is-not-what-you-expect) |
| Only four players can join | [Players cannot see more than four slots](#players-cannot-see-more-than-four-slots) |

## The server is not showing up

First check `/status`: a server that says `Sleeping (no players)` was stopped on purpose after `IDLE_STOP_MINUTES` without players. Run `/restart` to start it.

The server can be healthy (map loaded, no errors, direct `connect <ip>:27015`
works) and still never appear in the server browser or the Steam group list.
Discovery needs the server to answer A2S queries (the query protocol browsers
use), and several settings stop that without any error.

### 1. Check the log

About one to two minutes after start, `l4d2d` prints one of two results:

```text
 INFO l4d2d::server::supervisor: Self-check OK: server answers A2S queries on UDP 27015 (discoverable).
```

- `Self-check OK`: the server answers queries. Normal. If it is still invisible,
  look at the Steam group and firewall rows below.
- A `SELF-CHECK FAILED` block: the process runs but answers nothing. The block
  lists the usual causes; the table below extends it.

The check runs once per container start (12 tries, 10 seconds apart), not after
a Discord `/restart`.

Each line starts with its level (`INFO`, `WARN`, `ERROR`) and the part of the
program that wrote it, for example `l4d2d::server::supervisor` or
`l4d2d::setup::bootstrap`. The game server's own output has no such prefix. Add
timestamps with `podman logs -t`, and change the detail with `RUST_LOG` (see
[configuration.md](configuration.md)).

### 2. Ask the server from the host

This sends one A2S query to the address clients use:

```bash
python3 - <<'EOF'
import socket
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.settimeout(3)
s.sendto(b"\xff\xff\xff\xffTSource Engine Query\x00", ("<server-ip>", 27015))
try:
    print("reply:", s.recvfrom(4096)[0][:20])   # 9-byte S2C_CHALLENGE is a valid reply
except socket.timeout:
    print("NO REPLY - the server is not discoverable")
EOF
```

### 3. Match the cause

| Cause | Symptom | Fix |
|---|---|---|
| `-insecure` in `EXTRA_ARGS` | No A2S reply at all; direct connect still works | Remove it. It is refused at startup, see [Rejected flags](#rejected-flags). |
| `-nomaster` in `EXTRA_ARGS` | No A2S reply; never registers with the master server | Remove it. |
| `sv_lan 1` | No master server heartbeat, no Steam auth | Leave `sv_lan` at `0` (the value `l4d2d` writes). |
| No inbound UDP `27015` (firewall, missing port forward) | A2S works locally but not from the internet | Forward UDP `27015` and `STEAM_PORT` (default `26901`) to the host. |
| Wrong `STEAM_GROUP_ID` | A2S fine, but the group server list stays empty | Use the numeric group ID, not the group URL. |
| `STEAM_GROUP_EXCLUSIVE=1` | Server hidden until one player joins it from a lobby | Set it to `0` for immediate visibility. |
| `SERVER_PASSWORD` set | Players are prompted, and L4D2 can hang on that prompt | Leave `SERVER_PASSWORD` empty. |
| Host networking in use but the port is already bound | The server starts, nothing is reachable | Run `ss -lunp \| grep 27015`: the game port must be free. |

Why `-insecure` is fatal:

- It is a server launch option that turns off the Steam/VAC layer (Valve's
  anti-cheat and authentication).
- The engine then drops every A2S query, so no browser can find the server.
- The game port still accepts connections, which is why the server looks healthy.
- It has no use on a public dedicated server; it exists to load unsigned
  modules into a listen server.

## Rejected flags

Rather than start an invisible server, `l4d2d` refuses to launch (exit code
`1`, with a `CONFIGURATION ERROR - refusing to start` banner in the log) when
`EXTRA_ARGS` contains any of these. Quoting does not get around it.

| Flag | Why it is refused |
|---|---|
| `-insecure` | Disables the Steam/VAC layer, after which the server answers no A2S queries at all (`INFO`, `PLAYER` and `RULES` are silently dropped). |
| `-nomaster` | Stops the server registering with the Steam master server, so it can never be discovered. |
| `-lan` | LAN mode disables the master server heartbeat and Steam authentication. |
| `sv_lan 1` / `+sv_lan 1` | Same as above: local network only. Any non-zero value is refused. |

An `EXTRA_ARGS` value with unbalanced quotes is refused too, and passwords after
`+rcon_password`, `+sv_password` and `+password` are shown as `***` in the log.

## The server will not start

`l4d2d` checks its settings, then installs or updates the game files, then
starts the engine. Every failure below stops the start with exit code `1`; with
`restart: unless-stopped` the container then tries again.

| What the log says | Cause | Fix |
|---|---|---|
| `CONFIGURATION ERROR - refusing to start` | A setting is invalid: bad `PORT`, `MAPS_MAX_TOTAL_MB`, a non-numeric Discord ID, a double quote or line break in `SERVER_NAME`, `SERVER_PASSWORD`, `STEAM_GROUP_ID` or `STEAM_GROUP_EXCLUSIVE` | The banner names the setting. Fix it in `.env` and restart. |
| `Failed to check releases on Delnegend/l4d2-server-container` and no install in `data/` | First start, and GitHub cannot be reached or is rate limiting you | Check the network. If GitHub reports a rate limit, set a read-only `GITHUB_TOKEN` in `.env`. |
| `No 'vanilla-*' releases exist` | No packaged game files have been published yet | Run the **Upstream Vanilla Release** workflow on GitHub; see [maintenance.md](maintenance.md#vanilla-server-releases). |
| `Installing ... failed: checksum mismatch` | A downloaded part is corrupt | Restart: the install starts over. |
| `A previous install ... was cut short; installing again over it.` | The container was stopped while unpacking (the `.installing` file in `data/` marks this) | Nothing to do. Let it finish. |
| `Could not check for updates ... Continuing with installed version` | GitHub is unreachable but a full install exists | Warning only. The server starts on the files it has. |
| `... is missing or not executable` (`srcds_run`) | `data/` is not writable by the container user, or something in it hides the install | Make `data/` writable by UID 1000 (`steam`). Compose does this with `userns_mode: keep-id` and `user: "1000:1000"`. |
| `The server exited 5 times within 10 minutes; giving up.` | The engine keeps crashing | Read the game output above that line. `l4d2d` exits and the restart policy takes over. |

A release with no `sha256sums.txt` is installed unchecked, with a warning.

## Reading the boot log

Lines that look alarming and are not:

| Line | Meaning |
|---|---|
| `maxplayers set to 18` | The engine's hard-coded client limit. It overwrote whatever was requested; see [eight-players.md](eight-players.md). |
| `Unable to load plugin "addons/metamod/bin/linux64/server"` | Expected. The image removes the 64-bit MetaMod module because the engine is a 32-bit build. |
| `Unknown command "mat_bloom_scalefactor_scalar"` | The engine asking for a console variable from its own config. |
| `S_API FAIL SteamAPI_Init() failed; create pipe failed` | The first Steam init attempt, before the real one. Followed by `VAC secure mode is activated` and `Connection to Steam servers successful`. |
| `Couldn't find any entities named fire13_timer…` | Map script bookkeeping during load. Normal. |
| `Parent cvar in server.dll not allowed` | Engine chattiness. |
| `Server is hibernating` | L4D2 hibernates when empty. It still answers A2S, so it stays listed. |

Lines that matter:

| Line | Meaning |
|---|---|
| `Self-check OK: server answers A2S queries` | The server is discoverable. |
| `SELF-CHECK FAILED` | Running but answering nothing. See [The server is not showing up](#the-server-is-not-showing-up). |
| `WARN l4d2d::setup::bootstrap: …/server.cfg differs from what l4d2d writes` | Your hand-edits to `server.cfg` are about to be discarded. Move them to `server_custom.cfg`. |
| `exec: couldn't exec …` | An `exec` line in a config file. `server_custom.cfg` is pasted into `server.cfg` as-is, so it must not contain `exec`. |
| `[SM] Unable to load plugin "X": Could not find required plugin "left4dhooks"` | `left4dhooks` did not load. It ships in the image, so look for an earlier `[SM]` line saying why. |
| `[SM] Unable to load plugin "X": unsupported feature set; code is too new` | The plugin is compiled against a newer SourceMod than this image ships. Check `SOURCEMOD_BRANCH`. |

## The volume is not what you expect

`data/` is large (about 10 GB) because `l4d2d` installs the whole game into it
on first start. The image itself holds no game files.

The game files are real files. The mod files under `data/left4dead2/addons/`
(SourceMod, MetaMod, l4dtoolz) are symlinks into `/opt/l4d2-overlay` inside the
container, so they look broken when listed from the host. That is normal.

```bash
du -sh data/
ls -l data/left4dead2/addons/l4dtoolz.so   # symlink into /opt/l4d2-overlay
```

Your own files are real directories in `data/left4dead2/`: `cfg/` (configs),
`maps/` and `addons/` (custom maps), `scripts/` (custom scripts). The server log
is `data/console.log`.

If `data/` is missing files or `srcds_run` fails to launch, check that `data/`
is a directory the container user (UID 1000, `steam`) can write to.

## Players cannot see more than four slots

That is a client-side limit, not a server one. See
[eight-players.md](eight-players.md#getting-players-in-is-a-client-problem).
