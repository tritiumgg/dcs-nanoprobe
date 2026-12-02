# ADR 0056: Player aircraft are adopted entities of the World service, and players are named by ucid

## Status

Accepted. Supersedes [ADR 0035](0035-players-are-named-by-a-keyed-hash.md).

## Context

Controllers of campaigns with human pilots act on where player aircraft are: they bring
groups in as a player approaches, detect a pickup or a delivery, place something where an
aircraft was lost, and query the area around each player. They also need to tell how a
flight ended. DCS removes a player's aircraft when the player leaves it, so it cannot be
asked afterward.

The sidecar adopts the units players occupy and their groups: it gives them `EntityId`s
and binds them in the agent. Before this decision they had no store entity, so
`ListWorld`, `WatchWorld` and `QueryArea` never showed them, `WorldFilter.managed_only`
had no effect, and no world event or unit carried a position at a leave or an in-air
state. The agent already samples the positions of player units at the subscribed rate
under its budget (ADR 0029, ADR 0031).

ADR 0035 named players by an HMAC of the ucid under a per-server secret. With the store
off the secret lasted only as long as the sidecar process, so a sidecar restart gave
every player a new key, and a controller that keyed its own records by player lost them.

## Decision

**Adopted entities in the World service.** An adopted unit and its group are store
entities with no spec (spec/world.md, "Adopted entities"):

- `ListWorld`, `WatchWorld` and `QueryArea` serve them with `managed = false`, the DCS
  group and unit names as labels, and the units adopted in the group now. Their
  positions go out in `PositionBatch` from the samples the sidecar already takes.
  `managed_only` leaves them out.
- They are journalled (`adopted`), so after a sidecar restart the store holds them under
  the same IDs and its revisions go on from where they were. Capture, restore and the
  reconciler skip them.
- A unit's adoption ends at its `OBJECT_GONE`; the group's when its last unit's does,
  and at a new agent boot, mission generation or campaign. The watcher gets the last
  state, then a `Removal` with the new cause `REMOVAL_CAUSE_ADOPTION_ENDED`. A group's ID
  comes back if a player takes another unit of the same DCS group in the same mission.
- An adopted unit or group is a valid attack order target. Calls that change a spec or
  an order, and `Capture`, fail with `UNMANAGED_ENTITY`. `Capture` turns DCS state into
  a spec for `PutGroup`; an adopted entity has no spec, the World service already serves
  its sampled state, and the `CAPTURE` command names an entity by its platform name.

**Flight state.** `Unit.flight_state` (`UNSPECIFIED`, `GROUND`, `AIR`) with
`flight_state_at` (spec/world.md, "Flight state"):

- The agent calls `Object.inAir` on the unit with a row's life: on every vitals read of a subscribed
  row, when the row is added (covers air starts), after its first `OBJECT` after a
  `HELLO`, and when `S_EVENT_TAKEOFF`, `S_EVENT_LAND`, `S_EVENT_RUNWAY_TAKEOFF` or
  `S_EVENT_RUNWAY_TOUCH` names it, no sooner than 1 s after its last life read. The
  `VITALS` record gains a flags column (bit 0 read, bit 1 in air), not a new record;
  the transport layout version goes to 3.
- The sidecar sets `AIR` at a `TAKEOFF` and `GROUND` at a `LAND` event, at once. The
  later of an event and a read, by model time, wins.
- An enum, not an `optional bool`: `UNSPECIFIED` reads as "not known yet", and the
  values name themselves.

**Last known state on events.** `WorldEvent.initiator_state` and `target_state`, a
`UnitSnapshot` of position with its sample stamp, speed, and flight state with its
stamp, filled by the sidecar from its store with no DCS call, for `PLAYER_LEAVE_UNIT`,
`LAND`, `TAKEOFF`, `CRASH`, `DEAD` and `UNIT_LOST` of a unit the store holds.
`WorldEvent.position` keeps its meaning for mark events. The platform gives no verdict
on how a flight ended (ADR 0012): the controller decides from the leave event's state.

**Players by ucid.** The API names a player by the ucid DCS gives the client, in fields
named `ucid` and `ucids`: `Player`, `PlayerEvent`, the world-event player fields,
`Occupancy`, `ListBans` and `Ban`, `Kick`, `Ban`, `Unban`, `MovePlayer`, `SendChat`,
the event filter, author, menu, loadout and extension events. The keyring and its secret
are gone. Logs never write a ucid, and diagnostics bundles still redact any 32-digit hex
text. The rename is a breaking change accepted for 0.4.0 while the API is `v1alpha1`;
`proto/BREAKING.md` records it, and the Buf breaking check accepts the breaks of the
change that edits that file.

Rejected:

- A position on `Player`, and a separate stream of player positions: a second way to
  read positions, beside the World service every controller already watches.
- Adopted entities in memory only: a sidecar restart would lose their IDs, and the
  store's revisions would not cover them.
- A new sample record for flight state: a flags column costs a byte a row and no new
  record kind.
- A verdict such as "landed" or "abandoned in flight" on the leave event: policy that
  belongs to the controller.
- Keeping the keyed hash and persisting the secret with the store off: the store off
  persists nothing by design, and a ucid is what DCS ban lists and other tools use.

## Consequences

- Controllers see players' aircraft where they see everything else, with the same
  filters and the same resume rules.
- An adopted group's ID can be removed and come back within one mission; a watcher
  treats the later upsert as new.
- The ucid is the same on every server (PRIOR), so a consumer can join a player's records
  across servers and across restarts. The API, the event stream and the store carry it;
  logs and bundles do not.
- The sampler reads `inAir`, about 230 ns a call (LIVE,
  docs/results/2026-11-11-server-gate.md), on the rows above.
- Flight state, speed and the sample stamp are kept in memory only.
- The campaign store is schema 4 and the server store schema 2. When it loads an events
  file, the server log included, the sidecar rewrites its player keys to ucids with the
  pairs the server store keeps in `legacy_player_key`.
