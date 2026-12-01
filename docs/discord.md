# Discord control bot

The container can run a Discord bot that shows the server's state and takes a
few admin commands. It is off until `DISCORD_TOKEN` is set, and only the
Discord users listed in `DISCORD_ALLOWED_USERS` can use it.

There are two ways to reach it, and both can be on at once:

| | In a Discord server | In a DM with the bot |
|---|---|---|
| How it gets there | Invited to the server ("guild install") | Added to the admin's own account ("user install"); no shared server needed |
| Who sees replies | Only the admin (every reply is private) | Only the admin |
| Bot's status line (map, players) | Visible in the member list | Not visible (see [Where you can see it](#where-you-can-see-it)); use `/status` |

## Setup

1. Create an application at <https://discord.com/developers/applications>,
   open **Bot**, and copy the token. No privileged intents are needed; see
   [Developer Portal settings](#developer-portal-settings) for the rest of
   that page.
2. Pick how admins reach it (either or both):
   - **In a server:** **OAuth2 > URL Generator**, scopes `bot` and
     `applications.commands`, no extra permissions. Open the generated URL
     and pick your Discord server.
   - **In DMs, without a server:** **Installation**, tick **User Install**
     under Installation Contexts, set the install link to **Discord Provided
     Link**, and give User Install the scope `applications.commands`. Each
     admin opens that install link and adds the app to their account, then
     runs the commands in their DM with the bot.
3. Get the user IDs of the people allowed to use it: Discord **Settings >
   Advanced > Developer Mode** on, then right-click a user > **Copy User ID**.
   Right-click your server's icon > **Copy Server ID** gives the guild ID
   (only needed for the server route).
4. Put them in `.env` and recreate the container:

   ```bash
   DISCORD_TOKEN=MTE...your-token
   DISCORD_ALLOWED_USERS=123456789012345678,234567890123456789
   DISCORD_GUILD_ID=345678901234567890
   ```

   ```bash
   podman compose up -d
   podman compose logs l4d2 | grep 'l4d2d::bot'
   ```

   Normal: `INFO l4d2d::bot: Logged in as <bot name>; commands available in server <id>, and in DMs with the bot.`

| Variable | Default | Does |
|---|---|---|
| `DISCORD_TOKEN` | empty | Bot token. Empty turns the bot off; the game server runs either way. |
| `DISCORD_ALLOWED_USERS` | empty | Comma-separated user IDs allowed to run commands. Empty means nobody (fails closed). |
| `DISCORD_GUILD_ID` | empty | Give this one server its own copy of the commands, which appears immediately. Empty: the commands work in every server the bot is in, which can take a while to show up after a change. DMs work either way. |
| `MAPS_MAX_TOTAL_MB` | `10240` | The most all custom maps together may take up in `addons/`. There is no limit per map. |

## Developer Portal settings

On your application's **Bot** page. A new application's defaults already work;
the only choice is **Public Bot**.

| Setting | Set it to | Why |
|---|---|---|
| Presence Intent | Off | Only needed to *receive* other people's online status. The bot sets its own status line without it. |
| Server Members Intent | Off | The bot never reads member lists. Discord sends the ID of whoever runs a command, which is all the allowed-users check needs. |
| Message Content Intent | Off | Everything is a slash command, button or dropdown, not a chat message. |
| Requires OAuth2 Code Grant | Off | On makes the plain invite link stop working. |
| Bot Permissions (the checkbox grid) | All unticked | The grid only builds an invite link. Replies to slash commands need no channel permissions. |
| Public Bot | Off if you are the only admin, otherwise On | See below. |

**Public Bot.** Discord documents it as: when off, only the app owner can add
the app to servers. When on, anyone with the invite link can add your bot to
their own server. They still cannot control anything, because commands only
work for the IDs in `DISCORD_ALLOWED_USERS`, but the bot would sit in servers
that are not yours and log a refusal for every command they try. If you are the
only admin, turn it off.

Discord does not document whether turning it off also stops *other* admins from
adding the app to their own account (the DM route). If an admin cannot, turn
Public Bot back on: the allowed-users list still protects the commands.

## Commands

Anyone not on the list gets a private "not allowed" reply, and the refusal is
logged with their name and ID.

| Command | Does |
|---|---|
| `/status` | State, mode, uptime, map, player count and the list of connected players (name, score, time on server). |
| `/restart` | Stops the server cleanly and starts it again, then reports the map once it answers. Refuses while players are connected, or when the player count is unknown (the server is running but not answering queries), unless you pass `force:True`. A second restart asked for while one is under way is refused ("A restart is already in progress."). |
| `/download-map` | Opens a form: paste Steam Workshop links or direct links, one per line. Installs them, then restarts the server if nobody is playing. |
| `/change-map` | Switches the running server to another campaign or chapter: pick from the official campaigns and your installed ones. |
| `/delete-map` | Deletes an installed custom campaign after you confirm. |

**Every reply is private.** `/status` and `/restart` answer so that only you
can see the reply, even in a server channel, because they show the server's
name, the map and the players' names. `/change-map`, `/delete-map` and `/download-map`
are private too.

`/change-map` and `/delete-map` answer with one private message that you click
through. Both list campaigns **25 a page**, the most a
Discord dropdown holds, with **Previous** and **Next** buttons whenever there is
more than one page. `/download-map` opens a form.

Only the person who ran a command can use its message. It closes after 5 minutes
without a click (or 14 minutes in total, since Discord stops allowing edits
after 15) and leaves a read-only snapshot with the buttons removed; run the
command again for a fresh one. A double-click is harmless: the second press of a
button that already did its job is ignored, so **Switch anyway** or **Yes,
delete** cannot run twice. Only one download or delete runs at a time; the
other is told to try again.

**Only readable names are shown.** Campaigns and chapters appear by their
display names, like "Dead Center" and "1: Hotel". File names, Workshop IDs and
the internal map names (`c1m1_hotel`) are not shown by these commands, by
`/status`, or in the bot's status line.

**Where the names come from.**

| Maps | Names |
|---|---|
| Dead Center, Dark Carnival, Swamp Fever, Hard Rain, The Parish | The game's own English text. |
| The Passing, The Sacrifice, No Mercy, Crash Course, Death Toll, Dead Air, Blood Harvest, Cold Stream | The game install has no text for these, so the campaign titles come from a built-in table and each chapter is the internal name tidied up (`c8m4_interior` becomes "4: Interior"). Some read a little run together, like "Alpinecreek". |
| Installed maps | The display names in their own campaign file, or "Chapter 1", "Chapter 2" and so on when they have none. |
| Anything else | A map the bot has never heard of is shown by its internal name, since that is all there is. |

### `/download-map`

Opens a form with one box. Paste one link or ID per line, up to 25, and mix them
freely:

```text
https://steamcommunity.com/sharedfiles/filedetails/?id=3845250632
3843973219
https://example.org/campaign.zip
```

| Each line can be | Example | Result |
|---|---|---|
| Steam Workshop link or ID | `https://steamcommunity.com/sharedfiles/filedetails/?id=3845250632`, or `3845250632` | Saved as `<id>.vpk`. |
| Workshop collection | its link or ID | Every item in it, following collections inside collections (5 levels deep). |
| Direct link | `https://example.org/campaign.zip` | A `.vpk`, or a `.zip` of VPKs. Kept under its own file name (see below). |

How a batch runs:

- All the Workshop lines are looked up together as one batch, so an item that
  appears twice, or that several campaigns require, is downloaded once. Then
  each direct link is downloaded in turn. Progress shows in the message, with
  `(2/3)` style counters.
- One bad line never stops the rest. Anything that is not a Workshop link or
  ID, or a link starting with `http://` or `https://`, is reported as
  skipped with the line it came from.
- The result starts with a count (for example "2 installed, 1 skipped"),
  followed by one line per map.
- Blank lines and repeats are ignored. Lines past the 25th are skipped.
- To install a file from your computer, put it online (or on a share you
  control) and add its link. Uploading a file to Discord is not supported.

For Workshop items it also installs:

- each item's **Required items** (the panel on its Workshop page), and
- for Workshop items titled like "Part 2/3", the other parts linked from the description.

A Workshop item that is already installed with the same size is left alone
(when Steam says when the item last changed, the file must also have been
saved after that, otherwise it is downloaded again), a different size is
replaced (an update), and items Steam has removed or that have no download link
are reported as skipped while the rest still install.

**Limits on one run.** So a huge collection cannot fill the disk or tie the bot
up, one `/download-map` run installs at most **50 Workshop items**. Anything past
that (including required items and parts found along the way) is reported as
skipped with the reason "too many items in one run". A collection that lists
more than 500 items is refused. Run `/download-map` again with the skipped ones
to continue.

**Room for maps.** All custom maps together may take up at most
`MAPS_MAX_TOTAL_MB` (10 GB by default); there is no limit per map. Before each
download the bot works out what is left. A Workshop item or file that would not
fit is skipped with a message that says how much is left, a ZIP that unpacks to
more than what is left is refused, and with no room at all it says the folder is
full. An item that replaces its own older copy gets that copy's size back. Every
`/download-map` answer ends with "Maps folder: X of Y used". Delete maps with
`/delete-map` to make room.

**Downloads that stall.** A download that is too slow is stopped with "the
download is too slow": after the first 30 seconds it must average at least
32 KiB/s, and a whole download may never take longer than the larger of 10
minutes and the room left at 64 KiB/s, but never more than an hour. This keeps one stuck server from
blocking every other `/download-map` and `/delete-map`. A Workshop file whose size
does not match what Steam announced is rejected as incomplete.

A ZIP with several VPKs installs all of them or none: if one is not a valid
VPK, nothing from that ZIP is kept.

**The server restarts by itself.** The game only reads its addons at startup, so
new maps need a restart. `/download-map` does it for you as soon as something new is
installed (the command's description and the hint inside the form say so). It
does not restart when:

- nothing new was installed (every line was skipped or already up to date),
- **players are connected**, because a restart disconnects them: the message
  says how many and leaves it to you (run `/restart` when they are done),
- **the player count is unknown** (the server is running but not answering
  queries), because someone may be connected: same message, and
- another restart is **already in progress**, and
- the server is busy (installing, restarting or shutting down).

**Blocked networks.** Every Steam request is tried directly first. If that
fails, it is retried through a built-in copy of
[dpi-proxy](https://github.com/Delnegend/dpi-proxy), which gets past ISPs that
block Steam by inspecting traffic. Nothing to configure. A plain "not found"
(HTTP 404 or 410) answer is final and is not retried, and neither is a file
that is too large or too slow. When it kicks in,
the log shows `INFO l4d2d::fetch: Direct request failed (...); retrying
through dpi-proxy.` For a short time while a map download runs, it listens on
127.0.0.1 only.

Other notes:

- A direct link has to serve the file itself. Pages with a "click to download"
  button (most file hosts) return HTML, which is rejected with a message
  saying so.
- File names keep only English letters, digits, `.`, `-` and `_`. When other
  characters had to be replaced (for example Chinese), `_` and 8 letters and
  digits derived from the original name are added before `.vpk`, so two
  different names never end up as the same file.
- A direct link whose file name is already installed is refused (that line is
  reported as skipped); delete the old one first with `/delete-map`.
- Only regular `.vpk` files directly in `addons/` count as custom maps. The
  image's mod files are symlinks and never show up or get deleted.
- Workshop titles come from Steam for files named after a Workshop ID, and are
  remembered while the bot runs. If Steam does not answer within 10 seconds, the
  lists show without them and ask again the next time. A numbered file whose
  title is still unknown is listed as "Workshop map" (each one on its own).

### `/change-map`

Pick a campaign (the official ones and yours, 25 a page), then a chapter from a
dropdown numbered in play order. The running server moves to it.

**How switching works.** The program sends the server `changelevel` through its
remote console (RCON), using the `RCON_PASSWORD` the server was started with,
then waits up to 45 seconds for the server to report the new map. Players in
the middle of a round are moved to it, so if anyone is connected you are asked
first and told how many (or that the count is unknown, when the server is not
answering queries).

- A map you **added after the server started** cannot be loaded until the
  server restarts (the game only reads its addons at startup). It is marked
  "Restart needed", and its chapters cannot be picked until you run `/restart`.
  (`/download-map` restarts for you unless players were connected.)
- If the server cannot find the map, or does not move in time, you are told and
  nothing else changes.
- Switching only works while the server is running, not while it is starting,
  restarting or installing.

### `/delete-map`

Pick one of your installed campaigns (25 a page), then confirm. The confirmation
says how many files will go and their total size, and deleting removes every
file of a multi-part campaign. The running server keeps the map loaded until it
restarts, so run `/restart` afterwards to unload it. Deleting never restarts the
server by itself.

## Presence

The bot's status line mirrors the server, refreshed every 15 seconds:

| Bot shows | Meaning |
|---|---|
| Online, `Dark Carnival - 1: Highway \| 3/8 players` | Running and answering queries. |
| Idle, `Starting up` / `Restarting` | The engine is booting. Normal for 10 to 60 seconds. |
| Idle, `Up, but not answering queries` | The process runs but answers no A2S query. See [troubleshooting.md](troubleshooting.md). |
| Do not disturb, `Installing: part 2/5, 40%` | First start or update, downloading the server files. |
| Do not disturb, `Crashed, restarting` | The engine exited on its own; it is started again after 10s. After 5 crashes in 10 minutes the container exits. |

### Where you can see it

The status shows in a **server's member list**, so the bot has to be a member
of a server (the "In a server" install above). If you only added it to your own
account, its profile shows a grey dot, "No Mutual Servers" and no status, even
though the bot is online and answering commands: Discord has no server to show
the status in. In that case use `/status`, which shows the same information on
demand.

To see it, add the bot to any server you can look at, for example a private
one only you are in. Use the invite from step 2 of Setup (scopes `bot` and
`applications.commands`, no permissions needed). It then appears under the
member list with a green dot and the status line beneath its name.

Discord limits what a bot can put in its status. A bot can only set an online
state (online, idle or do not disturb) and one line of text. The richer
"Rich Presence" you see on games (a picture, a timer, a party size, buttons)
is not available to bots, so the map and player count go in that one line.

To check the bot is sending its status, set `RUST_LOG=l4d2d=debug` and look for
`Setting the bot's status to ...` lines in the log.

## If something is off

- **No `l4d2d::bot` line in the log:** `DISCORD_TOKEN` is not reaching the
  container. Check `.env` and recreate it.
- **`ERROR l4d2d::bot: The bot stopped: ...`:** usually a wrong or reset token. The lines just above it (from `serenity::gateway`) say what Discord answered.
  The game server keeps running; fix the token and recreate the container.
- **Commands do not appear:** without `DISCORD_GUILD_ID` they can take a while.
  Set it to register them in your server instantly.
- **No commands in the bot's DM:** the admin has not added the app to their
  account (setup step 2, DM route), or **User Install** is not ticked in the
  developer portal. Restarting Discord refreshes the command list.
- **Every command shows twice in one server:** that server got its own copy
  while `DISCORD_GUILD_ID` was set, and the variable was later removed. Set
  it back, or remove and re-invite the bot to clear the old copy.
- **"You are not allowed":** the user's ID is not in
  `DISCORD_ALLOWED_USERS`. The log line shows the ID that tried.
