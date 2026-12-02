# Players in the world: adopted aircraft, flight state, and the sampler's cost

| | |
|---|---|
| Question | Whether a player's aircraft shows in the World service as an adopted, unmanaged group with its flight state, and what the leave event and the removal carry when the player leaves it in flight and on the ground; whether the unit exists at the first pump after a leave, and which `OBJECT_GONE` reason the leave gives; whether a sidecar restart with a player in a slot keeps the adoption's IDs and reads the flight state again; which events and flight states DCS gives for an AI helicopter landing in a field, an AI touch-and-go, and an AI hard landing and crash; and what the `inAir` reads cost the sampler against its stored baseline |
| Date | 2026-12-01 (local), seven runs on the server |
| DCS | Server: 2.9.32.30490 dedicated server, branch `dcs_server.release` (LIVE, the runs' provenance). Client: DCS on Windows, a `--dev` build of the agent, joined with `cargo xtask client join` |
| Platform | Server: Linux, `wine-10.0 (Debian 10.0~repack-6)` in Docker. Client: Windows. Host: macOS on arm64 |
| Builds | Agent `55688e4c74e0bd06` (release, eval channel) and `ad3a44d8bcc3007f` (fault injection), both from branch commit `b4f779e`. Review fixes after the runs changed the agent's ABI version string (10 to 11) and the clearing of the `VITALS` flags column between two batches of one pump, a case none of the runs' pumps showed a second batch for (UNVERIFIED for the live runs). Each was removed after the runs. The server's DCS went from 2.9.31.29434 (the baseline's) to 2.9.32.30490 before this step's runs |
| Script | `cargo xtask sidecar <server> --part players-in-world` (`crates/xtask/src/shell_live/players_in_world.rs`), with `lua/experiments/players-in-world/flight-watch.lua` recording what DCS itself reports in the mission scripting environment; the test template's client slots come from `crates/xtask/src/miz_clients.rs`. `NP_PIW_SKIP_AI=1` runs the player steps alone, `NP_PIW_SKIP_PLAYERS=1` the AI cases alone, and `NP_PIW_GO=<folder>` holds each player step until a file of its name exists. Sampler: `cargo xtask sampling <server>` (`crates/xtask/src/sampling_live.rs`). Run 7 used the harness and recorder as committed in `e152633`. Run 5 used the harness between `b4f779e` and `e152633`, uncommitted: the same steps and recorder, with a verdict that still expected a watch to resume across a sidecar restart and with temporary roster log lines in the sidecar, since removed; the recorder now also reads `isExist()` and counts frames in the functions scheduled after a leave, and the harness's verdict checks more fields (`UNIT_LEFT_MISSING`, `managed`, the leave's unit, the helicopter's `LAND` and `TAKEOFF` states, the `no longer kept` refusal); no run has used either yet |
| Rehearsal | `crates/fake-sidecar/tests/players_in_world.rs`, `crates/sim-fake/tests/adoption.rs`, the sampler test `a_flight_mark_reads_in_air_once_with_the_life`, and `crates/xtask/src/miz_clients.rs`'s tests (the committed Caucasus template takes the client groups), all run by `mise run check` |
| Result | Every ruled behavior holds, LIVE, read from the runs' records: the tool's verdict was PASS for run 7 and FAIL for run 5, on its check that a watch resumes across a sidecar restart, which the spec does not promise ("Player aircraft"). The leave event carries the aircraft's last state (in flight: `FLIGHT_STATE_AIR`, 1,980 m, 124 m/s; parked: `FLIGHT_STATE_GROUND`), the group ends with `REMOVAL_CAUSE_ADOPTION_ENDED`, and a sidecar restart keeps the group and unit IDs and reads the flight state again. DCS still holds the unit in the leave event's handler; the agent then reports it gone with reason `MISSING`. A field landing gives `RUNWAY_TOUCH` then `LAND`; a crash gives no `LAND`. An AI touch-and-go could not be produced. The sampler's cost holds against the baseline |

## Method

The run loads a campaign whose own Caucasus template has two blue TF-51D client slots:
`np-air`, in the air at 2,000 m about 21 km southwest of Kutaisi, and `np-ground`, on the
ground at Kutaisi's reference point. Controllers see the World service and events
through the API from the Mac; the recorder reads each watched unit's `inAir()` and
`isExist()` in its own event handler and every 0.5 s of model time, and after a
`S_EVENT_PLAYER_LEAVE_UNIT` at the next two timer ticks.

**Players.** One client joins. The run moves it with `net.force_player_slot` into a
slot. A scripted client moved into a slot stays on the coalition screen, and DCS makes
the aircraft only when the person at the client takes the slot and presses FLY (LIVE:
runs 1 to 4 read `client[2] occupied unit 2` in the server's `dcs.log`, side 2 and slot
`2` from `net.get_player_info`, and no unit `np-air-1` in the mission scripting
environment). In run 5 the person at the client took each slot by hand and pressed FLY;
nobody flew. The run waits for the adopted group with a flight state, moves the client
to spectators (side 0), restarts the sidecar's container with the client in the ground
slot, and moves it out again.

**AI.** The API has no landing order, so the run makes managed groups with `PutGroup`
and gives them DCS tasks in the mission scripting environment: a UH-1H a `Land` task in
a field for 30 s; a Su-25T one waypoint over Senaki-Kolkhi, after which DCS's AI lands
at the nearest airbase (run 1: a Su-25T given one waypoint flew it and landed at
Kutaisi), with a route away handed to it in the same handler that sees its
`S_EVENT_RUNWAY_TOUCH` or `S_EVENT_LAND`; and a Su-25T made 40 m above the ground at
45 m/s, below flying speed, with no task.

## Results

### Player aircraft (run 5)

| Step | Seen |
|---|---|
| Air slot taken | Group `np-air`, `managed` false, `ENTITY_STATE_LIVE`; unit `np-air-1` `FLIGHT_STATE_AIR` from the read when its row was added, 1 s after its `BIRTH` (model 105.668 against 104.634) |
| Air slot left | `S_EVENT_PLAYER_LEAVE_UNIT` with `initiator_state` `FLIGHT_STATE_AIR` (at 105.668), 1,979.7 m, 123.6 m/s, sampled at 106.676; `PLAYER_EVENT_KIND_LEAVE_UNIT` naming the unit. The watch from the revision before the leave reads the group's last state with the unit `UNIT_LEFT_MISSING`, then `Removal` with `REMOVAL_CAUSE_ADOPTION_ENDED`, both at one revision |
| DCS at the leave | In the leave's handler: `isExist()` true, `inAir()` true. Two functions scheduled from the handler ran at `timer.getTime()` 106.921 and 106.922 against the event's 106.92 and found the unit by name with `inAir()` true; 1 ms of model time does not show they ran in a later frame (this run's recorder read no frame count and no `isExist()` there; it does now) |
| Ground slot taken | Group `np-ground`, unit `FLIGHT_STATE_GROUND`; the recorder: `inAir()` false, 1.9 m above the ground |
| Sidecar restarted | The same group ID and unit ID, `ENTITY_STATE_LIVE`; `FLIGHT_STATE_GROUND` read again (at 303.243, after the new sidecar's `HELLO`); no position sample yet (`sampled` absent): the run moved the client out 0.8 s of model time later (304.037), within the 1 s subscribed period. A `WatchWorld` from the revision before the restart (22) answers `OUT_OF_RANGE`, "changes before revision 25 are no longer kept; list again": the changes kept for a resume are in memory |
| Ground slot left | The leave event with `FLIGHT_STATE_GROUND`, no sampled position (none in the 0.8 s since the restart's read), speed 0; the unit `UNIT_LEFT_MISSING`; `REMOVAL_CAUSE_ADOPTION_ENDED`. DCS in the leave's handler: `isExist()` true, `inAir()` false; the two scheduled functions found the unit by name with `inAir()` false (no `isExist()` read and no frame count in this run) |

So the agent's `OBJECT_GONE` for a left player's aircraft gives reason `MISSING`.
Whether the unit exists at the agent's first pump after the leave, a live test D309 asks for, stays UNVERIFIED, an open item for a later run. The recorder runs in the mission scripting environment and cannot show it; the agent's own records can: the frame stamp of the leave `EVENT` against that of the unit's `OBJECT_GONE`, read from a recording of the link.

The player's aircraft's `BIRTH` and the first `PLAYER_EVENT_KIND_ENTER_UNIT` carry no
unit ID: the sidecar adopts the unit when it reads the unit's row, after the birth.
`Player.unit_id` and the World service name it from then on.

### AI cases (run 7, with run 1)

Model seconds since the mission started; state as the event's `initiator_state`.

| Case | Events and the sidecar's flight state |
|---|---|
| UH-1H, `Land` in a field | `RUNWAY_TOUCH` (55) at 127.125; `LAND` (4) at 128.124 with `FLIGHT_STATE_GROUND`, 0.3 m/s; `RUNWAY_TAKEOFF` (54) at 168.642; `TAKEOFF` (3) at 179.643 with `FLIGHT_STATE_AIR`, 90 m, 24.5 m/s. `Unit.flight_state` read `GROUND` from 129.068 and `AIR` from 168.651, the read `RUNWAY_TAKEOFF` asked for, 11 s before `TAKEOFF`. It then flew to Kutaisi and landed: `RUNWAY_TOUCH` at 373.568, `LAND` at 374.562, `ENGINE_SHUTDOWN` (19) at 469.586. Run 1 gave the same sequence |
| Su-25T, touch-and-go | It landed at Senaki-Kolkhi: `RUNWAY_TOUCH` at 441.259 (`inAir()` already false in the handler, 72 m/s), the route away accepted in that handler, then `LAND` at 454.261 with `FLIGHT_STATE_GROUND`, 31 m/s. It did not take off again: DCS's AI finishes a landing once its wheels touch. A touch-and-go is not produced; which states DCS gives for one stays UNVERIFIED |
| Su-25T below flying speed | Made at 4.713; at 5.036, 28 m above the ground at 45 m/s. `PILOT_DEAD` (9), `UNIT_LOST` (30) and `CRASH` (5) at 7.19, no `LAND`. `CRASH` and `UNIT_LOST` carry `FLIGHT_STATE_AIR` from the read when its row was added (4.722), 59 m, 48.2 m/s: the last state the sidecar knew |

`RUNWAY_TOUCH` and `RUNWAY_TAKEOFF` carry no `initiator_state`; `LAND`, `TAKEOFF`,
`CRASH`, `UNIT_LOST` and the leave do (spec/world.md, "Events and the store").

### Sampler cost

`cargo xtask sampling <server>`, bundle `sampling-<server>-20261202T005231Z`, against
the stored baseline, docs/results/2026-11-15-sampler-live-costs.md. The settled 10 s
windows at k = 1 (over 300 frames):

| Figure | Baseline | This run |
|---|---|---|
| Mean share, mirror part | 0.222 % | 0.224 % |
| Mean share, tenth part | 0.290 % | 0.277 % |
| Frames over 250 µs, mirror | 0.24 % | 0.16 % |
| Frames over 250 µs, tenth | 0.20 % | 0.17 % |
| A vitals row (`cost_vitals`) | 1.3-1.5 µs | 0.6-1.4 µs mirror, 1.1-1.4 µs tenth |
| A subscribed row with attitude | 25-45 µs | 19-37 µs |
| A birth row (`us_births` over `rows_births`, mirror) | 24.2-31.8 µs over the 19 stored runs of 2026-11-15 to 2026-11-22 (below) | 30.1 µs |

The reads ride the life read on rows the vitals tier, an add and a flight mark already
read, so a vitals row costs what it did; a birth row reads one more call, about 230 ns,
and its cost is within the spread of the earlier runs. The owner's targets hold. The
comparison crosses a DCS update (2.9.31 to 2.9.32), which no run separates from the
step's change.

The tool's verdict is FAIL on the baseline's open items (the tenth part's vitals read
no row at k = 1, the mirror's vitals rate 4.02 s, four 10 s windows past the pump
bound in each part) and on three checks the baseline passed: the mirror at 2,000
holds one row whose position is 5.2 s old, the mirror at k = 0.1 misses one of 2,032
objects (the last spawned, before its fill ended), and the position period while the
table fills reads 4.13 s in the window of a 1.67 s DCS stall (a 4,531 µs frame, 683
frames where the others hold about 1,120), as the baseline's 3.01 s did at its stall.
Each is a single row or a single window, and none is a tier that reads
`inAir`; no run on 2.9.32 without the step's reads was made to separate them from the
DCS update. They are open items.

## Bundles

`sidecar-<server>-20261202T011526Z` (run 1: AI, and the player step that showed the
coalition screen), `sidecar-<server>-20261202T021725Z` (run 5: players),
`sidecar-<server>-20261202T024635Z` (run 7: AI), `sampling-<server>-20261202T005231Z`.

The birth-row spread, from the `sampling` LOG reports of earlier runs' mirror parts, all
on DCS 2.9.31.29434: `sampling-<server>-` 20261115T170237Z 25.8, 20261115T185344Z 25.7,
20261115T214608Z 26.0, 20261116T083221Z 26.1, 20261117T195016Z 25.9, 20261118T002330Z
26.2, 20261118T060047Z 26.3, 20261120T063109Z 26.7, 20261120T064357Z 26.2,
20261120T065418Z 26.3, 20261120T070527Z 25.8, 20261122T053805Z 27.5, 20261122T061004Z
31.8, 20261122T062011Z 24.2, 20261122T062527Z 31.3, 20261122T064416Z 30.7,
20261122T065248Z 30.2, 20261122T102628Z 30.5, 20261122T105734Z 29.8 µs a row.
