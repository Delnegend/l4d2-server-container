# Discord control bot

The container can run a Discord bot that shows the server's state and takes a
few admin commands. It is off until `DISCORD_TOKEN` is set, and only the
Discord users listed in `DISCORD_ALLOWED_USERS` can use it.

There are two ways to reach it, and both can be on at once:

| | In a Discord server | In a DM with the bot |
|---|---|---|
| How it gets there | Invited to the server ("guild install") | Added to the admin's own account ("user install"); no shared server needed |
| Who sees replies | The channel | Only the admin |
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
| `MAPS_MAX_SIZE_MB` | `4096` | Largest file the panel's **Add maps** downloads, and the most a ZIP may unpack to. |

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
| `/restart` | Stops the server cleanly and starts it again, then reports the map once it answers. Refuses while players are connected unless you pass `force:True`. |
| `/maps` | Opens the maps panel (below): browse, add and delete custom maps, and restart the server, all with buttons and a dropdown. |

### The maps panel

`/maps` opens one message, visible only to you, that you navigate by clicking.
Nothing is typed except the link you add.

```text
list --pick a campaign--> details --Delete--> "Yes, delete" / Cancel
  |                          \--Play--> pick a chapter --> server switches
  +-- Switch map --> pick any campaign --> pick a chapter --> (asks first if players are connected) --> server switches
  +-- Add maps  --> a box asks for links --> progress --> back to the list
  +-- Restart server --> (asks first if players are connected) --> back to the list
```

| On screen | Does |
|---|---|
| Dropdown "Pick a campaign" | Opens that campaign: its size and every chapter in play order. |
| **Switch map** | Lists the official campaigns and your installed ones. Pick a campaign, then a chapter, and the running server moves to it (see below). |
| **Play** (on a campaign) | The same, starting from this campaign's chapters. |
| **Previous / Next** | Page through the campaigns. Only shown when there is more than one page. |
| **Add maps** | Opens a box: paste Steam Workshop links or IDs (items or collections) or direct links to a `.vpk` / `.zip`, **one per line**. Progress shows in the panel. |
| **Refresh** | Rescans the folder, for files you copied in by hand. |
| **Restart server** | Stops and starts the server. If players are connected it asks first and says how many. Turns blue after you change maps, as a reminder. |
| **Delete** (on a campaign) | Asks "Yes, delete" or "Cancel", saying how many files go. Deleting removes every file of a multi-part campaign. |
| **Back** / **Cancel** | Return to the previous screen. |

**Only readable names are shown.** Campaigns and chapters appear by their
display names, like "Dead Center" and "1: Hotel". File names, Workshop IDs and
the internal map names (`c1m1_hotel`) are not shown anywhere in the panel, in
`/status`, or in the bot's status line.

**Where the names come from.**

| Maps | Names |
|---|---|
| Dead Center, Dark Carnival, Swamp Fever, Hard Rain, The Parish | The game's own English text. |
| The Passing, The Sacrifice, No Mercy, Crash Course, Death Toll, Dead Air, Blood Harvest, Cold Stream | The game install has no text for these, so the campaign titles come from a built-in table and each chapter is the internal name tidied up (`c8m4_interior` becomes "4: Interior"). Some read a little run together, like "Alpinecreek". |
| Installed maps | The display names in their own campaign file, or "Chapter 1", "Chapter 2" and so on when they have none. |
| Anything else | A map the panel has never heard of is shown by its internal name, since that is all there is. |

**How switching works.** The program sends the server `changelevel` through its
remote console (RCON), using the `RCON_PASSWORD` the server was started with,
then waits up to 45 seconds for the server to report the new map. Players in
the middle of a round are moved to it, so if anyone is connected the panel asks
first and says how many.

- A map you **added after the server started** cannot be loaded until the
  server restarts (the game only reads its addons at startup). The panel says
  so and disables **Play** for it; press **Restart server** first.
- If the server cannot find the map, or does not move in time, the panel says
  so and nothing else changes.
- Switching only works while the server is running, not while it is starting,
  restarting or installing.

Changes to maps take effect when the server restarts, so after adding or
deleting, press **Restart server** (or run `/restart`).

Only the person who ran `/maps` can use that panel. It closes after 5 minutes
without a click (or 14 minutes in total, since Discord stops allowing edits
after 15) and leaves a read-only snapshot with the buttons removed. Run `/maps`
again for a fresh one. Two panels can be open at once, but only one download or
delete runs at a time; the other is told to try again.

A double-click is harmless: the second press of a button that has already done
its job is ignored, so **Delete** or **Restart server** cannot run twice. The
buttons on the next screen work normally, as many times as you like. The
**Add maps** box does not freeze the panel; you can dismiss it and keep using
the buttons.

**Adding several at once.** The **Add maps** box takes one link or ID per
line, as many as you like up to 25. Mix them freely:

```text
https://steamcommunity.com/sharedfiles/filedetails/?id=3845250632
3843973219
https://example.org/campaign.zip
```

| Each line can be | Example | Result |
|---|---|---|
| Steam Workshop link or ID | `https://steamcommunity.com/sharedfiles/filedetails/?id=3845250632`, or `3845250632` | Saved as `<id>.vpk`. |
| Workshop collection | its link or ID | Every item in it, following collections inside collections (5 levels deep). |
| Direct link | `https://example.org/campaign.zip` | A `.vpk`, or a `.zip` of VPKs. Kept under its own file name. |

How a batch runs:

- All the Workshop lines are looked up together as one batch, so an item that
  appears twice, or that several campaigns require, is downloaded once. Then
  each direct link is downloaded in turn. Progress shows in the panel, with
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

A Workshop item that is already installed with the same size is left alone, a
different size is replaced (an update), and items Steam has removed or that
have no download link are reported as skipped while the rest still install.

**Blocked networks.** Every Steam request is tried directly first. If that
fails, it is retried through a built-in copy of
[dpi-proxy](https://github.com/Delnegend/dpi-proxy), which gets past ISPs that
block Steam by inspecting traffic. Nothing to configure. When it kicks in,
the log shows `INFO l4d2d::fetch: Direct request failed (...); retrying
through dpi-proxy.` For a short time while a map download runs, it listens on
127.0.0.1 only.

Other notes:

- A direct link has to serve the file itself. Pages with a "click to download"
  button (most file hosts) return HTML, which is rejected with a message
  saying so.
- A direct link whose file name is already installed is refused (that line is
  reported as skipped); delete the old one first.
- Only regular `.vpk` files directly in `addons/` count as custom maps. The
  image's mod files are symlinks and never show up or get deleted.
- Workshop titles in the panel come from Steam for files named after a
  Workshop ID, fetched once per panel. If Steam does not answer within 10
  seconds, the list shows without them.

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
