# Discord control bot

The container can run a Discord bot that shows the server's state and takes a
few admin commands. It is off until `DISCORD_TOKEN` is set, and only the
Discord users listed in `DISCORD_ALLOWED_USERS` can use it. The game server
runs the same either way.

There are two ways to reach the bot, and both can be on at once:

| | In a Discord server | In a DM with the bot |
|---|---|---|
| How it gets there | Invited to the server ("guild install") | Added to the admin's own account ("user install"); no shared server needed |
| Who sees replies | Everyone who can see the channel | Only the admin (it is a private chat) |
| Bot's status line (map, players) | Visible in the member list | Not visible (see [Where you can see it](#where-you-can-see-it)); use `/status` |

## Setup

1. **Create the bot.** At <https://discord.com/developers/applications>, create
   an application, open **Bot**, and copy the token. No privileged intents
   (extra Discord permissions for bots) are needed; see
   [Developer Portal settings](#developer-portal-settings) for the rest of that
   page.
2. **Pick how admins reach it** (either or both):
   - **In a server:** **OAuth2 > URL Generator**, scopes `bot` and
     `applications.commands`, no extra permissions. Open the generated URL and
     pick your Discord server.
   - **In DMs, without a server:** **Installation**, tick **User Install** under
     Installation Contexts, set the install link to **Discord Provided Link**,
     and give User Install the scope `applications.commands`. Each admin opens
     that install link to add the app to their account, then runs the commands
     in their DM with the bot.
3. **Get the IDs.** In Discord, turn on **Settings > Advanced > Developer
   Mode**. Right-click a user > **Copy User ID** for each admin. Right-click your
   server's icon > **Copy Server ID** gives the guild ID (only needed for the
   server route).
4. **Put them in `.env`** and recreate the container:

   ```bash
   DISCORD_TOKEN=MTE...your-token
   DISCORD_ALLOWED_USERS=123456789012345678,234567890123456789
   DISCORD_GUILD_ID=345678901234567890
   ```

   ```bash
   podman compose up -d
   podman compose logs l4d2 | grep 'l4d2d::discord'
   ```

   Normal: `INFO l4d2d::discord: Logged in as <bot name>; commands available in server <id>, and in DMs with the bot.`

### Settings

| Variable | Default | Does |
|---|---|---|
| `DISCORD_TOKEN` | empty | Bot token. Empty turns the bot off. |
| `DISCORD_ALLOWED_USERS` | empty | Comma-separated user IDs allowed to run commands. Empty means nobody (the bot starts, logs a warning, and refuses everyone). |
| `DISCORD_GUILD_ID` | empty | Gives this one server its own copy of the commands, which appears immediately. Empty: the commands work in every server the bot is in, and can take a while to show up after a change. DMs work either way. |
| `MAPS_MAX_TOTAL_MB` | `10240` | The most all custom maps together may take up in `addons/`. There is no limit per map. |

A value in either ID setting that is not a number stops the container at
startup with a configuration error.

## Developer Portal settings

These are on your application's **Bot** page. A new application's defaults
already work; the only real choice is **Public Bot**.

| Setting | Set it to | Why |
|---|---|---|
| Presence Intent | Off | Only needed to *receive* other people's online status. The bot sets its own status line without it. |
| Server Members Intent | Off | The bot never reads member lists. Discord sends the ID of whoever runs a command, which is all the allowed-users check needs. |
| Message Content Intent | Off | Everything is a slash command, button or dropdown, not a chat message. |
| Requires OAuth2 Code Grant | Off | On makes the plain invite link stop working. |
| Bot Permissions (the checkbox grid) | All unticked | The grid only builds an invite link. Replies to slash commands need no channel permissions. |
| Public Bot | Off if you are the only admin, otherwise On | See below. |

**Public Bot.** When off, only the app owner can add the app to servers. When
on, anyone with the invite link can add your bot to their own server. They
still cannot control anything (commands only work for the IDs in
`DISCORD_ALLOWED_USERS`), but the bot would sit in servers that are not yours
and log a refusal for every command they try.

Discord does not document whether turning it off also stops *other* admins from
adding the app to their own account (the DM route). If an admin cannot, turn
Public Bot back on: the allowed-users list still protects the commands.

## Commands

| Command | Does |
|---|---|
| `/status` | Shows state, uptime, mode, map, player count, how much of the maps storage limit (`MAPS_MAX_TOTAL_MB`) is used, the backend version (`l4d2d`) and the game server version, a newer game build that is waiting to install, and the connected players (name, score, time on server). Lists at most 20 players, then "and N more". |
| `/restart` | Stops the server cleanly and starts it again, then reports the map once it answers (waits up to 60 s for the stop and 3 minutes for the restart). It is also how you wake a server that went to sleep. See the rules below. |
| `/mode` | Switches the server between 4 players (the default) and 8 players, and restarts it. 4 players keeps the Steam lobby, so the in-game Invite Friends button works. The choice is remembered. See [`/mode`](#mode). |
| `/download-map` | Opens a form: paste Steam Workshop links or direct links. Installs them, then restarts the server if nobody is playing. See [`/download-map`](#download-map). |
| `/change-map` | Switches the running server to another campaign or chapter. See [`/change-map`](#change-map). |
| `/delete-map` | Deletes an installed custom campaign after you confirm. See [`/delete-map`](#delete-map). |

**`/restart` rules:**

- It refuses while players are connected, or when the player count is unknown
  (the server is running but not answering queries). Pass `force:True` to
  restart anyway.
- A second restart asked for while one is under way is refused ("A restart is
  already in progress.").
- It refuses while the server is installing, restarting or shutting down.
- On a sleeping server (see below) it just starts it, with no player check.

**Rules for every command:**

- Anyone not on the allowed list gets a private "You are not allowed" reply,
  and the refusal is logged with their name and ID.
- Replies are public: everyone who can see the channel sees them, including
  `/status` with the server's name, the map and the players' names. Only the
  "You are not allowed" refusal and error messages stay private. To keep it
  between you and the bot, run the commands in a DM or a private channel.
- `/change-map` and `/delete-map` answer with one message you click through. Everyone
  can see it, but only the person who ran the command can use it. It closes after 5 minutes without a
  click, or 14 minutes in total (Discord stops allowing edits after 15). A
  closed message keeps a read-only snapshot without buttons; run the command
  again for a fresh one.
- Both list campaigns **25 a page** (the most a Discord dropdown holds), with
  **Previous** and **Next** buttons when there is more than one page.
- A double-click is harmless: a second press on a button that already did its
  job is ignored, so **Switch anyway** or **Yes, delete** cannot run twice.
- Only one download or delete runs at a time; the other is told to try again.

### Readable names

Campaigns and chapters appear by display names, like "Dead Center" and "1:
Hotel". File names, Workshop IDs and internal map names (`c1m1_hotel`) are not
shown by these commands, by `/status`, or in the bot's status line.

| Maps | Where the names come from |
|---|---|
| Dead Center, Dark Carnival, Swamp Fever, Hard Rain, The Parish | The game's own English text. |
| The Passing, The Sacrifice, No Mercy, Crash Course, Death Toll, Dead Air, Blood Harvest, Cold Stream, The Last Stand | The game install has no text for these. Campaign titles come from a built-in table; each chapter is the internal name tidied up (`c8m4_interior` becomes "4: Interior"). Some read a little run together, like "Alpinecreek". |
| Installed maps | The display names in their own campaign file, or "Chapter 1", "Chapter 2" and so on when they have none. |
| Anything else | A map the bot has never heard of is shown by its internal name, since that is all there is. |

### `/download-map`

Opens a form with one box. Paste one link or ID per line (up to 25 lines) and
mix them freely:

```text
https://steamcommunity.com/sharedfiles/filedetails/?id=3845250632
3843973219
https://example.org/campaign.zip
```

If you close the form without submitting, nothing happens (it also gives up
after 10 minutes).

#### What each line can be

| Line | Example | Result |
|---|---|---|
| Steam Workshop link or ID | `https://steamcommunity.com/sharedfiles/filedetails/?id=3845250632`, or `3845250632` | Saved as `<id>.vpk`. An ID is 8 to 12 digits. |
| Workshop collection | its link or ID | Every item in it, following collections inside collections (5 levels deep). |
| Direct link | `https://example.org/campaign.zip` | A `.vpk`, or a `.zip` of VPKs, kept under its own file name. |

Not supported: uploading a file to Discord. To install a file from your
computer, put it online (or on a share you control) and paste its link.

For Workshop items it also installs:

- each item's **Required items** (the panel on its Workshop page), and
- for items titled like "Part 2/3", the other parts linked from the
  description.

#### How a run goes

1. All Workshop lines are looked up together as one batch, so an item that
   appears twice, or that several campaigns require, is downloaded once.
2. Each direct link is then downloaded in turn. The message shows progress with
   `(2/3)` style counters.
3. The result lists one line per map. When there is more than one line, it
   starts with a count, for example "2 installed, 1 skipped".
4. If something new was installed, the server restarts (see
   [Automatic restart](#automatic-restart)).

What happens to each line:

| Case | Result |
|---|---|
| Already installed with the same size | Left alone ("already up to date"). When Steam says when the item last changed, the file must also have been saved after that; otherwise it is downloaded again. |
| Installed with a different size | Replaced (an update). |
| Removed by Steam, private, or with no download link | Reported as skipped; the rest still install. |
| Not a Workshop link or ID, and not an `http://` or `https://` link | Skipped, with the line it came from. One bad line never stops the rest. |
| Blank line or repeat | Ignored. |
| Past line 25 | Skipped ("beyond the first 25 lines"). |
| Direct link whose file name is already installed | Skipped; delete the old one first with `/delete-map`. |
| ZIP with several VPKs | All installed or none: if one is not a valid VPK, nothing from that ZIP is kept. |
| Workshop file whose size differs from what Steam announced | Rejected as incomplete. |

#### Limits

| Limit | Value | When it is hit |
|---|---|---|
| Workshop items per run | 50 | The rest (including required items and parts found along the way) are skipped with "too many items in one run". Run `/download-map` again with the skipped ones. |
| Items a collection may hold | 500 | The collection is refused. |
| Total size of all custom maps | `MAPS_MAX_TOTAL_MB` (10 GB by default) | See below. No limit per map. |
| Download speed | 32 KiB/s on average, after the first 30 seconds | Stopped with "the download is too slow". |
| Download time | The larger of 10 minutes and the free room at 64 KiB/s, never more than 1 hour | Stopped with "the download is too slow". |

**Room for maps.** Before each download the bot works out how much room is left.
A Workshop item or file that would not fit is skipped with a message saying how
much is left. A ZIP that unpacks to more than the room left is refused. With no
room at all, it says the folder is full. An item that replaces its own older
copy gets that copy's size back. Each finished run ends with "Maps folder: X of
Y used". Delete maps with `/delete-map` to make room.

The speed and time limits stop one stuck server from blocking every other
`/download-map` and `/delete-map`.

#### Automatic restart

The game only reads its addons at startup, so new maps need a restart.
`/download-map` does it for you as soon as something new is installed. It does
not restart when:

| Situation | What you are told |
|---|---|
| Nothing new was installed (every line skipped or already up to date) | No restart needed. |
| Players are connected (a restart disconnects them) | How many; run `/restart` when they are done. |
| The player count is unknown (the server is running but not answering queries) | Someone may be connected; run `/restart` yourself. |
| Another restart is already in progress | That a restart is under way; run `/restart` if the maps are missing afterwards. |
| The server is installing, restarting or shutting down | That it was not restarted; run `/restart` once it is up. |
| The server is asleep (see below) | That it was not started; the new maps load the next time you run `/restart`. |

#### Blocked networks

Every Steam request the bot makes is tried directly first. If that fails, it is
retried through a built-in copy of
[dpi-proxy](https://github.com/Delnegend/dpi-proxy), which gets past ISPs that
block Steam by inspecting traffic. Nothing to configure.

- The retry is logged as `INFO l4d2d::net::fetch: Direct request failed (...);
  retrying through dpi-proxy.` (for file downloads, "Direct download failed").
- A plain "not found" (HTTP 404 or 410) answer is final and is not retried.
  Neither is a file that is too large or too slow.
- The proxy starts on the first retry, listens on 127.0.0.1 only, and stops when
  the command finishes.

#### File rules

- A direct link has to serve the file itself. Pages with a "click to download"
  button (most file hosts) return HTML, which is rejected with a message
  saying so.
- File names keep only English letters, digits, `.`, `-` and `_`. When other
  characters had to be replaced (for example Chinese), `_` and 8 hex digits
  derived from the original name are added before `.vpk`, so two different names
  never end up as the same file.
- Only regular `.vpk` files directly in `addons/` count as custom maps. The
  image's mod files are symlinks and never show up or get deleted.
- Workshop titles for files named after a Workshop ID come from Steam and are
  remembered while the bot runs. If Steam does not answer within 10 seconds, the
  lists show without them and ask again next time. A numbered file whose title is
  still unknown is listed as "Workshop map" (each one on its own).

### `/mode`

Pick **4 players (Invite Friends works)** or **8 players**. A new server starts at 4 players. The choice is saved
in `.mode` on the data volume, then the server restarts so the mods and
`server.cfg` match it.

| Mode | What changes |
|---|---|
| 4 players (default) | `l4dtoolz` and the survivor plugins are left out, `+maxplayers 4`, and the Steam lobby is kept: players who join through a lobby can use Invite Friends. |
| 8 players | `l4dtoolz` and the survivor plugins load, `sv_maxplayers 8`, and the Steam lobby is dropped, so a co-op campaign is not capped at four. Invite Friends is greyed out. |

- It refuses while players are connected, or when the count is unknown. Pass
  `force:True` to switch anyway.
- It refuses while the server is installing, restarting or shutting down. On a
  sleeping server it wakes it in the new mode.
- Choosing the mode the server is already in changes nothing.
- A second restart or mode change while one is under way is refused.
- `/status` shows the current mode.

### `/change-map`

Pick a campaign (official ones and your installed ones, 25 a page), then a
chapter from a dropdown numbered in play order. The running server moves to it.
A campaign with more than 25 chapters shows only the first 25.

**How the switch works.** The program sends the server `changelevel` through its
remote console (RCON), using a random password it makes up each time it starts.
It then waits up to 45 seconds for the server to report the new map.

**Players.** Players in the middle of a round are moved too, so if anyone is
connected you are asked first and told how many (or that the count is unknown,
when the server is not answering queries).

| Situation | Result |
|---|---|
| Map added after the server started | Marked "Restart needed"; its chapters cannot be picked until you run `/restart`. (`/download-map` restarts for you unless players were connected.) |
| Server cannot find the map, or does not move within 45 seconds | You are told, and nothing else changes. |
| Server is starting, restarting or installing | "Can't switch right now"; switching only works while it is running. |
| Server is asleep | It is woken first (the message says so, and it waits until the server answers), then the map is switched. |

### `/delete-map`

Pick one of your installed campaigns (25 a page), then confirm. The
confirmation says how many files will go and their total size; a multi-part
campaign loses every file.

The running server keeps the map loaded until it restarts, so run `/restart`
afterwards to unload it. Deleting never restarts the server by itself.

## Presence

The bot's status line mirrors the server. Map and player count are polled every
15 seconds.

| Bot shows | Meaning |
|---|---|
| Online, `Dark Carnival - 1: Highway \| 3/8 players` | Running and answering queries. |
| Idle, `Starting up` / `Restarting` | The engine is booting. Normal until the server answers queries. |
| Idle, `Up, but not answering queries` | The process runs but answers no A2S query (the server-browser query). See [troubleshooting.md](troubleshooting.md). |
| Do not disturb, `Installing: part 2/5, 40%` | First start or update, downloading the server files. |
| Do not disturb, `Crashed, restarting` | The engine exited on its own; it is started again after 10 seconds. After 5 crashes in 10 minutes the container exits. |
| Do not disturb, `Shutting down` | The container is stopping. |
| Idle, `Sleeping, no players. /restart wakes it` | See below. |

### Sleeping when empty

With `IDLE_STOP_MINUTES` (30 by default), the game server is stopped after that
many minutes with nobody on it. The container and the bot keep running, `/status`
says `Sleeping (no players)`, and the status line says to use `/restart`.

- **Anyone on `DISCORD_ALLOWED_USERS` can wake it**, with `/restart` or by using
  `/change-map`. A stopped server is not in the server browser or the Steam group
  list, and people outside that list cannot start it. If they usually join without
  you, put them on the list or set `IDLE_STOP_MINUTES=0`.
- **It never sleeps while the player count is unknown** (the server not answering
  queries), and any player resets the countdown.
- **Installing maps does not wake it.** `/download-map` tells you the maps load
  the next time you run `/restart`.
- Without a bot and at least one allowed user, nothing could wake the server, so
  it never sleeps.

### Where you can see it

The status shows in a **server's member list**, so the bot has to be a member of
a server (the "In a server" install in Setup). If you only added it to your own
account, its profile shows a grey dot, "No Mutual Servers" and no status, even
though the bot is online and answering commands. In that case use `/status`,
which shows the same information on demand.

To see the status, add the bot to any server you can look at, for example a
private one only you are in. Use the invite from Setup step 2 (scopes `bot` and
`applications.commands`, no permissions). The bot then appears in the member list
with a green dot and the status line beneath its name.

Discord limits what a bot can show: an online state (online, idle or do not
disturb) and one line of text. "Rich Presence" (picture, timer, party size,
buttons) is not available to bots, so the map and player count share the one line.

To check the bot is sending its status, set `RUST_LOG=l4d2d=debug` and look for
`Setting the bot's status to ...` lines in the log.

## If something is off

| What you see | Cause | Fix |
|---|---|---|
| No `l4d2d::discord` line in the log (or "DISCORD_TOKEN is not set; the bot is off.") | `DISCORD_TOKEN` is not reaching the container. | Check `.env` and recreate the container. |
| `ERROR l4d2d::discord: The bot stopped: ...` | Usually a wrong or reset token. The lines just above it (from `serenity::gateway`) say what Discord answered. | Fix the token and recreate the container. The game server keeps running meanwhile. |
| Commands do not appear | Without `DISCORD_GUILD_ID` they can take a while. | Set it to register them in your server instantly. |
| No commands in the bot's DM | The admin has not added the app to their account (Setup step 2, DM route), or **User Install** is not ticked in the developer portal. | Fix that; restarting Discord refreshes the command list. |
| Every command shows twice in one server | That server got its own copy while `DISCORD_GUILD_ID` was set, and the variable was later removed. | Set it back, or remove and re-invite the bot to clear the old copy. |
| Commands work in DMs but not in another server the bot is in | `DISCORD_GUILD_ID` is set, so only that server gets the commands. | Leave it empty to have the commands in every server. |
| "You are not allowed to control this server." | The user's ID is not in `DISCORD_ALLOWED_USERS`. | Add it. The log line shows the ID that tried. |
