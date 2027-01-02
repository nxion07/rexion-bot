# REXION Bot

All-in-one Discord bot for the **𝐑𝐄𝐗𝐈𝐎𝐍** server, written in Rust.

One binary, one SQLite database, every feature configured from inside Discord with slash commands. Modules can be enabled or disabled per server with `/config module`, and timed work (tempbans, giveaways, scheduled messages, raid unlocks, backups) is persisted in SQLite so it survives restarts.

## Feature modules

| Module | Commands | Status |
| --- | --- | --- |
| Core | `/config show · module · logs · dm`, `/help`, `/ping` | Available |
| Moderation | `/mod`, `/case` | Available |
| AutoMod & Anti-Spam | `/automod` | Available |
| Custom Messages | `/messages`, `/embed`, `/autoresponse`, `/customcmd`, `/announce` | Available |
| Invite Tracker | `/invites` | Available |
| Welcome & Goodbye | `/welcome`, `/goodbye` | Available |
| Auto Role | `/autorole` | Available |
| Web Dashboard | Embedded at `/` when OAuth2 env vars are set | Optional |
| Temp Voice | `/tempvoice`, `/voice` | Available |
| Music (XION Player) | `/music` | Available |
| Security & Backups | `/security`, `/backup` | Available |
| Giveaways | `/giveaway` | Available |

- `/config show` — current module switches, log channels and DM preference.
- `/config module <module> <enabled>` — turn a module on or off.
- `/config logs <kind> [channel]` — set or clear a log channel (`mod`, `message`, `member`, `join`).
- `/config dm <enabled>` — DM members the reason when moderation is taken against them.
- `/help` — every command with its module status on the current server.
- `/ping` — REST round-trip time and uptime.

## Temp Voice

Join-to-create temporary voice channels with a per-channel owner panel.

- `/tempvoice setup [hub] [category] [name_template] [user_limit]` — configure the hub voice channel (created as **Join to Create** when omitted), the category new channels land in, the naming template (`{user}` becomes the member's display name, default `{user}'s channel`) and the default user limit (`0` means no limit).
- `/tempvoice disable` — clears the configuration and deletes every tracked temporary channel. The hub channel itself is left in place.
- `/tempvoice status` — shows the current setup and how many temporary channels are active.
- `/voice lock` / `unlock` — deny or restore `Connect` for `@everyone`.
- `/voice hide` / `show` — hide the channel from non-members (`View Channel`) or reveal it again.
- `/voice rename <name>` — rename the channel (max 100 characters).
- `/voice limit <0-99>` — set or remove the user limit.
- `/voice delete` — delete the channel immediately.
- `/voice claim` — take ownership of the temporary channel you are connected to after its previous owner left.
- `/voice info` — show the channel's name, lock/hidden state, connected members and limit.

Joining the hub creates a channel owned by that member, moves them into it and posts an owner panel in the channel's text chat. The panel buttons mirror the `/voice` commands (Lock/Unlock, Hide/Reveal, Rename, Set limit, Claim, Delete); Rename and Set limit open modals. Temporary channels are deleted automatically once everyone leaves; the current limit is 50 tracked channels per server.

The bot needs **Manage Channels**, **Manage Roles** and **Move Members** to create and manage temporary channels. Active channels and settings live in SQLite (`tempvoice_settings`, `temp_voice_channels`), so they survive restarts; channels that disappear while the bot is offline are pruned when it reconnects.

## Giveaways

Timed giveaways with an entry button, optional entry requirements, automatic draws and rerolls.

- `/giveaway start <prize> <duration> [channel] [winners] [description] [required_role] [min_account_age_days]` — post a giveaway panel in the chosen channel (defaults to the current channel). Duration accepts `10m`, `2h`, `1d 12h` (10 seconds to 60 days); winners is 1–20 (default 1); the role requirement rejects `@everyone`; the minimum account age is 0–365 days.
- `/giveaway end <id>` — draw winners immediately and announce them. Calling it on an already ended giveaway just re-confirms the stored winners.
- `/giveaway cancel <id>` — cancel an active giveaway, stop its scheduled task and mark the panel cancelled. No winners are drawn.
- `/giveaway reroll <id> [count]` — draw new winners for an ended giveaway from entries that have never won it yet.
- `/giveaway list` — active giveaways with live end timestamps, plus recently finished ones.

Members click **Enter Giveaway** on the panel. Requirements are checked on every click (active state, required role, minimum Discord account age). Duplicate entries are ignored and the confirmation shows the member's entry number. When the scheduled end time arrives the scheduler draws winners, disables the button, edits the panel with the winners and posts an announcement that mentions only the winners. Rerolled winners are tracked in `giveaway_winners` so a member cannot win the same giveaway twice, and the panel embed shows the current winners.

Giveaways, entries and winner history live in SQLite (`giveaways`, `giveaway_entries`, `giveaway_winners`) and the end time is stored as a `giveaway.end` task in `scheduled_tasks`, so active giveaways survive restarts and a failed announcement is retried. Up to 25 active giveaways are allowed per server. The module needs **Manage Server** for commands and **Send Messages** + **Embed Links** in the target channel.

## Invite Tracker

Attributes each new member to the invite whose use count grew, keeps per-inviter totals and announces joins and leaves in a channel.

- `/invites stats [user]` — joins, leaves and current invite count for a member (defaults to you).
- `/invites leaderboard [limit]` — top inviters (1–25, newest tie-break by fewest leaves).
- `/invites recent [count]` — latest attributed joins (1–25).
- `/config logs kind:join channel:#channel` — set the channel that receives invite announcements (also editable from the dashboard). Omit the channel to turn announcements off.
- `INVITE_LOG_CHANNEL_ID=<channel id>` — optional environment fallback used when a guild has no join log channel configured.

Every non-bot join and leave posts one plain line in the invite log channel (per-guild `/config` channel wins, then `INVITE_LOG_CHANNEL_ID`):

- Attributed join: `<@member> has been invited by <@inviter> and has now N invites.` where `N` is the inviter's current total (joins minus leaves).
- Unattributed join: `I can not figure out how <name> joined the server.`
- Attributed leave: `<name> left the server, they were invited by <@inviter>.`
- Unattributed leave: `<name> left the server. I can not figure out how they joined.`

Mentions render but never ping. If no channel is configured or the bot cannot post there, attribution is still stored and the send failure is logged.

The bot needs **Manage Server** to list guild invites, the **Server Members** intent for join/leave events, and **Send Messages** in the invite log channel. Invite snapshots, attributed joins and totals live in SQLite (`invite_snapshots`, `invite_joins`, `invite_stats`). Bots, self-invites and vanity URL joins are not attributed; joins that happen while the bot is offline cannot be attributed, so they are logged as unknown.

## Welcome & Goodbye

Per-server join and leave messages with an optional custom GIF.

- `/welcome config [channel] [message] [gif] [color] [enabled] [remove_gif]` — configure the welcome message. `gif` uploads a custom GIF (real GIF87a/GIF89a file, max 8 MB); `color` accepts `#RRGGBB` or a palette name (`brand`, `green`, `red`, `yellow`, `blue`, `pink`); `remove_gif: true` clears the stored GIF.
- `/welcome preview` — privately render the current welcome message, attachment included, without posting in the server.
- `/goodbye config ...` and `/goodbye preview` — the same options for members who leave.
- Placeholders: `{user}` mentions the member without pinging, `{name}` is the server nickname (falling back to global name then username), `{username}`, `{server}` and `{count}` (current member count).
- Default templates: welcome `Welcome {user} to **{server}**!`, goodbye `**{name}** left the server. Goodbye!`.

GIF bytes live in SQLite (`greeting_settings.gif_data`) and are uploaded as a fresh attachment on every message, so there is no expiring Discord CDN link. Templates are capped at 1,500 characters and the rendered embed description at 4,000. Bots do not trigger welcome or goodbye messages. The module needs **Manage Server** for commands and **Send Messages**, **Embed Links** and **Attach Files** in the greeting channel. Settings live in `greeting_settings`.

## Auto Role

Assigns a role automatically when a human member or a bot joins the server.

- `/autorole config [member_role] [bot_role] [enabled] [clear_member] [clear_bot]` — set the role for new human members and/or new bots, toggle the feature, or clear either role.
- `/autorole status` — show the configured member role, bot role and whether auto roles are on.

Roles are assigned on join: `member_role` for humans and `bot_role` for bots. `@everyone` and integration-managed roles are rejected, and a role must sit strictly below the bot's highest role (the checks run when configuring and again on every join). The bot needs **Manage Roles** and its role must be above each configured auto role; failed assignments are logged and skipped. The module needs **Manage Roles** for commands, and settings live in `autorole_settings`.

## Music (XION Player)

Voice-channel music playback with queues, powered by Songbird and `yt-dlp`, with every reply branded **XION Player · REXION**.

- `/music play <query>` — play a song name, search phrase or YouTube link, or add it to the queue.
- `/music pause` / `/music resume` — pause or resume the current track.
- `/music skip` — skip the current track, ignoring loop mode.
- `/music stop` — stop playback, clear the queue, reset loop mode and leave the voice channel.
- `/music queue` — show what is playing and the next 10 tracks.
- `/music nowplaying` — show the current track, status, loop mode and volume.
- `/music volume <0-200>` — set the playback volume percentage.
- `/music loop <off|track|queue>` — repeat off, repeat the current track, or rotate finished tracks to the back of the queue.
- `/music shuffle` — shuffle the queued tracks.

`/music play` resolves the track before joining voice. The bot joins the invoker's voice channel, and stays in one channel at a time: if it is already playing in another channel, join that channel or run `/music stop`. Playback controls (`pause`, `resume`, `skip`, `stop`, `volume`, `loop`, `shuffle`) require the invoker to be in the bot's voice channel or to hold **Manage Server**. Queue length is capped at 100 tracks; loop modes never requeue a track that errored, and a finished queue disconnects the bot.

The bot needs **Connect** and **Speak** in the target voice channel, plus **View Channel**. Playback requires the `yt-dlp` binary (the `yt-dlp_linux` standalone build on Linux, `yt-dlp.exe` on Windows). Resolution order: `YTDLP_PATH` env var, `data/bin/yt-dlp[.exe]`, `./data/bin/yt-dlp[.exe]`, `yt-dlp[.exe]`, `./yt-dlp[.exe]`, then `PATH`. Use `/config module music false` to disable the module per server.

## Security & Backups

Anti-nuke protection, server-wide lockdown and snapshot backups for roles, channels and overwrites.

### Anti-nuke

- `/security antinuke <enabled>` — turn anti-nuke on or off. Off by default. When enabled, channel deletions, role deletions, bans and kicks are resolved to their executor through the audit log and counted per user in a sliding window.
- `/security limits [window] [channel_delete] [role_delete] [ban] [kick]` — tune the window (10–600 s, default 60) and the per-action thresholds (1–50; defaults: 3 channel deletes, 3 role deletes, 5 bans, 5 kicks).
- `/security whitelist-add <user>`, `/security whitelist-remove <user>`, `/security whitelist-list` — users who should never trigger anti-nuke.
- `/security status` — anti-nuke switch and limits, lockdown state, whitelist size, backup schedule and the latest incidents.

When one user crosses a threshold within the window, the bot removes that user's roles carrying moderation or management permissions (`Administrator`, `Manage Server`, `Manage Roles`, `Manage Channels`, `Kick Members`, `Ban Members`, `Manage Webhooks`, `Manage Threads`, `Manage Expressions`). A role is only removed when it is unmanaged, is not `@everyone`, sits below the bot's highest role, and the executor's highest role sits below the bot's highest role; the server owner, the bot itself and whitelisted users are skipped. The executor then cools down for 120 seconds so one burst produces one incident. Each trigger is stored in `security_incidents` and posted to the configured moderation log channel. Kicks are only counted from the `MemberAction::Kick` audit entry and bans only from `GuildBanAddition`, so a ban is never counted twice. Anti-nuke requires **View Audit Log** and **Manage Roles** for the bot, plus the **Server Members** and **Guild Moderation** gateway intents.

### Lockdown

- `/security lockdown <duration> [reason]` — blocks `@everyone` from sending messages (`Send Messages` and `Send Messages in Threads`) in every text, announcement, voice, stage and forum channel for 1 minute to 24 hours.
- `/security unlock` — restore permissions early; the scheduled task also lifts the lockdown automatically when the duration ends.

Before locking down, the bot stores each channel's existing `@everyone` overwrite state in `security_settings.lockdown_state_json`; unlocking writes that exact state back, including channels that had no `@everyone` overwrite originally. Re-running `/security lockdown` while one is active restores the prior state first and then captures a fresh snapshot. Lockdown needs **Manage Channels**; the start and lift events go to the moderation log channel.

### Backups

- `/backup create [name]` — capture the server's roles (name, colour, hoist, mentionable, permissions, position) and manageable channels (name, kind, category, topic, slow mode, NSFW, bitrate, user limit, position, permission overwrites) into a versioned JSON snapshot. The newest 25 backups per server are kept; older ones are pruned.
- `/backup list` — stored backups with kind, role/channel counts and creation time.
- `/backup restore <id> [dry_run]` — additive restore: roles missing by name are created, channels are matched by lowercased name and kind and updated in place, missing categories are created first and missing channels are created inside their resolved parent, and overwrites are reapplied by role name, `@everyone` or member ID. Threads and non-guild channel types are skipped; overwrites pointing at roles that no longer exist are skipped and counted. With `dry_run: true` nothing is modified and the report shows what would be created or updated. Per-item failures are collected in the report instead of aborting the run. Existing roles and channels are never deleted.
- `/backup delete <id>` — remove a stored backup.
- `/backup schedule <hours>` — capture an automatic backup every 1–168 hours (`0` turns the schedule off). The next run is stored as a `security.backup_auto` task, cancelled pending runs are cleared when the interval changes, and the following run is queued before each capture so one failure never stops the schedule.

Backups and security settings live in SQLite (`server_backups`, `security_settings`, `security_whitelist`, `security_incidents`). Lockdown expiry (`security.lockdown_end`) and automatic backups (`security.backup_auto`) are scheduled tasks, so they survive restarts. The module needs **Manage Server** for commands, **Manage Roles** + **Manage Channels** for restore, and **Manage Channels** for lockdown.

## Building

Requires Rust 1.83 or newer, a C compiler and CMake 3.10+ (the bundled `libopus` used for voice is built through CMake; on Linux install `cmake` and `build-essential` / `musl-tools`). On Windows without Visual Studio Build Tools, the GNU toolchain works with the WinLibs GCC already on PATH:

```sh
rustup toolchain install stable-x86_64-pc-windows-gnu
rustup default stable-x86_64-pc-windows-gnu
```

Common commands:

```sh
cargo check --all-targets
cargo fmt
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo build --release
```

The database schema is embedded in the binary (`sqlx::migrate!` over `migrations/`) and applied automatically at startup; `build.rs` makes Cargo rebuild when migration files change.

## Discord Developer Portal setup

1. Create an application at <https://discord.com/developers/applications> and add a Bot user.
2. Under **Bot → Privileged Gateway Intents**, enable:
   - **Server Members Intent** (`GUILD_MEMBERS`)
   - **Message Content Intent** (`MESSAGE_CONTENT`)
3. Copy the bot token into `.env` as `DISCORD_TOKEN`. Reset the token immediately if it was ever posted in chat or logs.
4. Invite the bot with the permissions below (no Administrator):

```text
https://discord.com/oauth2/authorize?client_id=YOUR_APPLICATION_ID&permissions=1409574628599&integration_type=0&scope=bot+applications.commands
```

Required permissions (bitfield `1409574628599`): View Channels, Send Messages, Send Messages in Threads, Create Public Threads, Embed Links, Attach Files, Read Message History, Add Reactions, Manage Messages, Manage Roles, Manage Channels, Kick Members, Ban Members, Moderate Members (timeout), Manage Server, View Audit Log, Manage Webhooks, Move Members, Create Invites, Use External Emojis, Connect, Speak. Administrator is intentionally not requested.

The bot's role must sit above the roles it moderates for ban/kick/timeout/role actions to work.

## Configuration

Copy `.env.example` to `.env`:

| Variable | Required | Description |
| --- | --- | --- |
| `DISCORD_TOKEN` | yes | Bot token from the Developer Portal. |
| `DATABASE_PATH` | no | SQLite file path, default `data/rexion.db`. Parent directories are created. |
| `DEV_GUILD_ID` | no | Register slash commands instantly in this guild (development). When unset, commands register globally (can take up to ~1 hour). |
| `RUST_LOG` | no | Tracing filter, default `rexion_bot=info,poise=info,serenity=warn`. |
| `DISCORD_CLIENT_ID` | no | Discord application ID for dashboard OAuth2. Must be paired with `DISCORD_CLIENT_SECRET`. |
| `DISCORD_CLIENT_SECRET` | no | Discord OAuth2 client secret. Both credentials unset keeps the dashboard off. |
| `DASHBOARD_BASE_URL` | no | Public dashboard URL without trailing slash, default `http://127.0.0.1:8080`. Used to build the OAuth redirect URI. |
| `DASHBOARD_ADDR` | no | Dashboard bind address, default `127.0.0.1:8080`. Use `0.0.0.0:8080` in Docker or behind a reverse proxy. |
| `YTDLP_PATH` | no | Path or command name for the `yt-dlp` binary used by `/music`. Defaults to `data/bin/yt-dlp`, `./yt-dlp`, then `PATH`. |

Local run:

```sh
cargo run --release
```

## Web dashboard

The bot binary embeds a small single-page dashboard (axum + vanilla HTML/CSS/JS compiled into the executable). The page is served at `/`, its stylesheet at `/app.css` and its script at `/app.js`; all three live under `src/dashboard/static/`. It is disabled by default and starts only when both `DISCORD_CLIENT_ID` and `DISCORD_CLIENT_SECRET` are set; setting just one is a startup configuration error.

### Discord Developer Portal setup

1. Open your application → **OAuth2**.
2. Add a redirect URL: `http://127.0.0.1:8080/auth/callback` for local use, or `https://your-domain.example/auth/callback` in production. It must exactly match `${DASHBOARD_BASE_URL}/auth/callback`.
3. Copy the **Client ID** and **Client Secret** (reset the secret if it was ever exposed) into `.env`:

   ```sh
   DISCORD_CLIENT_ID=123456789012345678
   DISCORD_CLIENT_SECRET=your-client-secret-here
   DASHBOARD_BASE_URL=http://127.0.0.1:8080
   DASHBOARD_ADDR=127.0.0.1:8080
   ```

4. Start the bot and open `DASHBOARD_BASE_URL` in a browser. Click **Sign in with Discord**.

No bot permission bits are needed for the dashboard: it uses the OAuth2 `identify guilds` scopes and reads channels/roles with the bot token from the gateway connection.

### Access rules and security

- Login uses the Discord OAuth2 authorization code flow with a single-use, 10-minute state bound to a browser cookie.
- A user only sees a server when Discord reports them as owner, or holding **Manage Server** (`0x20`) or **Administrator** (`0x8`) there, and the bot is actually in that server.
- Sessions are random 256-bit tokens stored only as SHA-256 hashes in `dashboard_sessions`; the cookie is `HttpOnly`, `SameSite=Lax`, and `Secure` when `DASHBOARD_BASE_URL` starts with `https://`. Sessions last 7 days.
- Every state-changing API call requires the per-session CSRF token (returned by `GET /api/me`, sent as `X-CSRF-Token`).
- Responses send a strict Content-Security-Policy (no inline script), `X-Frame-Options: DENY` and `Cache-Control: no-store` for API/auth routes.

### What the dashboard manages

- **Overview** — module on/off switches, log channels, DM-on-action preference. Shows the server name and icon cached from gateway events.
- **AutoMod** — filter toggles and thresholds, action and timeout length, blocked words/phrases (with whole-word flag), exempt channels and roles, raid protection, lockdown lift, verification panel disable.
- **Messages** — command prefix and feature switches, saved embed messages (name/title/body/color), auto-responses, custom commands, schedule or cancel announcements.
- **Invites** — read-only leaderboard and recent tracked joins.

Channel and role pickers come from Discord's API through the bot; if Discord is unreachable the UI falls back to plain ID fields.

### Docker and reverse proxies

`docker-compose.yml` publishes port `8080`, sets `DASHBOARD_ADDR=0.0.0.0:8080` and keeps `DASHBOARD_BASE_URL` from `.env`. When running behind Caddy, nginx or Cloudflare Tunnel, terminate HTTPS at the proxy, forward to `127.0.0.1:8080`, and set `DASHBOARD_BASE_URL=https://your-domain.example` so cookies get the `Secure` flag.

## Hosting

### Docker Compose (recommended)

```sh
docker compose up -d --build
docker compose logs -f
```

`docker-compose.yml` builds the image, loads `.env`, mounts a named volume `rexion-data` at `/data`, sets `DATABASE_PATH=/data/rexion.db`, and publishes port `8080` for the optional dashboard (with `DASHBOARD_ADDR=0.0.0.0:8080` inside the container). The container restarts unless stopped and runs as a non-root user (uid 10001). Back up the `rexion-data` volume to keep settings, cases, giveaways and scheduled tasks.

Music in Docker also needs `yt-dlp` inside the container: download the Linux standalone build, mount or copy it to `/data/bin/yt-dlp` (the default lookup path) with execute permission, or set `YTDLP_PATH` to its location. The runtime image also needs `ca-certificates` (already installed) and `ffmpeg` for non-Opus streams.

### Oracle Cloud Always Free / any Linux VM

1. Provision an Ubuntu VM (Oracle Always Free ARM or x86 both work; ARM builds the image natively).
2. Install Docker and the compose plugin.
3. Clone the repository, create `.env`, then `docker compose up -d --build`.
4. Alternatively run the release binary under systemd (`/etc/systemd/system/rexion-bot.service`):

```ini
[Unit]
Description=REXION Discord Bot
After=network-online.target

[Service]
WorkingDirectory=/opt/rexion-bot
ExecStart=/opt/rexion-bot/rexion-bot
EnvironmentFile=/opt/rexion-bot/.env
Restart=always
RestartSec=5
User=rexion

[Install]
WantedBy=multi-user.target
```

Put the SQLite file and `.env` in a directory owned by the `rexion` user (`/opt/rexion-bot/data`), then `systemctl daemon-reload && systemctl enable --now rexion-bot`.

### Bot Uptime (Rust Linux container)

Bot Uptime's free Rust runtime runs a compiled Linux x86_64 binary and does not compile Rust on-server.

1. Create a Rust custom bot in the Bot Uptime dashboard.
2. Upload the static Linux binary as `bot` (the file from `cargo build --release --target x86_64-unknown-linux-musl`, or the `dist/bot` artifact produced by the `Build Linux x86_64 binary` GitHub Actions workflow).
3. Put `DISCORD_TOKEN` (and optional dashboard variables) in the container's `.env`.
4. For `/music`, upload the Linux `yt-dlp` standalone build (the `yt-dlp_linux` release asset, renamed to `yt-dlp`) to `/data/bin/yt-dlp` and mark it executable (`chmod +x`), or upload it anywhere and set `YTDLP_PATH` in `.env`. The bot logs the selected path at startup (`music: yt-dlp binary selected`). On the free Bot Uptime Rust runtime, upload `yt-dlp` into a writable directory such as `/data/bin/yt-dlp` or `/home/container/...` and set `YTDLP_PATH` if the image lacks execute permissions on uploads.
5. Start the container. If the platform injects `SERVER_PORT` for web apps, the dashboard binds `0.0.0.0:$SERVER_PORT` automatically when `DASHBOARD_ADDR` is unset.

### Google Cloud / other VPS

The Docker path is the same on any provider: clone, fill `.env`, `docker compose up -d --build`. On a GCE e2-micro VM use the container-optimized or standard Debian image with Docker installed.

## Data and persistence

- SQLite runs in WAL mode with foreign keys on and a 5 s busy timeout.
- `migrations/` is the source of truth for the schema; never edit an applied migration — add a new numbered file.
- The scheduler polls `scheduled_tasks` every 5 seconds, recovers interrupted `running` rows on startup, retries failures with exponential backoff (30 s doubling, capped at 30 min, 5 attempts), and prunes finished rows after 7 days.
- Back up by copying `data/rexion.db` (plus `-wal`/`-shm` while running) or the `rexion-data` volume.
