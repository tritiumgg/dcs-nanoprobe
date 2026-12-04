# Airdrome IDs and warehouse airport keys, against a running DCS

Whether an airdrome's `Airbase:getID()` equals its key in the running mission's
`warehouses.airports`, the number under which the play copy build writes
`dynamicSpawn` (spec/persistence.md, "The campaign's mission"). It answers lead E7 of
docs/results/2026-11-15-s19-shell-reload-health.md and corrects its verdict, "Not equal
on Afghanistan: 29 airdromes, 26 warehouse airports". That run compared counts. This one
matches each key: every key equals one airdrome's `getID()`, and the difference in count
is three airdromes with no key. Every result is LIVE.

| | |
|---|---|
| Date | 2026-12-03 |
| DCS | 2.9.32.30490, `dcs_server.release`, the dedicated server |
| Platform | Linux, `wine-10.0 (Debian 10.0~repack-6)` in Docker |
| Build | Agent `2932a0025488eb24` (`--dev`) |
| Script | `lua/experiments/campaign-mission/airport-ids.lua`, run with `cargo xtask eval <server> server lua/experiments/campaign-mission/airport-ids.lua`, once with a Caucasus mission running and once with an Afghanistan mission |
| Rule | Recorded as read. The IDs match when every warehouse airport key is the `getID()` of exactly one airdrome (category 0) |
| Result | They match on both maps |

## Results

| Map | Airbases (all airdromes) | `warehouses.airports` keys | Keys equal to one airdrome's `getID()` | Airdromes with no key |
|---|---|---|---|---|
| Caucasus | 21 | 21 | 21 | none |
| Afghanistan | 29 | 26 | 26 | FOB Thunder (26), FOB Camp Dubs (27), FOB Clark (28) |

The airports were read from `env.warehouses` in the server state (the script reports
`warehouses_source` as `env.warehouses`), a different table from the
`env.mission.warehouses` that docs/results/2026-11-17-person-fixes.md could not read
there.

The three FOBs of Afghanistan have no warehouse airport key, and their warehouses read
(`getWarehouse():getInventory()` returned a table). Every warehouse airport of both
missions had `unlimitedAircrafts` true and no `dynamicSpawn`, and every airbase's
inventory listed no aircraft kind: an unlimited airport lists no aircraft.

## What it decides

The restore of an airport's aircraft (spec/world.md, "Airbase owner and stock") works
from its last known stock by name and does not use the airport number. The match is recorded for a later change that needs to
join an airport number to an airbase (an `airdrome` number in `AIRBASE`, for example).
