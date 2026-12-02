# Mission file rewrite while DCS runs it

Whether a `.miz` that DCS is running can be changed, by DCS's own Lua or by another
process, and whether loading the same path again reads the new content. All results are
LIVE.

| | |
|---|---|
| Date | 2026-12-02, local time |
| Windows | DCS 2.9.32.30490, a client hosting a private multiplayer session (`lua/experiments/alone/host-session.lua`), started through the profile's start task over SSH. Windows PowerShell 5.1 |
| Wine | DCS 2.9.32.30490 (`dcs_server.release`), the dedicated server under Wine 10.0 (`wine-10.0 (Debian 10.0~repack-6)`) in a Docker container |
| Build | Windows: agent `fe15bcc59e23dd6b` deployed with `--dev`. Wine: agent `365d33e8c837e512`, the development deploy already on the server |
| Scripts | `lua/experiments/mission-file/`: `variants.py` makes three copies of `tests/fixtures/templates/caucasus.miz` that differ only in `mission.start_time` (a 28800, b 50400, c 64800); `run.sh` runs one case of `step.lua` in the hook state through `cargo xtask eval`; `external.ps1` and `external.sh` hold the commands another process ran, sent one at a time over SSH |
| Rehearsal | `step.lua` under the strict mock (`lua/mock/dcs.lua`), every case but `stop`, before either run. The mock has no `net.stop_game`, so `stop` was not rehearsed; it is three calls under `pcall` |

The mission-list cases in `step.lua` (`list-append`, `list-delete`) were not run: the
design they served was dropped before the run. `read` recorded each target's mission list.

## Results

| Case | Windows | Wine |
|---|---|---|
| DCS's own Lua opens the running mission for writing (`io.open(path, 'wb')` in the hook state) | Refused: `can't open ... for 'wb'` | Refused: `can't open ... for 'wb'` |
| Another process overwrites the running mission in place (`File.Copy` with overwrite; `cp`) | Refused: "being used by another process" | Done, by a native Linux process |
| Another process deletes the running mission, or renames it away | Refused: "being used by another process" | Not run |
| Another process renames a new file over the running mission (`Move-Item -Force`, `move /Y`) | Refused: "Access is denied" | Done (`mv -f`), by a native Linux process |
| `File.Replace` over the running mission | Not settled: the call was given a null backup path and failed on its arguments ("The path is not of a legal form") before it reached the file | Not run |
| The running mission's file, after DCS loaded another mission | Overwritten in place by another process (`File.Copy`), and its hash matched the source | Not run |
| `net.load_mission` of the same path after its bytes changed | Read the new bytes: `start_time` 50400 from both `DCS.getCurrentMission` and `env.mission` | Read the new bytes: 50400 after `cp`, then 64800 after `mv -f` |
| A Wine process overwrites the running mission (`wine cmd /c copy /Y`) | — | Refused: the file's hash did not change |
| `net.stop_game()` in the hook state, then another process overwrites the mission that was running (`File.Copy`; `wine cmd /c copy /Y`), 10 s later | Done: the hash matched the source, and DCS was still running | Done: the hash matched the source, and DCS was still running |
| `net.load_mission` after `net.stop_game()` on the dedicated server | — | Did nothing: it returned no value, and no mission loaded. The log reads `server has stopped` and `Session was closed`; the server went on listening on its port. A container restart brought back the server's own mission |

`net.load_mission` returned 0 for every load of a running server, on both platforms.
`net.stop_game()` returned no value on both. After the stop, the hosted session on
Windows started again through `lua/experiments/alone/host-session.lua`, and the overwrite
of the running file was refused again ("being used by another process"), as in the first
run.

## What it means

- DCS holds the `.miz` it runs open for the whole mission, with no write or delete
  sharing, on Windows and under Wine. Every Windows process is refused, DCS's own Lua
  included. Under Wine the same holds for Wine processes; a native Linux process is not
  bound by it.
- DCS lets go of the file when it loads another mission, and when the mission stops
  (`net.stop_game`) with DCS still running. It reads the file again from disk at every
  load of that path.
- So the one way to change a running mission's file that works on both platforms is to
  write it while DCS is not running it: DCS down, the mission stopped, or another
  mission loaded. A
  native Linux writer beside Wine can write at any time, but a design must work on
  Windows too.
- A file DCS has not loaded can be written at any time.
- On the dedicated server a stopped mission closes the multiplayer session, and
  `net.load_mission` does not start it again.

## Where the machines were left

Windows: DCS closed through the stop task, the agent undeployed and the probe files
removed. The multiplayer tracks the hosted sessions wrote (`server-20261202-174319.trk`,
`server-20261202-174430.trk`, `server-20261202-181504.trk`, about 20 KB each) are
still in `Tracks/Multiplayer/`: the SSH account is denied their deletion. DCS itself rewrote
`Config/options.lua`, `Config/InstantActionGeneratorParams.lua` and
`MissionEditor/modules.lua` and added a shop image at its start and exit.

Wine: the server's own mission loaded again (by a container restart after the stop
case), the probe files and the five multiplayer
tracks of the probe's missions removed, and `nanoprobe/dev/load.taken` written back as
it was. The track of the server's earlier session, which DCS wrote when the first probe
mission replaced it, was kept.
