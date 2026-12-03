# Configuration

Two files, both TOML. Every key has the default shown, except the two marked
required. An unknown key
is an error: the reader logs it and refuses to start, so a misspelled key is never
silently ignored.

## Agent: `<profile>/nanoprobe/agent.toml`

Read once, when the agent starts in a DCS process. A change needs a DCS restart. The
sidecar cannot change this file. It may ask for other sampling targets with `RATES`.

```toml
[transport]
map_path = ""          # the mapped file; empty means the default below
port = 47310           # loopback TCP port of the handshake
out_ring_kib = 4096    # outbound ring, a power of two from 256 to 65536
in_ring_kib = 1024     # inbound ring, a power of two from 256 to 65536
event_queue_kib = 1024 # the agent's queue for events and logs
control_queue = 1024   # the agent's queue for control records, in records

[budget]
overhead_share = 0.003 # agent overhead as a share of real time
commanded_ms = 2.0     # commanded work per frame, milliseconds

[sampling]
position_s = 1.0       # target period of each tier, seconds
vitals_s = 5.0
warehouse_s = 60.0
enumeration_s = 60.0

[lua]
raw = false            # allow extensions, EVAL and emit
```

| Key | Rule |
|---|---|
| `map_path` | A path as DCS opens it. Default: `nanoprobe-<port>.map` in the folder `GetTempPathW` returns. Under Wine, set it to a path on a memory-backed volume the sidecar also mounts, such as `Z:\dev\shm\nanoprobe.map`. On Windows, when the sidecar runs as another account than DCS, set it to a path both accounts can open, such as `<profile>\nanoprobe\nanoprobe.map`: the default temp folder is per user (LIVE, docs/results/2026-11-12-s7-agent-in-the-game.md). A file in `<profile>/nanoprobe/` goes with the folder on undeploy. |
| `port` | The agent listens on `127.0.0.1` only, so the sidecar runs in the same network namespace as DCS. A sidecar container that joins the game container's network is restarted whenever the game container is (spec/transport.md). |
| `overhead_share`, `commanded_ms` | The two budget settings. The slice of a frame is `overhead_share` times the running average frame interval, and never more than 250 µs, which is fixed. `overhead_share` is above 0 and at most 1; `commanded_ms` is above 0 and at most 1,000. The agent's fixed work on every frame and the cross-state call set a floor under `overhead_share`: below it nothing is left for sampling and the mean exceeds the share. The floor is about (`F` + `x`) × frames per second / 10⁶, with `F` the fixed work and `x` the cross-state call of spec/sampling.md, "Slice": about 0.0028 at 113 frames a second with `F` about 3 µs and `x` 22–24 µs (PRIOR, S10, docs/results/2026-11-13-s10-sampling.md). S11 measures both. The agent logs `fixed work reached the overhead allowance` at `warn` in any 10 s window with a frame whose fixed work reached the allowance. |
| `[sampling]` | Defaults for the tiers. The sidecar may ask for other targets with `RATES` (spec/commands.md); the budget still holds. `vitals_s` is the period of the rows a `SUBSCRIBE` names; any other row's life is read every 12 × `vitals_s` (spec/sampling.md, "Tiers"). |
| `raw` | Off by default. Only this file turns it on. |

### Token

`<profile>/nanoprobe/token` holds 64 lower-case hex digits and nothing else; a reader
accepts one line ending after them. The
installer creates it from 32 random bytes, readable only by the account DCS runs as and
the sidecar's. The agent reads it at start. The sidecar presents it in the handshake
(spec/transport.md). It never leaves the server, and no log or bundle holds it.

### Kill switch

`<profile>/nanoprobe/disable` (spec/install.md). When it appears the agent sets the
lifecycle state to `DISABLED` within 2 s of the first frame after it, and does no more
work until DCS restarts. No frame runs during a mission load (spec/install.md, "Kill
switch").

## Sidecar: `sidecar.toml`

The sidecar takes the file's path as an argument. It reads the file at start.

```toml
[agent]
map_path = ""               # the mapped file as the sidecar opens it; required
handshake = "127.0.0.1:47310"
token_path = ""             # the token file as the sidecar opens it; required
poll_ms = 2                 # how often the sidecar reads the file, 1 to 5
command_queue = 4096        # accepted; no effect

[api]
listen = "127.0.0.1:47311"  # gRPC listener
tokens_path = ""            # tokens and roles; required for a listener that is not loopback
tls_cert = ""               # with tls_key, serve TLS
tls_key = ""
lease_ttl_s = 30            # a controller lease not renewed for this long is free
stream_buffer = 1024        # messages a stream may fall behind before it is ended
result_wait_s = 10          # how long an effect or a query call waits for its result

[store]
dir = "campaigns"           # one folder per campaign and the server store (spec/persistence.md)
enabled = true              # false: the author stores state through capture and restore
checkpoint_s = 5            # positions and life
backup_interval_h = 24      # consistent copies of the active store
backup_keep = 7
event_retention_days = 90   # event history; 0 is no time limit
journal_retention_days = 30 # the store's journal; 0 is no time limit
journal_max_mb = 1024       # the journal's size limit, per campaign; 0 is no limit
events_max_mb = 1024        # the event history's size limit, per campaign; 0 is no limit
server_log_days = 30        # events recorded while no campaign is active
idempotency_keep_h = 24     # how long an idempotency key is remembered
world_changes_keep = 100000 # changes kept for a watch to resume from
removed_keep_h = 1          # a removed entity's rows, before the purge may take them
dead_keep_h = 24            # a dead group, before it expires; 0 never

[health]
heartbeat_stale_s = 10      # no heartbeat for this long outside a load: hung or gone once a connect to the handshake port answers (spec/errors.md, "Health")
loading_limit_s = 900       # no heartbeat for this long while loading: hung
handshake_timeout_s = 15    # how long one handshake attempt waits, counting only time in which the agent runs frames; after a DCS restart, how long before the sidecar exits

[world]
position_period_min_s = 0.1 # the cap: the shortest position period a subscription gets
materialize_per_frame = 1   # spawns unanswered at a time outside the restore burst: at most this many reach DCS in a frame
on_lost = "report"          # report, respawn or dead: the default policy for a lost group
destroy_retries = 3         # refused or unknown destroys of one entity before the sidecar stops

[log]
dir = "logs"                # accepted; no effect
level = "info"              # accepted; no effect

[missions]
dir = ""                    # the mission folder as the sidecar opens it: the operators' .miz files, and .nanoprobe/
dcs_dir = ""                # the same folder as DCS opens it
template_dirs = []          # folders a call may name a group template, static template, payload preset, image or sound file in, as the sidecar opens them
```

| Key | Rule |
|---|---|
| `[agent] map_path`, `token_path` | Paths on the sidecar's side. Under Wine with a native sidecar they are Linux paths to the same files the agent names with Windows paths. |
| `[agent] command_queue`, `[log] dir`, `[log] level` | Accepted, so a file that sets them still starts, and have no effect. The sidecar writes its log to standard output and standard error. |
| `[api] listen` | Loopback by default. A listener on any other address refuses to start without `tokens_path`. |
| `tokens_path` | A TOML file of tokens, each with a role: `observer`, `controller` or `admin` (spec/errors.md, "Roles"). Kept outside any repository. Its layout is under "Tokens file". |
| `[store] enabled` | With `false` the stores are in memory and last as long as the sidecar process (spec/world.md). The purge, the expiry, the journal's and the event history's limits and `server_log_days` apply in memory too. |
| `removed_keep_h`, `dead_keep_h` | Whole hours. The purge of removed entities and the expiry of dead groups (spec/world.md, "Removal" and "Expiry"). `removed_keep_h = 0` purges as soon as DCS holds nothing of the entity. |
| `journal_retention_days`, `event_retention_days` | Whole days (spec/persistence.md, "Journal retention" and "Event history"). Each backup holds the whole journal; at a high command rate 30 days of journal are gigabytes across `backup_keep` backups, so a lower retention or fewer backups bound the disk further. To keep a whole history, set both its days key and its `_max_mb` key to 0. |
| `journal_max_mb` | Whole megabytes of 1,048,576 bytes; 0 is no limit. The most the journal's rows hold, per campaign, counted as the bytes of the rows' bodies. The file takes more than that (row headers and pages), and the journal shares `store.sqlite` with the world. Each backup holds its own copy of the journal, so the backups take up to `backup_keep` times the limit. With the time limit, either one deletes (spec/persistence.md, "Journal retention"). |
| `events_max_mb` | Whole megabytes of 1,048,576 bytes; 0 is no limit. The most the event history's rows hold, per campaign, counted as the bytes of the rows' bodies. The file takes more than that (row headers and pages); `events.sqlite` holds only the events, and `backups/events.sqlite` is one incremental copy. With the time limit, either one deletes (spec/persistence.md, "Event history"). The server event log keeps its time limit only (`server_log_days`). |
| `position_period_min_s` | The only cap on subscription rates. A request for a shorter period gets this one. The agent's time slice holds whatever the period. |
| `[health]` | Limits, not expectations (spec/errors.md, "Health"). A mission load has no fixed duration; `loading_limit_s` is only when to call a silent DCS hung. |
| `handshake_timeout_s` | On Windows the link's connect to the handshake port waits at least 5 s (`link::REFUSAL_WAIT` in the sidecar), even when this is set lower: Windows sends a refused connect again and reports the refusal only after about 2 s (PRIOR). A shorter wait would end as a timeout, which is no refusal. The health probe's timeout does not depend on this key (spec/errors.md, "Health"). |
| `on_lost` | An author may override it per group through the API. |
| `destroy_retries` | At least 1. A dematerializing entity whose destroy is refused or unknown this many times goes `lost` with the error (spec/world.md). A destroy of an entity DCS should not hold is tried again after the next full enumeration. |
| `[missions] dir`, `dcs_dir` | One folder, named once per side, as `map_path` is: inside the Saved Games profile, such as `<profile>/Missions/nanoprobe`, outside the profile's `nanoprobe/` folder that an uninstall deletes. It holds the operators' mission files, each a `.miz` the operator saves in the Mission Editor (docs/campaign-missions.md); `CreateCampaign` names one by its file name, and the project ships none. A file name is 1 to 128 bytes of `A`-`Z`, `a`-`z`, `0`-`9`, `_`, `-`, `.` and space, ends in `.miz` and does not start with `.`; it must match in case, also on a file system that ignores case, and two names that differ only in case count as one name: no two campaigns that are not finished name them, and they share one play copy record. The sidecar never writes an operator's file. It writes each campaign's play copies as `.nanoprobe/a/<name>` and `.nanoprobe/b/<name>`, and their temporary files beside them (spec/persistence.md, "The campaign's mission"), and nothing else in the folder. Activating or reloading a campaign, and the load at a DCS start, build a play copy and load it with a `MISSION_LOAD` of `dcs_dir` joined to `.nanoprobe/<copy>/<name>`. A key left empty refuses `CreateCampaign` and every activation and `Reload`, and the load at a DCS start ends as `load_failed` (spec/persistence.md, "The load at every DCS start"). The sidecar refuses to start when `dcs_dir` joined to `.nanoprobe/a/` and 128 bytes is over 1,024 bytes, the agent's path limit. DCS's server settings name the mission DCS boots into (LIVE under Wine, docs/results/2026-12-02-mission-file-rewrite.md; PRIOR on Windows), and the sidecar loads the active campaign's play copy at its first attach. Name a mission no campaign names, such as a small lobby mission, because DCS holds the file it runs. |
| `[missions] template_dirs` | The folders a `PutGroupFromTemplate` (spec/world.md, "Group templates") a `PutFromStaticTemplate` (spec/world.md, "Static templates") or a `SetMissionFile` (spec/persistence.md, "Mission files") may name a file in, and a `PutGroup` unit may name a payload preset file in (spec/world.md, "Payload presets"), as the sidecar opens them. A file in a folder below a listed one is allowed. The call's path and each listed folder are resolved, symbolic links and `..` included, before they are compared, so a link that leaves a listed folder is refused. On Windows a path on a network share or a device is refused before anything is opened, unless a listed folder is on that share. An empty list, the default, refuses every path; `[missions] dir` is not allowed unless it is listed. An empty entry is an error at start; a folder that does not exist allows nothing. Only the administrator should be able to write in these folders: the sidecar reads any file there that a controller names. |

Relative paths are relative to the folder that holds `sidecar.toml`.

### Tokens file

```toml
[[token]]
name = "campaign-host"  # for logs; never the token
role = "controller"     # observer, controller or admin
sha256 = "<64 lower-case hex digits>"
```

The file holds the SHA-256 of each token's text, never the token. A caller sends the
token itself (`authorization: Bearer <token>`); the sidecar hashes it and compares the
hash with every entry in constant time. A token is at least 32 characters of printable
ASCII with no spaces. The intended form is 64 hex digits from 32 random bytes. The
installer makes only the agent's handshake token, in this form, and no API token.
The sidecar refuses a presented token that breaks
this rule, since the file holds only hashes and cannot say what a token looks like. An
unknown key, an unknown role, a hash that is not 64 lower-case hex digits, and two
entries with one hash are errors: the sidecar refuses to start.

### Health command

`nanoprobe-sidecar health --config <path>` asks the running sidecar for its verdict
(spec/errors.md), prints it with the seconds since the last heartbeat, and exits with
the code below. While the last scheduled backup failed it also prints why; that does
not change the exit code (spec/persistence.md, "Backups"). It calls `GetServerStatus`
on `[api] listen`, or on loopback at that port when the listener's address is
unspecified. When the listener needs a token, the command reads one with the
`observer` role or higher from the `NANOPROBE_TOKEN` environment variable.

| Exit code | Verdict |
|---|---|
| 0 | `healthy` |
| 1 | `hung` |
| 2 | `gone` |
| 3 | `disabled` |
| 4 | The sidecar did not answer |
