# More than four survivors

The server starts with 4 players; `/mode` in Discord switches it to 8 (see
[below](#switching-between-four-and-eight-players)). For 8, the image lifts L4D2's four-survivor
co-op cap with l4dtoolz (a MetaMod extension) and a set of SourceMod plugins.
Players still need a way past the four-slot game lobby: see
[Getting players in](#getting-players-in-is-a-client-problem).

## Why four, and why `+maxplayers` does not help

Two separate limits are involved, and they are easy to mix up.

| Limit | Value | What controls it |
|---|---|---|
| Client slots (MaxClients) | **18, hard-coded** | The engine. It overwrites `maxplayers` at start-up, so `+maxplayers 8` and a `maxplayers 4` cvar are both discarded. The log prints `maxplayers set to 18` either way. |
| Co-op campaign survivors | **4** | The Steam **lobby reservation** the server registers. While a lobby cookie exists, the game caps campaigns at 4 and versus at 8. |

On a running server, `+maxplayers 8`, `+maxplayers 4` and `maxplayers 4` in
`server.cfg` all gave `maxplayers set to 18`. l4dtoolz's documentation agrees:
*"The engine's default value is 18."*

So `+maxplayers 8` only locks 8 slots. Lifting the 4-survivor cap is the job of
l4dtoolz.

## What the image does

### l4dtoolz and three cvars

l4dtoolz 2.5.1 ([source](https://github.com/lakwsh/l4dtoolz)) is staged in the
image's mod overlay. `l4d2d` writes three cvars at the end of the generated
`server.cfg`:

| Cvar | Value | Effect |
|---|---|---|
| `sv_force_unreserved` | `1` | Drops the lobby reservation, so the cap of 4 lifts. It sets `sv_allow_lobby_connect_only` to `0` and stops lobby matching, so no lobby cookies are issued. It is l4dtoolz's built-in version of the `l4d_unreservelobby` plugin. |
| `sv_maxplayers` | `8` | The player cap itself (-1 to 31). **Not** MaxClients: that is `sv_setmax` (18 to 32), which this image leaves at the default. l4dtoolz warns against going above 31. |
| `precache_all_survivors` | `1` | Loads every survivor model up front. More than four different models in play at once would otherwise crash the server. |

All three are real engine cvars once l4dtoolz is loaded. This was checked by
passing a deliberately bogus cvar next to them on the command line: the engine
rejected the bogus one and accepted these.

### Plugins baked in

| Plugin | Role |
|---|---|
| `l4d_unreservelobby` | Removes the lobby reservation (needs Left 4 DHooks). |
| `l4dmultislots` | Gives the game spare survivor slots (needs Left 4 DHooks and the Multi-Colors include). |
| `l4d_CreateSurvivorBot` | Installed with `l4dmultislots`, together with its gamedata and include. |
| Left 4 DHooks | Library the plugins above require. Vendored in `assets/left4dhooks.zip` and checked against `LEFT4DHOOKS_SHA256`. |

`l4dmultislots` is tuned by `cfg/sourcemod/l4dmultislots.cfg`. `l4d2d` writes
it on the first start only, if the file is missing, and never overwrites it:
edit it on the volume. The values it starts with:

| Cvar | Value | Meaning |
|---|---|---|
| `l4d_multislots_max_survivors` | `10` | Most survivors the plugin allows |
| `l4d_multislots_min_survivors` | `8` | Fewest survivors the plugin keeps |
| `l4d_multislots_spawn_survivors_roundstart` | `1` | Fills the start safe room with 8 survivors at round start, so the fifth player is not the only extra one |

### Change a value

Your `server_custom.cfg` is appended after the generated cvars, so it wins and
needs no rebuild:

```bash
echo 'sv_maxplayers 12' >> data/left4dead2/cfg/server_custom.cfg
```

### Switching between four and eight players

A new server starts with 4 players. Run `/mode` in Discord and pick **8 players**
to turn all of this on, or **4 players** to turn it off again. The server
restarts each time. With 4 players it runs without `l4dtoolz` and the survivor
plugins, with `+maxplayers 4` and the Steam lobby kept, so the in-game Invite
Friends button works for players who join through a lobby. The choice is saved
in `.mode` on the data volume, so it survives container restarts.

## Why Invite Friends is greyed out

In the 8-player mode the pause menu's **Invite Friends** button is greyed out on
purpose. With 4 players (the default) it works for players who joined through a
lobby.

- The button only works for players who joined through a Steam *lobby*.
- In the 8-player mode the image removes the lobby, because a lobby would bring the four-human co-op cap back. In the 4-player mode the lobby is kept.
- Players who join by IP, the server browser or the Steam group list never use a lobby, so for them the button is off whatever the server does.

To bring a friend in, send them the server address or have them use the Steam
group list (next section).

## Getting players in is a client problem

Lifting the cap on the server does not widen the L4D2 client lobby, which only
ever offers four co-op slots. Friends need one of these:

| Way in | How | Needs a client mod? |
|---|---|---|
| Direct connect | In the client console: `mm_dedicated_force_servers <ip>:27015` (the `:27015` is optional). | No. Works immediately. |
| Steam group list | Set `STEAM_GROUP_ID` to the numeric group ID. Members see the server in the group's server list. | No. Least friction for an existing group. |
| Workshop "8 player lobby" mutation | Only the person *hosting* the lobby subscribes. Everyone else connects one of the ways above. | Host only |

## What is not in the image

The "5+ fix pack" is **not** baked in: defib, survivor identity, AFK, upgrade
pack, charger collision, ladder crash and so on. It is a long tail of plugins,
each patching one 5+ bug, and several commonly cited ones are marked broken
upstream. Only the plugins in the table above ship.

### Why Left 4 DHooks is vendored by hand

`l4d_unreservelobby` and `l4dmultislots` both require Left 4 DHooks. Without
it, SourceMod reports:

```text
[SM] Unable to load plugin "l4dmultislots.smx": Could not find required plugin "left4dhooks"
```

The build cannot download it:

- The current build (1.168/1.169) is a **forum attachment** on AlliedModders.
- That forum returns HTTP 403 to scripted downloads and headless browsers.
- No AlliedModders mirror serves it, and every `smdrop` path probed returns a soft 404.
- The last GitHub-hosted native is `peace-maker/DHooks2` v2.2.0 from **2021**, which predates *The Last Stand* and has no matching `left4dhooks.smx`.

So the zip is downloaded by hand from the bottom of that thread, committed as
`assets/left4dhooks.zip`, and pinned by checksum. It is an
`addons/sourcemod/` tree, so it drops into the same overlay as SourceMod.

This also only works on the **1.12** SourceMod branch the image builds. On the
legacy 1.11 branch `l4dmultislots` fails earlier, with `unsupported feature set;
code is too new`. 1.12 is sourcemod.net's stable channel.

### Dead ends

- **ABM** is what older write-ups pair with l4dtoolz. It is absent from the current (2026-07) community guide: treat it as obsolete.
- **`sm_cvar <name> <value>`** in `server.cfg` is the guide's way of setting plugin cvars, and it needs DHooks. For l4dtoolz's own cvars it is unnecessary: plain names work.
- **`8 Slots Lobby Mod`** (workshop 2754956355) and **`CRAZY 8 PACK`** (3054034434) are client-side addons. They change what a lobby displays, not what the server allows.

## References

- [l4dtoolz README](https://github.com/lakwsh/l4dtoolz/blob/main/README_EN.md): section 1.1 the 18 default, 1.2 `sv_maxplayers`, 1.3 the lobby cap
- [8+ Survivors In Coop guide](https://github.com/fbef0102/Game-Private_Plugin/tree/main/Tutorial_%E6%95%99%E5%AD%B8%E5%8D%80/English/Game/L4D2/8%2B_Survivors_In_Coop): community plugin list, updated 2026-07-26
- [L4D2 with 5+ players](https://jackzie.dev/posts/sourcemod/l4d2-and-5players/): independent walkthrough, the source of the 1.12 branch tip
- [Left 4 DHooks Direct](https://forums.alliedmods.net/showthread.php?t=321696): the blocked thread
