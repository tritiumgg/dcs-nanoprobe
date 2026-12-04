# The generation's start in the transport, against a running DCS

What the agent reads of each generation's start (`LIFECYCLE` `start_time`, `start_year`,
`start_month`, `start_day`, spec/records.md "Layout: LIFECYCLE") and what the sidecar
does with it (spec/persistence.md, "A clock that went back"), on a dedicated server: the
operator's own file loaded right after the campaign's mission, `NextMission.start`
carried by a `Reload`, and a restart of the running play copy. Also the sampler's cost
with the agent of the change. Every result is LIVE unless marked.

| | |
|---|---|
| Date | 2026-12-03 (the run started at 19:00 EST) |
| DCS | 2.9.32.30490, `dcs_server.release`, the dedicated server |
| Platform | Linux, `wine-10.0 (Debian 10.0~repack-6)` in Docker. Host: macOS on arm64 |
| Builds | Agent `2932a0025488eb24` (`--dev`, ABI 12), DLL SHA-256 `9923a348694721860423b093872ffc4c3e736dcd95e386e3b429c9053383d3fa`. Sidecar `nanoprobe-sidecar` static Linux build, SHA-256 `b3080bd636c3c84b9a5ee02e5188aed1d59ce4cc04e7481dc638da7ca14e8fea`. Both from the change of the commit that adds this document, before its review ("The tree of the run") |
| Script | `cargo xtask sidecar <server> --part campaign-mission` (`crates/xtask/src/shell_live/campaign_mission.rs`), as in docs/results/2026-12-03-campaign-mission-live.md, with two more steps, `operator_file` and `next_start`, `copy_error` read in the status, and the `rewound` step's `generation_start` checked against `env.mission` read in DCS. Then `cargo xtask sampling <server>` |
| Rehearsal | `cargo test -p nanoprobe-api --no-default-features --lib hub::tests::` against the fake sim, which reads a loaded file's start: `the_campaigns_file_name_is_a_restart_only_at_the_play_copys_start` and the restart and other-mission tests of `mission_run.rs`. `lua/tests/link.lua` checks the start in `LIFECYCLE` across 10 reloads of the mock |
| Result | Every pass check of the tool held, in all 8 steps. Bundle `sidecar-<server>-20261204T000038Z` |

## The tree of the run

The run used the working tree of `00acdc6` with the change of the commit that adds this
document, before the review rounds. The review changed no behavior the run showed. It changed the tool's checks
(`copy_error` checked in every watch of `rewound`, `other_mission`, `operator_file` and
the broken-file reload, which the run's tool skipped; counted from the bundle, none of
those watches logged one), guarded the start comparisons against overflow on a stored
start (`abs_diff`), added host tests (the 1 s edge, a reported start that differs from
the stored one, a start the hook cannot read), and changed the wording of the specs, the
ADR and the guides. The live part was not run again.

## What the tool checked

The steps of the earlier run (activation, outside read, DCS restart, another mission,
restart of the play copy, edit) checked what docs/results/2026-12-03-campaign-mission-live.md
lists, and held again. The new checks:

| Step | Checked by the tool |
|---|---|
| Every step but the outside read | `copy_error` empty in the status reads of some watches (the run's tool skipped the administrator's loads and the broken file; the review made it check every watch). Counted from the bundle: 0 of the 40 status changes the watches logged carry one (`copy_error` is part of each logged status, so any change to it is logged) |
| Restart of the play copy | The `CLOCK_REWOUND` event's `generation_start` equals the start DCS runs: `env.mission.date` and `env.mission.start_time` read in the server state through the eval channel |
| Operator's file | The operator's file and the play copy have starts at least 1 s apart; DCS runs the operator's file (not a play copy) at the operator's file's start; one `OTHER_MISSION` event and no `CLOCK_REWOUND` event added; `running` false; a new generation; `Reload` brings a play copy back in a later generation |
| Next start | After `UpdateMission` sets `NextMission.start` and a `Reload`: DCS runs that start; `GetMission` shows `start` cleared; the campaign clock is at or past the start, by less than 600 s; a new generation |

## Results

### 1. The operator's own file loaded right after the campaign's mission

DCS ran the play copy `.nanoprobe/a/np-live-campaign.miz`, whose start was the restarted
generation's (2016-06-21 08:00:05 on the mission's calendar, Unix 1466496005). The
operator's own file `np-live-campaign.miz`, start 08:00:00 (Unix 1466496000), was loaded
in DCS with `net.load_mission` through the eval channel. Before the change it would have
read as a restart of the play copy: same file name, a generation directly after the
campaign's.

| Read | Value |
|---|---|
| `env.mission` start in DCS after the load | 1466496000, the operator's file's |
| Events added | one `OTHER_MISSION`, no `CLOCK_REWOUND` |
| Status after the load | generation 6, `running` false, reason `OTHER_MISSION` (and `CLOCK_REWOUND`, still held from the restart step: no `Reload` came between) |
| `net.load_mission` to `LOADING` | 0.16 s |
| `Reload` after it | a play copy (`.nanoprobe/b/`) in generation 7, `running` true, no reason; 0.77 s to `LOADING` |

So the start the agent read at `onSimulationStart` was known and was not the play
copy's: an unknown start, or the previous generation's, would have read as a restart and
failed the step. The run does not compare the reported start with the start DCS ran; that
it equals the new generation's start is shown against the mock (`lua/tests/link.lua`).

### 2. `NextMission.start` carried by a `Reload`

`UpdateMission` set `NextMission.start` to Unix 2000000000 (2033-05-18 03:33:20), then
`Reload`. DCS ran that start (`env.mission` read in DCS: 2000000000), `GetMission` showed
`start` cleared, and the campaign clock read 2000000000 (the simulation starts paused).
Generation 8, 0.78 s from the request to `LOADING`.

### 3. A restart of the running play copy

The play copy's path loaded again in DCS after 30 s of model time: one `CLOCK_REWOUND`
event with `generation_start` 1466496005 and `clock_reached` 1466496035. The
`generation_start` equals the start DCS ran, read from `env.mission`. The play copy's
start, which the store holds, is the same value, so the run does not show which of the
two the sidecar took; `a_restarts_clock_and_event_take_the_start_the_agent_reports`
(`crates/api/src/hub/tests/mission_run.rs`) checks that it takes the agent's.

### 4. Load times

From the request's return to the first `LOADING` a 150 ms poll saw, an upper bound of
`APPLIED` to `LOADING` (the method of the earlier document): activation 2.01 s, `Reload`
after another mission 1.09 s, after the operator's file 0.77 s, with a next start 0.78 s,
after the edit 0.78 s, after the broken file 0.82 s. All far inside the 60 s rule.

## Sampler cost

`cargo xtask sampling <server>`, bundle `sampling-<server>-20261204T001128Z`, against the
run of docs/results/2026-12-01-players-in-the-world.md ("Sampler cost", DCS 2.9.32), the
"before": no agent crate changed between that run and `00acdc6`. The change adds one
guarded `net.dostring_in` at `onSimulationStart` and nothing per frame. The figures are
read from the status windows of `mirror-probe.jsonl` and `tenth-probe.jsonl`: 10 s
windows of more than 300 frames at k = 1. The earlier run's bundle is not kept, so its
window selection could not be re-derived; the figures compare within that limit.

| Figure | Baseline (docs/results/2026-11-15-sampler-live-costs.md) | 2026-12-01 run | This run |
|---|---|---|---|
| Mean share, mirror part | 0.222 % | 0.224 % | 0.229 % (46 windows) |
| Mean share, tenth part | 0.290 % | 0.277 % | 0.287 % (22 windows) |
| Frames over 250 µs, mirror | 0.24 % | 0.16 % | 0.19 % (87 of 46,712) |
| Frames over 250 µs, tenth | 0.20 % | 0.17 % | 0.13 % (28 of 22,310) |
| A vitals row (`cost_vitals`) | 1.3-1.5 µs | 0.6-1.4 µs mirror, 1.1-1.4 µs tenth | 0.7-2.8 µs mirror (0.9-1.2 µs once births end), 1.3-1.6 µs tenth |
| A subscribed row with attitude | 25-45 µs | 19-37 µs | 23-31 µs (tenth part) |
| A birth row (`us_births` over `rows_births`, mirror) | 24.2-31.8 µs (the 2026-12-01 document's 19 stored runs) | 30.1 µs | 30.5 µs |

The tenth part's share, the frames over 250 µs (the tenth part's below both earlier
runs), the subscribed rows and the birth rows are within the baseline's and the
2026-12-01 run's figures. Three figures are above both: the mirror part's mean share,
0.229 % against 0.222 % and 0.224 % (0.007 and 0.005 points); the mirror part's vitals row, up to
2.8 µs in windows that also hold births and 0.9-1.2 µs once births end; and the tenth
part's vitals row, 1.3-1.6 µs, 0.1 µs above both. The change adds no work per frame
(one read at `onSimulationStart`), so these are taken as the windows' spread, not the
change's cost; the run does not separate the two. The owner's targets hold.

The tool's verdict is FAIL, on the same open items as the earlier run: the tenth part's
vitals read no row at k = 1, the mirror's vitals rate at 2,000 (4.47 s, below the
4.5-6.5 s band), and 10 s windows past the pump bound (five in the mirror part, one in
the tenth). The tenth part's mirror match fails at k = 1 on one row whose position is
5.26 s old (and one late row), and at k = 0.1 on one missing object of 2,032 (object
8000021), as the earlier run's did (5.2 s, one of 2,032). None is a read this change
adds.

## Open items

- The operator's own file less than one second from the play copy's start, loaded right
  after the campaign's mission, still reads as a restart (spec/persistence.md, "A clock
  that went back"). A marker the build writes into the play copy would tell the two
  apart.
- Whether the start the agent reports equals the start DCS runs is not compared live
  (section 1).

## Where the machines were left

Server: the profile's `nanoprobe/`, `Scripts/`, `Config/`, `Missions/` and `Persistence/`
were copied aside in the container before the run. After it, the build found
(`365d33e8c837e512`) was made active again, DCS restarted onto it with
`cargo xtask restart`, the version folders the runs deployed were removed, and
`nanoprobe/dev/`, `nanoprobe/logs/` and the files beside them were written back from the
copy. The 13 multiplayer tracks, 4 DCS logs and the magnetic variation table for
2033-05 (`Data/MagVar/TabularData/2033_05_v3.bin`, written when DCS ran the
`NextMission.start` of 2033) that the runs added were removed. The SHA-256 of every file
of the profile outside `Logs/` and `Tracks/` equals the sums taken before the run, except
`Config/authdata.bin` and `dcs.lock`, which DCS writes at every start. DCS runs its own
mission, paused, with no player connected. The sidecar part removed its container, image
and folders itself; the host's containers, images, volumes and networks match the list
taken before the run.
