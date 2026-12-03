# The campaign's mission against a running DCS

How the sidecar loads, follows and defends the campaign's mission on a dedicated
server (ADR 0057): the load of an operator's file, the load at a DCS start, another
mission loaded without the sidecar, a restart of the running mission, an edited and a
broken operator's file, and the time DCS takes to start a load. Every result is LIVE for
the committed tree the run used ("The tree of the run" below), unless marked.

| | |
|---|---|
| Date | 2026-12-03 (the run started at 22:25 UTC) |
| DCS | 2.9.32.30490, `dcs_server.release`, the dedicated server |
| Platform | Linux, `wine-10.0 (Debian 10.0~repack-6)` in Docker. Host: macOS on arm64 |
| Builds | Sidecar `nanoprobe-sidecar` static Linux build, SHA-256 `e173bcd34bc8d5fdbf0fc982ae207e9174b19809ef1c691d7e87c861539ec71b`, from the committed tree `04c4cd2` (`v0.4.0-4-g04c4cd2`, clean). Agent `fe15bcc59e23dd6b` (`--dev`, the eval channel), which `deploy` wrote for the run |
| Script | `cargo xtask sidecar <server> --part campaign-mission` (`crates/xtask/src/shell_live/campaign_mission.rs`, wired in `crates/xtask/src/sidecar.rs`). The run starts the product's sidecar in a container beside the game container (restart policy `on-failure`, store on a host folder), saves the committed Caucasus mission as the operator's file in `[missions] dir`, and drives the API from the Mac. Another mission is loaded with `net.load_mission` in the hook state through the eval channel (`cargo xtask eval`), because the web GUI is not reachable from the Mac |
| Rehearsal | `cargo test -p nanoprobe-api --no-default-features --lib hub::tests::` covers each step against the fake sim: `mission_run.rs` (start load, boot mission, other mission and its one event, `Reload` after it, restart of the same play copy and the clock rewound event, a failed load, `file_rejected`), `play.rs` (the other copy takes a write, the last good copy used for a file that fails a check, only a load replaces it). The tool's two unit tests (`cargo test -p xtask campaign_mission`) check that the edit changes only the sortie text and that the running copy is read from DCS's path. The live driver has no fake target to run against |
| Result | Every pass check of the tool held ("What the tool checked" below); the items it does not check were read from its recorded output by hand. The one load the sidecar sends takes 0.8 to 1.9 s from the request's return to the first `LOADING` a 150 ms poll saw, far inside the 60 s rule |

## The tree of the run

The sidecar of the run was built from the committed tree `04c4cd2`, clean, so the run
reproduces from that commit with `cargo xtask sidecar <server> --part campaign-mission`.
Covered LIVE by the printed status timeline: after a DCS restart the start load takes
the clock the ended generation reached (the `CLOCK_REWOUND` event's `clock_reached` is
30 s after `generation_start`, the held model time), and `campaign_mission.running` is
false while no agent is attached (the `SIM_STATE_HUNG` and `SIM_STATE_UNSPECIFIED`
statuses of step 2). A held play copy's `copy_error` and the start that
`NextMission.start` carries are not read by the driver; no LIVE result covers them.

## What the tool checked

The driver's pass checks, by step. Everything else in this document was read by hand
from the run's recorded output (the status timeline, the events, the figures).

| Step | Checked by the tool |
|---|---|
| Activation | The play copy's path under `.nanoprobe/a` or `b`; `last_good` equal to the operator's file's SHA-256; the campaign's file name |
| Outside read | The two SHA-256 sums equal |
| Restart | The boot mission seen with `load_owed`; `LOADING` seen; the running path a play copy; no event added after the boot mission |
| Another mission | The `Capture` refusal's code `FAILED_PRECONDITION` and reason `MISSION_NOT_LOADED`; one `OTHER_MISSION` event added; `running` false while the other mission runs; the reloaded path a play copy; no `load_failed` |
| Restart of the play copy | One `CLOCK_REWOUND` event added, with the play copy's file name and `clock_reached` after `generation_start`; a new generation |
| Edit | The sortie text and `last_good` after the edit; after the break the sortie text unchanged, `last_good` unchanged, a non-empty `file_error`, a new generation through `LOADING` and no `load_failed` |

Read by hand, not checked by the tool: `running` false and the stale `dcs_mission` while
DCS is gone; the `clock_reached` figure (30 s after `generation_start`); the times.

## Method

The run records the status (`ServerStatus.sim_state`, `campaign_mission`) about every
150 ms from the Mac through the sidecar's API, and prints each change. "Request to
`LOADING`" is the time from the return of the API call that owes the load (`CreateCampaign`
with activation, `Reload`) to the first status that shows `SIM_STATE_LOADING`. The poll
cannot see the agent's `APPLIED`; the figure is an upper bound of `APPLIED` to `LOADING`
by one status call, one sidecar step and the poll interval. The start load after a DCS
restart is timed from the first status that shows `load_owed`. A load DCS began for an
administrator is timed from the return of `net.load_mission`. No hold of the simulation
was needed (`holds` 0 in every step).

The simulation of the server's own mission starts paused and every play copy loaded
paused too. The two steps that need model time to pass hold the simulation for 30 s of
model time first (`Run::hold`).

## Results

### 1. Activation of a campaign made from the operator's file

`CreateCampaign` with `mission_file` naming the file and `activate` set. The play copy
`.nanoprobe/a/<name>` was written in the mission folder (3,203 bytes, one copy; `b` did
not exist), DCS reported it as the running mission
(`...\.nanoprobe\a\<name>`), and the status changed from `load_owed` to running with no reason.
`GetCampaign` returned the file's theater (`Caucasus`), the file name, and `last_good`
with the SHA-256 of the operator's file. The play copy's own SHA-256 differs from the
operator's file (the sidecar builds it).

| Time since the call | Status |
|---|---|
| 0.00 s | `load_owed`, DCS runs the boot mission (paused), `running` false |
| 1.40 s | `SIM_STATE_STOPPING` |
| 1.87 s | `SIM_STATE_LOADING`, generation 2 |
| 18.84 s | generation 2, `running` true, `dcs_mission` the play copy's name, no reason (`SIM_STATE_HUNG` in the status) |

### 2. A DCS restart (`cargo xtask restart`): the boot mission, then the start load

The sidecar's container ended with "the agent is gone after a DCS restart; exiting" and
started again by its restart policy. The campaign was kept in its store.

| Time since the restart | Status |
|---|---|
| 0.00 s | running the play copy (`a`) |
| 4.23 s | the sidecar does not answer |
| 93.39 s | `SIM_STATE_HUNG`, generation 0, `running` false, `dcs_mission` the last name |
| 137.25 s | `SIM_STATE_UNSPECIFIED`, generation 0, `running` false, the same name |
| 141.61 s | the boot mission (`Margo_Range_v1.0.miz`), paused, generation 1, `running` false, `load_owed`; no `OTHER_MISSION` event |
| 142.24 s | `SIM_STATE_STOPPING` |
| 142.71 s | `SIM_STATE_LOADING`, generation 2 (1.10 s after `load_owed` showed) |
| 159.69 s | the other play copy (`b`), `running` true, no reason |

So the boot mission is never the campaign's: `load_owed` held, no event, and the start
load replaced it.

### 3. Another mission, without the sidecar, then `Reload`

`net.load_mission` of the server's own mission, in the hook state (it returned 0).

| Time since the call | Status |
|---|---|
| 0.00 s | `SIM_STATE_STOPPING`, still the play copy |
| 0.79 s | `SIM_STATE_LOADING`, generation 3 |
| 58.03 s | paused, `dcs_mission` the other mission, `running` false, `other_mission` |

- `Capture` answered `FAILED_PRECONDITION`, `ERROR_REASON_MISSION_NOT_LOADED`, "the campaign's mission does not run: DCS runs `Margo_Range_v1.0.miz`".
- One `MISSION_EVENT_KIND_OTHER_MISSION` event, `mission_file` the other mission's name, was added.
- `Reload`: `load_owed` at once (`other_mission` ended), `SIM_STATE_LOADING` 1.09 s after the call, the campaign's mission running at 17.97 s with no reason.

### 4. The running play copy loaded again (restart of the mission)

After 30 s of model time, `net.load_mission` of the path DCS reported for the running play
copy (it returned 0). The status went to `SIM_STATE_LOADING` 0.16 s later, and 2.34 s
after the call the campaign's mission ran again with the reason `clock_rewound`. One
`MISSION_EVENT_KIND_CLOCK_REWOUND` event, `mission_file` the play copy's name, with
`clock_reached` 30 s after `generation_start` (the held model time). The next `Reload`
ended the reason when its generation began.

### 5. The operator's file edited, then broken, while the campaign runs

- Edit: the file written over from the Mac with a new sortie text (the dictionary entry
  `DictKey_sortie_5`, empty before). Nothing changed until `Reload`. After `Reload`
  (`LOADING` 0.79 s after the call) DCS read the new text
  (`env.getValueDictByKey` in the mission scripting environment: the new text), and
  `last_good` held the edited file's SHA-256.
- Break: the file truncated to 300 bytes. `Reload` (`LOADING` 0.81 s after the call)
  loaded the last good copy: the sortie text stayed the edited one, `last_good` did not
  change, and the status carried `file_rejected` with `file_error`
  `mission file "<name>" does not parse: not a .miz: invalid Zip archive: Could not find EOCD`.

### 6. Items the spec held as UNVERIFIED

| Item | Result |
|---|---|
| Another process can read the `.miz` DCS runs under Wine (not run on Windows: UNVERIFIED there) | LIVE: `sha256sum` in the game container and a read over SSH from the Mac both returned `5cac89c0...6fd6b7` for the running play copy (3,203 bytes), with no error. DCS held the file open (it was the running mission) |
| A country can change side without a load | Not run: no controller call changes a country's side and the in-game call that could was not tried on a shared server |
| A server browser shows the folder of the loaded mission (`.nanoprobe/a/`) | Not run: no client was joined |

### 7. The 60 s rule: `APPLIED` to `LOADING`

| Load | Request to `LOADING` (upper bound) |
|---|---|
| Activation | 1.87 s |
| Start load after a DCS restart (from `load_owed` seen) | 1.10 s |
| `Reload` after another mission | 1.09 s |
| `Reload` of the edited file | 0.79 s |
| `Reload` of the broken file | 0.81 s |
| Administrator's load of another mission (no sidecar) | 0.79 s |
| Administrator's load of the running play copy (no sidecar) | 0.16 s |

`SIM_STATE_STOPPING` showed 0.5 to 0.6 s before `LOADING` in each load the sidecar sent
(0.47 s for the activation). The longest figure is 1.9 s, a first load after the boot
mission. The load itself then took 17 to 19 s to reach a running mission for the 3 KB play
copy when DCS ran another mission (2.3 to 3.0 s for a restart of the running copy, section 4,
and for the `Reload` of the edited and the broken file) and 58 s for the server's own 3.5 MB mission
(DCS's work, not the rule). The 60 s limit has room by a factor of 31. The poll did not
see the agent's `APPLIED`, so the real `APPLIED` to `LOADING` time is shorter than every
figure above.

## What it means

- The code step's behavior holds on a real DCS under Wine: the play copy loads, a DCS
  start loads the play copy after the boot mission, another mission gets no work and one
  event, `Reload` brings the campaign back, a restart of the same play copy is told by
  the event and the reason, an edit shows at the next `Reload`, and a broken file
  falls back to the last good copy and says so.
- While DCS was gone and until the new agent boot attached,
  `ServerStatus.campaign_mission.running` was false (`SIM_STATE_HUNG`,
  `SIM_STATE_UNSPECIFIED`); `dcs_mission` kept naming the last mission DCS reported.
- A DCS restart with the sidecar's container policy `on-failure` takes about 142 s from
  the restart to the boot mission's status here (DCS's own start), and the sidecar
  needs no help.
- The 60 s rule needs no change.

## Where the machines were left

Server: the run removed the sidecar's container and image, its map folder, store folder
and mission folder (with `.nanoprobe/`), and put `agent.toml` back. After the run, the
agent was rolled back to the build found (`365d33e8c837e512`), the version folder of
the build the run deployed was removed, `manifest.txt`, `running.txt` and the two files
of `nanoprobe/dev/lua/` that `deploy --dev` overwrote (`pause.lua`, `scenario.lua`) were
written back from a copy taken before the run, the four files `deploy --dev` added to
`nanoprobe/dev/lua/` were removed, and DCS was restarted with `cargo xtask restart`: it
runs its own mission, paused, with no player connected. The 7 multiplayer tracks DCS
wrote while the run loaded missions were removed. The SHA-256 of every file under the
profile's `nanoprobe/` outside `logs/` equals the sums taken before the run. Not put back:
the container host's Docker build cache (the tool leaves a non-empty cache as it is). The
run's bundle is in the repository's ignored `bundles/` folder.
