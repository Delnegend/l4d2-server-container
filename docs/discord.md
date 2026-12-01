# Discord control bot

The container can run a Discord bot that shows the server's state and takes a
few admin commands. It is off until `DISCORD_TOKEN` is set, and only the
Discord users listed in `DISCORD_ALLOWED_USERS` can use it.

There are two ways to reach it, and both can be on at once:

| | In a Discord server | In a DM with the bot |
|---|---|---|
| How it gets there | Invited to the server ("guild install") | Added to the admin's own account ("user install"); no shared server needed |
| Who sees replies | The channel | Only the admin |
| Bot's status line (map, players) | Visible in the member list | Not visible; use `/status` |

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
   podman compose logs l4d2 | grep '\[Discord\]'
   ```

   Normal: `Logged in as <bot name>; commands available in server <id>, and in DMs with the bot.`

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
| `/maps` | Opens the maps panel (below): browse, add and delete custom maps, and restart the server, all with buttons and a dropdown. Optionally takes a `file` to install straight away. |

### The maps panel

`/maps` opens one message, visible only to you, that you navigate by clicking.
Nothing is typed except the link you add.

```text
list --pick a campaign--> details --Delete--> "Yes, delete" / Cancel
  |
  +-- Add maps  --> a box asks for a link --> progress --> back to the list
  +-- Restart server --> (asks first if players are connected) --> back to the list
```

| On screen | Does |
|---|---|
| Dropdown "Pick a campaign" | Opens that campaign: its files and sizes, and every chapter in play order with the start map marked. |
| **Previous / Next** | Page through the campaigns, 6 per page. Only shown when there is more than one page. |
| **Add maps** | Opens a box: paste a Steam Workshop link or ID (items or collections) or a direct link to a `.vpk` / `.zip`. Progress shows in the panel. |
| **Refresh** | Rescans the folder, for files you copied in by hand. |
| **Restart server** | Stops and starts the server. If players are connected it asks first and says how many. Turns blue after you change maps, as a reminder. |
| **Delete** (on a campaign) | Asks "Yes, delete" or "Cancel", naming the files. Deleting removes every file of a multi-part campaign. |
| **Back** / **Cancel** | Return to the list. |

Changes to maps take effect when the server restarts, so after adding or
deleting, press **Restart server** (or run `/restart`).

Only the person who ran `/maps` can use that panel. It closes after 5 minutes
without a click (or 14 minutes in total, since Discord stops allowing edits
after 15) and leaves a read-only snapshot with the buttons removed. Run `/maps`
again for a fresh one. Two panels can be open at once, but only one download or
delete runs at a time; the other is told to try again.

The **Add maps** box blocks the panel for up to 3 minutes while it is open,
because Discord shows it in place of the buttons.

To install a file from your computer, attach it to the command instead:
`/maps file:<your.vpk>`. Discord limits upload size, so big campaigns need a
link.

What **Add maps** accepts (and `/maps file:`):

| Input | Example | Result |
|---|---|---|
| Steam Workshop link or ID | `https://steamcommunity.com/sharedfiles/filedetails/?id=3845250632`, or `3845250632` | Saved as `<id>.vpk`. Several IDs in one go work too. |
| Workshop collection | its link or ID | Every item in it, following collections inside collections (5 levels deep). |
| Direct link | `https://example.org/campaign.zip` | A `.vpk`, or a `.zip` of VPKs. Kept under its own file name. |
| Uploaded `file` (`/maps file:`) | a `.vpk` or `.zip` | Same as a direct link. |

For Workshop items it also installs:

- each item's **Required items** (the panel on its Workshop page), and
- for uploads titled like "Part 2/3", the other parts linked from the description.

A Workshop item that is already installed with the same size is left alone, a
different size is replaced (an update), and items Steam has removed or that
have no download link are reported as skipped while the rest still install.

**Blocked networks.** Every Steam request is tried directly first. If that
fails, it is retried through a built-in copy of
[dpi-proxy](https://github.com/Delnegend/dpi-proxy), which gets past ISPs that
block Steam by inspecting traffic. Nothing to configure. When it kicks in,
the log shows `[Fetch] Direct request failed (...); retrying through
dpi-proxy.` For a short time while a map download runs, it listens on
127.0.0.1 only.

Other notes:

- A direct link has to serve the file itself. Pages with a "click to download"
  button (most file hosts) return HTML, which is rejected with a message
  saying so.
- A direct-link or uploaded file whose name is already installed is refused;
  delete it first.
- Only regular `.vpk` files directly in `addons/` count as custom maps. The
  image's mod files are symlinks and never show up or get deleted.
- Workshop titles in the panel come from Steam for files named after a
  Workshop ID, fetched once per panel. If Steam does not answer within 10
  seconds, the list shows without them.

## Presence

The bot's status line mirrors the server, refreshed every 15 seconds:

| Bot shows | Meaning |
|---|---|
| Online, `c2m1_highway \| 3/8 players` | Running and answering queries. |
| Idle, `Starting up` / `Restarting` | The engine is booting. Normal for 10 to 60 seconds. |
| Idle, `Up, but not answering queries` | The process runs but answers no A2S query. See [troubleshooting.md](troubleshooting.md). |
| Do not disturb, `Installing: part 2/5, 40%` | First start or update, downloading the server files. |
| Do not disturb, `Crashed, restarting` | The engine exited on its own; it is started again after 10s. After 5 crashes in 10 minutes the container exits. |

## If something is off

- **No `[Discord]` line in the log:** `DISCORD_TOKEN` is not reaching the
  container. Check `.env` and recreate it.
- **`The bot stopped: ...`:** usually a wrong or reset token. The game server
  keeps running; fix the token and recreate the container.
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
