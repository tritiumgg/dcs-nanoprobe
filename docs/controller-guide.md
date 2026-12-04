# Controller guide

A controller is a program that runs a campaign through the gRPC API. This guide gives
the model, every service, the rules for errors and retries, and recipes. It sits on top
of the schema and the specifications. For exact fields read the schema in
[proto/nanoprobe/v1alpha1/](../proto/nanoprobe/v1alpha1/); for exact behavior read
[spec/world.md](../spec/world.md) and [spec/errors.md](../spec/errors.md). Where this
guide and those files differ, they win.

The API is `nanoprobe.v1alpha1`. A release may change it in ways that break generated
code until it leaves alpha. [api-clients.md](api-clients.md) shows how to generate a
client in any language. An AI coding tool can load the skill in
[skills/nanoprobe/](../skills/nanoprobe/), which points at this guide;
[its README](../skills/nanoprobe/README.md) says where each tool looks for it.

## The model

**Server, sidecar and agent.** The agent runs inside DCS. The sidecar runs beside DCS,
stores the world, and serves the API on `127.0.0.1:47311` by default. A controller talks
only to the sidecar.

**Campaign.** A campaign is one persistent world with its own store. Several can exist
on a server; at most one is active. A campaign is `ACTIVE`, `SUSPENDED` or `FINISHED`. A
campaign runs on one mission file, which the operator saves in the mission folder and
`CreateCampaign` names (`mission_file`). The file's `theatre` is the campaign's only
theater. Activating the campaign builds a play copy of the file, loads it in DCS,
restores the campaign's groups, and suspends the one that was active. The sidecar loads
the active campaign's mission again at every DCS start, whatever mission DCS booted
([spec/persistence.md](../spec/persistence.md), "Sidecar start and stop"). Suspending
one captures its groups, checkpoints and closes its store; DCS keeps running, unmanaged.
A finished campaign is read-only.

**Entities.** The world holds groups and their units, statics, airbases with their
warehouses, marks, drawings, menu items and extensions. The sidecar gives each
managed entity an `EntityId` that is unique in its campaign and never reused. The API
never shows DCS object IDs. [spec/world.md](../spec/world.md), "Kinds", says what
each kind carries.

**Managed and unmanaged.** A managed entity was made by the platform from a spec. An
unmanaged one was not: a player's aircraft, a unit placed in the Mission Editor, a
dynamic-spawn aircraft. The platform never orders, reconciles or destroys an unmanaged
entity. Events report unmanaged objects too, by their DCS type in `initiator_type` and
`target_type`.

**Adopted entities.** The sidecar adopts the units players occupy, and their DCS
groups, and gives each an `EntityId`. An adopted entity has no spec and no order.
`ListWorld`, `WatchWorld` and `QueryArea` serve it beside managed ones, with
`managed` false, the DCS group and unit names as labels, state `LIVE`, and spec and
order revisions 0. A group holds the units adopted in it now. Positions come in
`PositionBatch` at the subscribed rate, and `Unit.speed` and `Unit.sampled` are filled.
A watch sends a unit again when it starts or stops moving; for its current speed in
between, call `ListWorld` or `QueryArea`.
`Unit.flight_state` is `GROUND` or `AIR` with `flight_state_at`, or `UNSPECIFIED` until
known. Set `WorldFilter.managed_only` to leave adopted groups out. The ID appears in
`Player.unit_id`, in `ListOccupancy` and in player events.

An adopted unit keeps its adoption while DCS holds the unit, in the same DCS process,
mission load and campaign. The unit's `OBJECT_GONE` ends it: the unit shows `alive`
false if it died, else `left` `UNIT_LEFT_MISSING` or `UNIT_LEFT_REMOVED`. The group's
adoption ends when its last unit's does. A new DCS process, mission load or campaign
ends every adoption. A watcher gets the last state, then a `Removal` with cause
`REMOVAL_CAUSE_ADOPTION_ENDED`. A unit's ID never comes back. A group's ID does: when a
player takes another unit of the same DCS group in the same DCS process, mission load
and campaign, the group is adopted again under its old ID, and a watcher gets it as a
new upsert. That DCS keeps a group's ID across a respawn is UNVERIFIED. After a sidecar
restart, an effect naming an adopted unit or group gives `ENTITY_NOT_FOUND` until the
sidecar has read the agent's object records back.

A controller can send an adopted unit or group effects, give an adopted group marks,
drawings and menu items, and name an adopted unit or group as an attack order's target
while its adoption lasts; the order waits once the adoption has ended. A group's marks,
drawings and menu items stay stored when its adoption ends because its units left DCS,
and come back with the group if it is adopted again. The sidecar does not send them to
DCS again then: it counts DCS as still holding them. Whether DCS still shows them to
the new occupant is UNVERIFIED. They are removed from the store when the DCS process,
the mission load or the campaign changes.

A call that names an adopted unit or group as the entity it changes fails with
`FAILED_PRECONDITION` and `UNMANAGED_ENTITY`, whether its adoption has ended or not:
`PutGroup`, `SetOrder`, `SetOptions`, `Materialize`, `Dematerialize`, `RemoveEntity`,
`ResolveMember`, `SetLostPolicy` and `Capture`. The check comes before the request's
other fields. An ID the store does not hold gives `ENTITY_NOT_FOUND`. Other unmanaged
objects have no `EntityId`, and the World service does not list them.

**Desired state and the reconciler.** A set-state call writes desired state to the
store and returns. It does not wait for DCS and it succeeds while DCS is absent. The
sidecar's reconciler then sends DCS what it needs to match the store. It corrects drift
(a group that should exist and does not, an order DCS has not been given). It never
undoes a fact (a death, a kill, a captured airbase, stock DCS used).

**Revisions.** Every change to a campaign's store moves its store revision. The World
service stamps every snapshot and change with it. Each group, static, mark, drawing and
menu item also has a `spec_revision`, and each group an `order_revision`. Beside them
the World service reports `applied_spec_revision` and `applied_order_revision`: what DCS
has confirmed. A controller knows DCS holds its change when the applied revision
reaches the one its call returned. A group or static that DCS refused shows the error
in `last_error`.

**Lifecycle.** A managed group or static is `VIRTUAL`, `MATERIALIZING`, `LIVE`,
`DEMATERIALIZING`, `DEAD`, `LOST` or `UNSPAWNABLE` (DCS refused the spawn; it is not
tried again until the spec changes). `DEAD` is final. `LOST` means DCS no
longer holds it and no death explains why. [spec/world.md](../spec/world.md),
"Lifecycle", has every transition.

**Authority.** Each managed group and static is simulated by DCS (materialized) or by
the campaign (virtual). Only the controller moves it, with `Materialize` and
`Dematerialize`; a `GroupSpec` with `virtual` set starts it virtual. A dematerialize
captures each unit's position, heading and life in the frame that destroys it; a
materialize spawns from the stored state. The sidecar holds no rule on when to move:
that policy is the controller's.

**Mission generations and agent boots.** The mission generation counts mission loads
in one DCS process. The agent boot names one DCS process. A `Stamp` carries both;
together they name one mission run. `frame` and `model_time` order stamps only within
one run. `agent_boot` is opaque: compare it for equality only. A stamp whose
`agent_boot` is 0 is never the same run as another stamp. After a reload or a DCS
restart, the reconciler spawns again every live group once the campaign's mission runs,
and every order is sent again.

`Stamp.wall` is an estimate. The sidecar measures its offset from DCS real time again
at each live `FRAME` (one not replayed), so `wall` can go backward from one stamp to
the next
([spec/records.md](../spec/records.md), "Stamps"). Order events by `sequence`, and
stamps within one run by `frame`.

**Facts that hold a member out.** DCS can lose a unit with no death event. The unit's
`left` then reads `UNIT_LEFT_MISSING` (cause unknown, may be dead) or
`UNIT_LEFT_REMOVED` (the read showed a removal). The member is not spawned again by a
reload, a restart or a restore, because its death report may have been lost. The
controller releases it with `ResolveMember` (`DEAD` or `RESTORE`) or removes the group.
A group whose every remaining member is held is `LOST`.

**Positions.** Every `Position` names its theater (map): `north` is DCS `x`, `east` is
DCS `z`, `alt` is meters above sea level (DCS `y`). A campaign has one theater, its
mission file's `theatre`, and a position on another theater is `INVALID_FIELD`. While the
campaign's mission does not run, no entity materializes. A live entity stays live until
the generation changes, then follows Lifecycle: `VIRTUAL` when the new generation is not
the campaign's mission, `MATERIALIZING` when it is ([spec/world.md](../spec/world.md),
"Positions and theaters").

## Sessions, roles and the lease

Call `SessionService.Hello` first with the schema version you built against. It returns
the server's version and schema, your role, and capabilities: whether raw Lua is on,
whether the sidecar persists campaigns, and the shortest position period it serves.

Roles come from tokens. A loopback listener with no tokens file gives every caller
`admin`. With tokens, send `authorization: Bearer <token>` as gRPC metadata.

| Role | May call |
|---|---|
| `observer` | Every call that changes nothing |
| `controller` | The above, the lease calls, and every changing call except the admin ones |
| `admin` | The above, `EvalLua`, `RegisterLua`, `RemoveLua`, `DeleteCampaign`, `ErasePlayer`, and every Moderation call |

[spec/errors.md](../spec/errors.md), "Roles", has the full list.

One controller at a time holds the lease. Any number of observers connect without one.
`AcquireLease` returns a `Lease` (an epoch and a lease ID) and a TTL, 30 s by default.
Renew it with `RenewLease` at a third of the TTL. A lease not renewed in time is free;
the next `AcquireLease` takes it under a new epoch. A call with an older epoch fails
with `LEASE_LOST`; one with the current epoch and another ID fails with
`NOT_CONTROLLER`. While another controller holds the lease, `AcquireLease` fails with
`LEASE_HELD`.

Every changing call carries the lease and an idempotency key. Most carry them in a
`Write`, with a campaign ID. Campaign 0 means the active campaign, or none when no
campaign is active. The CampaignService calls carry `lease` and `idempotency` as their
own fields, and name their campaign themselves. `RenewLease` and `ReleaseLease` carry
only the lease; `AcquireLease` carries a client name.

## Idempotency

Every changing call except the lease calls carries an idempotency key. An empty key is
`INVALID_FIELD`. Make each key unique to one change, and send the same key when you
send that change again.

- A repeat with the same key and the same request returns the first call's response and
  does nothing else. The lease is left out of the comparison, so a repeat under a new
  lease still matches.
- A repeat with the same key and a different request fails with
  `IDEMPOTENCY_MISMATCH`.
- A key is remembered for `idempotency_keep_h` hours, 24 by default, on the whole
  server: a repeat after the active campaign changed still finds the first call.
- A call that failed is not remembered. Send it again with the same key once the cause
  is fixed.
- Write each key to durable storage before you send the call, or derive it from your
  own durable ID for the change. Then a controller that restarts resends with the same
  key.
- `GetOutcome` reads a remembered call by its key: the campaign it acted on, and for an
  effect or a query its outcome and value. An unknown or expired key is
  `OUTCOME_NOT_FOUND`.

## Three kinds of call

| Kind | Calls | Returns | Sent to DCS |
|---|---|---|---|
| Set-state | `Put*`, `SetOrder`, `SetOptions`, `Materialize`, `Dematerialize`, `RemoveEntity`, `SetAirbaseOwner`, `SetWarehouseStock`, marks, drawings, menu items | when the desired state is stored, with revisions | by the reconciler, again until DCS matches |
| Effect | `DoEffect`, `AdjustWarehouseStock`, messages, sounds, chat, `RemovePlayerMark`, moderation, `InvokeLua`, `EvalLua` | when the agent answers, with a `CommandResult` and any value | at most once, never again |
| Query | `Capture` | when the agent answers, with the entity | again under a new sequence number if the answer was lost |

An effect or a query that gets no answer within `result_wait_s` (10 s by default)
returns the outcome `PENDING`. Read the final outcome later with `GetOutcome` and the
same key, or send the same call again with the same key.

`CommandResult.outcome` says what happened in DCS:

| Outcome | Meaning |
|---|---|
| `APPLIED` | DCS is in the commanded state |
| `REFUSED` | It reached DCS and failed; `message` says why |
| `REJECTED` | The agent did not try it |
| `UNKNOWN` | The agent may have taken it; the result is lost |
| `NOT_SENT` | It did not happen |
| `PENDING` | Not answered yet |

Every outcome, `PENDING`, `REFUSED`, `REJECTED`, `UNKNOWN` and `NOT_SENT` included,
comes in a successful response. `code` carries the agent's own result code beside the
outcome, so a program can tell `WRONG_GENERATION` from `RAW_LUA_OFF` without reading the
message.

## Errors and retries

Every failed call returns a gRPC status with one `ErrorDetail`: a `reason`, a message,
and the entity or field it is about. Match on `reason`; the message text can change.
[spec/errors.md](../spec/errors.md), "Public API", lists every reason, its gRPC code and
when it comes.

| Reason | What to do |
|---|---|
| `INVALID_FIELD`, `UNMANAGED_ENTITY`, `CONFIRMATION_REQUIRED`, `CAMPAIGN_EXISTS` | Fix the request. Do not retry it as is. |
| `IDEMPOTENCY_MISMATCH` | The key was used for another change. Use a new key. |
| `TOKEN_REQUIRED`, `ROLE_REQUIRED` | Send a valid token with a role that allows the call. Do not retry as is. |
| none (`UNSPECIFIED`), gRPC `FAILED_PRECONDITION` | Read `field` and the message. [spec/errors.md](../spec/errors.md) lists each case, such as a play copy that does not build. |
| `ENTITY_NOT_FOUND` and the other `*_NOT_FOUND` | The thing does not exist, or was removed and purged. A `NOT_FOUND` from `RemoveEntity` means done. |
| `LEASE_LOST`, `NOT_CONTROLLER` | Take the lease again, then send the call again with the same key. |
| `LEASE_HELD` | Another controller is running. Wait, or stop. |
| `NO_ACTIVE_CAMPAIGN`, `CAMPAIGN_NOT_ACTIVE` | Activate the campaign, or name the active one. |
| `CAMPAIGN_READ_ONLY` | The campaign is finished. |
| `MISSION_NOT_LOADED` | `DoEffect`, `Capture`, `Materialize`, `InvokeLua` or `EvalLua` while the campaign's mission does not run: a load is owed or has not begun, or someone loaded another mission. The sidecar sends nothing to DCS. Every other call is stored and takes effect once the campaign's mission runs. Read the reasons in `GetServerStatus`. With `load_owed`, wait for the load. With `load_failed`, fix the cause the status names, then call `Reload`. With `other_mission`, call `Reload`. |
| `MISSION_FILE_NOT_FOUND`, `MISSION_FILE_REJECTED`, `MISSION_FILE_IN_USE` | `CreateCampaign` named a file the mission folder lacks, a file that fails a check (`field` `mission_file`; the message names the check), or a file another unfinished campaign names; `MISSION_FILE_REJECTED` also comes from `ActivateCampaign` on a campaign that names no mission file (made by an older sidecar). Ask the operator, or name another file. |
| `QUEUE_FULL` | The command queue to DCS is full. Back off, then send again with the same key. |
| `DCS_NOT_READY` | No DCS is attached, it is loading, or it is hung. Wait for a healthy `GetServerStatus`, then send again. |
| `CONSUMER_TOO_SLOW` | Your stream fell behind and ended. Open it again from your last revision or sequence number. |
| `REVISION_EXPIRED` | The store no longer keeps changes since your revision. List again, then watch. |
| `SEQUENCE_EXPIRED` | The event history no longer holds your sequence number. Read from the oldest kept, and mark the span as incomplete. |
| `UNAVAILABLE` with no reason | The server is stopping. Connect again and resume from your last revision or sequence number. |
| `SPACE_LOW`, `DCS_IDS_FULL` | The server is short of disk space or of DCS mark IDs. Tell the operator. |
| `FILES_FULL` | The campaign holds 64 mission files or 64 MiB of them. Remove a file with `SetMissionFile` and an empty `path` before adding another. |
| `RAW_LUA_OFF` | The operator has Lua off. No call turns it on. |
| `UNVERIFIED`, or none with gRPC `UNIMPLEMENTED` | The call or path is not verified on DCS, or not built. `field` names it. |
| `INTERNAL` | A fault in the sidecar, or a campaign that has used every entity ID. Report it. |

No layer retries what the layer below refused, and no layer turns a failure into a
success. A retry is always the client's, and always with the same idempotency key.

## Services

Each service is one file in [proto/nanoprobe/v1alpha1/](../proto/nanoprobe/v1alpha1/).

### SessionService (`session.proto`)

| Call | Purpose |
|---|---|
| `Hello` | Versions, capabilities and your role |
| `AcquireLease`, `RenewLease`, `ReleaseLease` | The controller lease |

### CampaignService (`campaign.proto`)

| Call | Purpose |
|---|---|
| `CreateCampaign` | Make a campaign on a mission file (`mission_file`, a file name in the operator's mission folder), with its clock; optionally activate it |
| `ListCampaigns`, `GetCampaign` | Read campaigns |
| `ActivateCampaign` | Build the campaign's play copy, load it and restore the campaign; suspends the active one |
| `SuspendCampaign` | Capture, checkpoint and close; DCS keeps running unmanaged |
| `FinishCampaign` | Suspend, then make the store read-only with an outcome |
| `ExportCampaign` | The store as line-per-record text |
| `DeleteCampaign` | Delete one that is not active; needs `confirm_name` |
| `BackupCampaign`, `ListCampaignBackups` | Take and list backups. Restoring is offline (operator guide) |

`Campaign.clock` is the campaign's date and time. For the active campaign it is the date
and start time its running mission was written with, plus the model time since. For any
other campaign, and for the active one while its mission does not run, it is the clock
its record holds. The record takes the clock at creation, at each checkpoint, at each
play copy build (activation, `Reload`, the load at a DCS start), at suspend, at finish,
at the start of another mission and at sidecar stop. The clock follows DCS's model time,
counted from each new generation of the campaign's mission. When an administrator
restarts the running mission in DCS, it starts at the play copy's start, earlier than the
clock reached. The sidecar reports that in a `CLOCK_REWOUND` mission event and a status
reason (`clock_rewound`), and the next load carries the clock as it is then, counted from
the restarted generation; the time the restart set back is not recovered. A mission an
administrator starts in DCS with another start than the running play copy's, such as the
operator's own file, is another mission (`other_mission`), even with the campaign's file
name; a load the sidecar sends is the campaign's mission whatever its start. The
operator's own file less than one second from the play copy's start, or a generation
whose start the agent cannot read, reads as a restart of the play copy. A load's build records the clock reached and writes it into the copy as
its start, or `NextMission.start` when it is set. Until the load's generation begins, and
while another mission or none runs after a failed load, the clock is the
record's and does not advance; a write retried under `copy_held` keeps the build's start.
A start you set with `UpdateMission` (`NextMission.start`) stays set
until a generation of the load that uses it begins; a load that does not begin a
generation leaves it set for the next load. A generation of another mission is reported
as an `OTHER_MISSION` mission event and the status reason `other_mission` (the
reasons are in `ServerStatus.campaign_mission`); the boot mission
while its start load is owed reports only `load_owed`. With no clock
given at creation, the clock is the file's date and start time. The weather of the
running mission cannot be read.

`CreateCampaign` reads the file and checks it. It fails with `INVALID_FIELD`,
`MISSION_FILE_NOT_FOUND`, `MISSION_FILE_REJECTED` or `MISSION_FILE_IN_USE`, all on the
field `mission_file`, and creates nothing. An activation, a `CreateCampaign` that
activates, or a `Reload` fails with `FAILED_PRECONDITION` when the play copy does not
build (with `[missions] dir` or `dcs_dir` empty it does not), and changes nothing before
the capture. An activation, or a `CreateCampaign` that activates, also fails with it while
a load the sidecar sent awaits its generation (in flight, or applied with its generation
not yet begun); an owed load not yet sent does not refuse it. A play copy that builds but cannot be written for a reason
other than a refused rename (disk full, permission) fails the same way, after the groups
are captured. A build that an `UpdateMission` sent during a `Reload`'s capture makes fail
is refused after the groups are captured. A refused rename means something holds that
copy (DCS holds the one it runs): the sidecar writes the other one. When both are refused, the call still succeeds, and the status reports `copy_held`
with the operating system's error in `copy_error` until the write lands. A file that later fails a check or
cannot be read refuses nothing: the load uses the last good copy of the file, and the
status reports `file_rejected`. An operator's file that drops a name a stored mission
setting needs, such as an airport for `dynamic_spawn`, fails the check the same way. An
`UpdateMission` that names something neither the file nor the last good copy holds fails
with `INVALID_FIELD` on `mission` and stores nothing. One the file lacks but the last
good copy holds is stored; the next load uses the last good copy and reports
`file_rejected`.

### CommandsService (`commands.proto`)

| Call | Purpose |
|---|---|
| `PutGroup` | Create a group (ID 0) or replace its spec; optional first order |
| `PutGroupFromTemplate` | Create a ground group from a Mission Editor group template |
| `PutFromStaticTemplate` | Create every vehicle group and static of a Mission Editor static template, in one commit |
| `PutStatic` | Create or revise a static |
| `SetOrder` | Give a group a route, attack, hold or orbit order |
| `SetOptions` | Set a group's controller options by DCS option ID |
| `Materialize`, `Dematerialize` | Move groups and statics between DCS and the campaign |
| `RemoveEntity` | Remove a managed group, static, mark, drawing or menu item for good |
| `ResolveMember` | Release a held member: `DEAD` or `RESTORE` |
| `SetLostPolicy` | What to do with a `LOST` group: report, respawn or mark dead; per group or the campaign default |
| `SetAirbaseOwner`, `SetWarehouseStock` | Desired owner and stock of an airbase |
| `AdjustWarehouseStock` | Add to or take from stock now; an effect |
| `Capture` | Read an entity's full state from DCS; a query |
| `DoEffect` | Damage, sound, picture, picture stop, radio broadcast and its stop, or `ClearDebris`. Explosion, smoke, flare and illumination are in the schema and not built: they fail with `UNIMPLEMENTED` |
| `SetSampleRates` | Ask for other sampling periods, within the agent's budget |
| `GetOutcome` | The outcome of an earlier call, by its idempotency key |

An order is stored as an intent. The sidecar compiles what remains of it into a DCS
task whenever DCS must be told again, so a convoy restored after a restart drives on to
its destination. An attack order on a target that is not bound in DCS is kept and sent
when the target binds.

A route has one speed and one road flag. Every `Waypoint` gives the same `speed` and
`on_road`; a route whose waypoints differ fails with `INVALID_FIELD` on the first
waypoint that differs. To change speed partway, send a new `SetOrder` when the group
reaches the waypoint (`ROUTE_EVENT_KIND_WAYPOINT_REACHED`). A non-empty waypoint
`extra` is not built and fails with `INVALID_FIELD`. Only `north` and `east` of a
waypoint reach DCS: `alt` is not sent, for aircraft too, so an aircraft flies a route
at the altitude DCS picks (UNVERIFIED).

Other parts of an order or a spec are not built either, and fail with `INVALID_FIELD`:

- an `OrbitOrder` with a `radius` other than 0 (field `order.orbit.radius`);
- a `PutGroup` replacement that does not name exactly the group's units by ID, or
  that changes the group's category or country (field `spec.units` or `spec`), or its
  `virtual` (field `spec.virtual`: use `Materialize` and `Dematerialize`), or that
  gives a unit a `position` (field `spec.units[i].position`: a replacement keeps each
  unit where DCS has it);
- a `PutStatic` revision that changes the static's country (field `spec.country`).

**Coalitions.** A `GroupSpec` or `StaticSpec` names a country, not a coalition. DCS
takes the coalition from the country, and the mission says which coalition holds each
country (PRIOR, [ADR 0028](adr/0028-coalitions-from-objects-and-countries.md)). To place
a neutral object, give it a country that the campaign's mission file lists under the
neutral coalition, or set the side of a country with `UpdateMission` (`coalitions`),
which takes effect at the next load. The World service shows the coalition the mission
gives the country.

`ClearDebris` removes wrecks, craters and debris in a volume. A `Column` is a square on
the map that clears at every height and needs no terrain height. A `Sphere` and a
`Box` take altitudes above sea level. The edge is not exact: wrecks just outside a small
volume can go too, and a wreck that is still burning stays (LIVE,
[clear-debris](results/2026-11-16-clear-debris.md),
[column](results/2026-11-18-clear-debris-column.md)). A `WholeMap` is sent as several
boxes; that it covers every theater is UNVERIFIED.

### WorldService (`world.proto`)

| Call | Purpose |
|---|---|
| `ListWorld` | A snapshot at one revision, streamed |
| `WatchWorld` | Changes after a revision: upserts, position batches and removals |
| `QueryArea` | Entities within a radius of a point, virtual ones included |

`WatchWorld` needs the active campaign. `ListWorld` and `QueryArea` also read a
suspended or finished campaign by its ID
([spec/persistence.md](../spec/persistence.md), "Reading a campaign that is not open").
With campaign 0 and no active campaign, they fail with `NO_ACTIVE_CAMPAIGN`. A
`WorldFilter` narrows by campaign,
coalition, kind, area, managed only, and markup group. Units are listed inside their
groups. Adopted groups, the ones players occupy, are listed unless `managed_only` is set
("The model", "Adopted entities"). A watch that names campaign 0 follows the campaign active when it starts and
ends with `CAMPAIGN_NOT_ACTIVE` when another becomes active.

### EventsService (`events.proto`)

| Call | Purpose |
|---|---|
| `SubscribeEvents` | Events after a sequence number, then live |
| `ReadEvents` | A page of history |

Events are numbered per campaign, one more per event. While no campaign is active,
events go to the server log, which has its own numbers; set `server_log` to read it.
Every field of an event but `sequence` and `stamp` is optional, because DCS does not
always send the same fields for one event type. For `PLAYER_LEAVE_UNIT`, `LAND`,
`TAKEOFF`, `CRASH`, `DEAD` and `UNIT_LOST`, `initiator_state` and `target_state` give
the last state of a unit the store holds ("What the sidecar adds to DCS's events").

### MissionService (`mission.proto`)

| Call | Purpose |
|---|---|
| `GetServerStatus` | Health verdict, sim state, loaded mission, the active campaign's mission reasons, achieved sampling periods, overhead, queues, store size, backups, DCS IDs left |
| `UpdateMission`, `GetMission` | Set, with a field mask, or read the campaign mission's parameters for the next load (`NextMission`): start time, typed weather, briefing text, briefing images, airports with dynamic spawn, forced options and coalitions |
| `SetMissionFile`, `ListMissionFiles` | Images and sounds the campaign packs into its missions: briefing images, sounds for `DoEffect` `sound`, pictures, broadcasts and the mission file's triggers, and kneeboard pages |
| `Reload` | Build the campaign's play copy from the operator's file and the stored parameters, and load it; the campaign is restored after the load. It also brings the campaign's mission back after someone else loaded another mission |

### PlayersService (`players.proto`)

| Call | Purpose |
|---|---|
| `ListPlayers`, `ListOccupancy` | Players, and who sat in which unit when |
| `SendMessage`, `SendChat` | Messages to an audience. `SendChat` also reaches one connected player by ucid |
| `PutMark`, `PutDrawing` | F10 map marks and typed drawings |
| `PutMenuItem` | F10 radio menu items; selecting a command gives a `MenuEvent` |
| `PutMarkupGroup`, `RemoveMarkupGroup`, `ReplaceMarkupGroup`, `ListMarkupGroups` | Markup groups |
| `RemovePlayerMark` | Remove a mark the platform does not hold, such as a player's; an effect |
| `PlaySound` | Not built: fails with `UNIMPLEMENTED`. Play a sound with `DoEffect` `sound` |
| `ErasePlayer` | Not built: fails with `UNIMPLEMENTED`. It would erase one player's records, or move them to a new ucid; admin |

A player is named by the `ucid` DCS gives the client. It stays the same across
sessions, names, campaigns and servers (DCS ties it to the player's account; not checked by a live test here), so a controller that keeps records by ucid keeps
them across all of them. Treat a ucid as you treat an account name. A request that
names a player (`Kick`, `Ban`, `Unban`, `MovePlayer`, `SendChat`, and the `ucid` of an
`EventFilter` or a `ListOccupancy` call) takes it, and every event, `ListPlayers`,
`ListOccupancy` and `ListBans` return it. The sidecar's logs, metrics and diagnostics
bundles never carry one.

A `PlayerEvent` of kind `ENTER_UNIT` or `LEAVE_UNIT` names the unit and the `seat`,
from 0 for the first crew station. A player's aircraft that the platform does not
manage is adopted when the sidecar reads its row, about a second after DCS makes it,
so its `BIRTH` and the first `ENTER_UNIT` can carry no `unit_id` (LIVE,
[docs/results/2026-12-01-players-in-the-world.md](results/2026-12-01-players-in-the-world.md));
`Player.unit_id` and the World service name it once it is adopted. A move to another crew station of the same
aircraft is a `LEAVE_UNIT` of the old seat, then an `ENTER_UNIT` of the new seat, both
with the same `unit_id`. The agent reports seat N - 1 for a slot ID that ends in `_N`
(PRIOR: a multi-crew seat's slot ID is the pilot slot's ID with `_N` appended;
[spec/records.md](../spec/records.md), "Layout: PLAYER"). The sidecar reads the same
suffix when the record carries no seat. A seat change on a running server is
UNVERIFIED.

`SendChat` with a `ucid` sends to that player's connection, so it reaches a
connected player who holds no slot. `SendMessage` reaches everyone, a coalition, or
the players in a group or unit; menu items and marks reach no finer than a group. So
`SendChat` is the call for one player before they take a slot. That the client shows
such a chat line is UNVERIFIED. A ucid the server has not seen fails with
`NOT_FOUND`, and a player who is not connected with `FAILED_PRECONDITION`, both with
reason `PLAYER_NOT_FOUND`.

### ModerationService (`moderation.proto`), admin only

`Kick`, `Ban`, `Unban`, `ListBans` and `MovePlayer`. `MovePlayer` returns the outcome
`REFUSED` for some slots: one the mission does not list, one of the other coalition, one
another player holds, and a crew seat ([spec/commands.md](../spec/commands.md), "Slot
moves").

### ExtensionService (`extension.proto`)

| Call | Purpose |
|---|---|
| `RegisterSchema` | Not built: fails with `UNIMPLEMENTED`. It would declare your own event type or component, with a schema version |
| `PublishEvent` | Not built: fails with `UNIMPLEMENTED`. It would write your own event into the event log |
| `PutData`, `GetData` | Not built: fail with `UNIMPLEMENTED`. They would keep your own data in the campaign store |
| `RegisterLua`, `RemoveLua`, `ListLua`, `InvokeLua` | Named Lua chunks installed at every mission start; admin to register |
| `EvalLua` | Run Lua once in the server state; admin |

Lua calls need `[lua] raw = true` in the agent's settings on the server; otherwise they
fail with `RAW_LUA_OFF`. No API call can turn it on.

Until `PutData` and `GetData` are built, keep data about one group in its
`components`: `PutGroup` stores them with the group, and the World service returns them
on the `Group`. Keep data about the campaign as a whole in the controller's own storage.

## World: list, then watch

Read the world with `ListWorld`, then `WatchWorld` from the revision the list returned
(`ListWorldResponse.revision`, the same in every message of one list). A watch sends
`WorldChange` messages:

- `upsert`: an entity appeared or changed anything but a position;
- `positions`: a columnar batch of unit positions with the stamp they were sampled at;
- `removal`: an entity you held was removed, after an upsert of its last state, with
  the cause `CONTROLLER`, `EXPIRED` or `EVICTED`;
- `removed_id`: an entity you held left the store before your watch read its removal.

Revisions are per campaign. Watch with the `campaign_id` the list returned, and store
it with the revision. After `CAMPAIGN_NOT_ACTIVE`, list the new active campaign again.

`rate` and `min_period` ask for faster or slower positions. A period under the
server's cap is served at the cap, which is not an error. Keep the last revision you
processed; on `CONSUMER_TOO_SLOW` or a dropped connection, watch again from it. On
`REVISION_EXPIRED`, list again. The sidecar keeps the changes a watch resumes from in
memory, so after a sidecar restart a watch from an earlier revision gets
`REVISION_EXPIRED`; the entities and their IDs are as they were.

A dead group expires and leaves the API `dead_keep_h` after it died, 24 hours by
default. A dead static stays as a ruin until the controller removes it.

## Events: sequence numbers and gaps

Subscribe with `after_sequence` set to the last sequence you processed, or 0 for the
oldest kept, or `live_only` for the newest. Sequence numbers are per campaign. Store the
sequence of each event you handle with its `campaign_id`. On reconnect, subscribe to
that campaign after it.

A resume with `after_sequence` returns only events with a higher sequence number, in
order, and every kept one of them that passes the filter. The server gives each number
to one event only, and never again. With the store on (`[store] enabled`, the default)
that holds across sidecar restarts. With the store off, the history is in memory and
starts again at each sidecar start. So a resume after the last sequence you processed,
in the same history, never repeats an event
([spec/persistence.md](../spec/persistence.md), "Event history"). When events after
`after_sequence` are no longer all kept, the call fails with `SEQUENCE_EXPIRED`.

With the store off, a sidecar restart loses every campaign. A stored campaign ID then
fails with `CAMPAIGN_NOT_FOUND`: start a new campaign. The server log starts again at
1, so read it from 0 after a restart. A resume with an `after_sequence` past the
newest event fails with `INVALID_FIELD` on `after_sequence`. Once the new server log
has passed your stored sequence, nothing tells you it started again: a controller
that reads the server log with the store off notices a sidecar restart itself, for
example when its connection drops.

A `Gap` event says events in a span of time were lost; `lost` counts them. Before the
sidecar has read a live `FRAME`, its `from.wall` and `to.wall` are unset. Mark what
overlaps the span as incomplete, and read the world again for what matters. The
agent's dropped events also force a full enumeration in DCS, so the world catches up on
its own. A `LifecycleEvent` reports a sim state change, including `SIM_STATE_HUNG` when
the health verdict enters `hung`. Gap and lifecycle events pass every filter.

Some events do not always carry the data you expect, depending on how they were
caused. Code for missing fields.

## Markup groups and drawings

A mark or a drawing may carry a label and belong to a markup group
([spec/world.md](../spec/world.md), "Labels and markup groups").

- **Labels.** 1 to 128 bytes, unique among the campaign's live marks and drawings. A
  put with ID 0 and a label an item of the same kind holds changes that item (an
  upsert). A put always sets the label it carries, and an empty label clears it, so
  send the label on every put. A label that another item holds fails with gRPC
  `ALREADY_EXISTS`, reason `INVALID_FIELD`, field `label`: an item of the other kind,
  an item in another markup group, or another item when the put names an ID.
- **Markup groups.** A name with `visible`, an optional `expire_after_s` and an optional
  `cap`. A name is 1 to 64 bytes with no control character. A put always sets the markup
  group it carries; an empty one takes the item out of its group. A put of an item that
  names a markup group the campaign lacks makes it, visible. `PutMarkupGroup` sets every
  field as given: a call that leaves out `visible` hides the group. Send `visible: true`
  whenever you set a cap or an expiry. Hiding a markup group removes its items from DCS
  and keeps them in the store; showing it adds them again.
- **Replace.** `ReplaceMarkupGroup` makes a markup group hold exactly the items given,
  by label, in one write. Every item needs a label, unique in the call and held by no
  item of another markup group. Items whose spec is unchanged keep their revision and
  DCS ID. Use it to redraw a layer each tick.
- **Expiry and cap.** An item expires after `expire_after_s` of campaign model time;
  paused time does not count. A put of one item over the cap removes the markup
  group's oldest items. A `ReplaceMarkupGroup` with more items than the cap fails with
  `INVALID_ARGUMENT` and changes nothing.
- **DCS IDs.** DCS ignores an add under a removed mark ID until the next mission load
  (LIVE, [results](results/2026-11-25-drawing-layers.md)). So the platform picks every
  ID and never reuses one within a DCS process. Every new item, change of geometry,
  show of a hidden markup group, and re-add after a mission load or a sidecar restart
  takes a new ID.
  A change of only a drawing's colors, line type, font size or text uses none, so
  change items in place. Only a new DCS process frees IDs. A put fails with
  `DCS_IDS_FULL` when the pool cannot cover its adds. `GetServerStatus` reports
  `dcs_ids_left`, and sets `dcs_ids_low` when under 1 % are left.

A drawing is a `DrawingShape`: a theater, a style, a text, and one kind with its
geometry. The kinds are `Line`, `Polygon`, `Arrow`, `TextBox`, `Quad`, `Freeform`,
`Circle`, `Rectangle`, `Oval` and `RoundedRectangle`. Headings are radians clockwise
from north. The sidecar lowers each kind to one DCS call; no caller-made argument
reaches DCS. Use `typed_shape` in `PutDrawing`; the `shape` and `args` fields are
deprecated. [spec/world.md](../spec/world.md), "Drawings", has each kind's limits and
what a client draws (LIVE on DCS 2.9.31.29434).

## Templates and presets

A call that names a file may name one only in a folder the operator lists in
`[missions] template_dirs`. The sidecar reads that file once, at the call, and stores
the result. The campaign's own mission is not one of them: it is a file in
`[missions] dir`, named by `CreateCampaign`, and the sidecar never changes it.
[campaign-missions.md](campaign-missions.md) explains each kind:

- **The campaign's mission.** A `.miz` the operator saves in the Mission Editor. Each
  load builds a play copy from the file as read just before, with only the values the
  campaign sets changed: the date, start time, weather, briefing text and images, the
  campaign's files, the dynamic-spawn and hot-start settings of the airports the
  controller names, forced options and coalitions. The operator's edits to everything
  else take effect at the next load. Units placed in the file stay unmanaged.
- **Group templates.** `PutGroupFromTemplate` makes a ground group from one entry of a
  `templates.lua` file, at an anchor and heading.
- **Static templates.** `PutFromStaticTemplate` makes every vehicle group and static of
  an `.stm` file, in one store commit or not at all.
- **Payload presets.** A unit's `payload_preset` in `PutGroup` gives an aircraft the
  pylons of a Mission Editor preset file in the data form. A preset file with Lua code
  is refused.

## What the sidecar adds to DCS's events

DCS gives a script raw events and object handles. The sidecar adds these
([spec/world.md](../spec/world.md), "Events and the store" and "Players"):

- **Kill attribution.** DCS sends a weapon kill's `KILL` with the late death event, which
  can come long after the object stopped existing (LIVE,
  [results](results/2026-11-16-clear-debris.md)). By then the victim and maybe the
  killer have left the agent's table. The sidecar keeps, per mission generation, a
  memory of the rows that left. It resolves the late event's objects from it, names the
  players who were in them in `initiator_players` and `target_players`, and sets
  `dated_time` from the victim's BDA event, else from when its row left. DCS's own time
  stays in `extra.time`.
- **Launch attribution.** At each shot the sidecar maps the weapon to the shooter's
  players. A `HIT` or `KILL` naming that weapon carries them in `launch_players` with
  `launch_rule` `LAUNCH_RULE_WEAPON`. A gun hit names no weapon; it, and a weapon never
  seen shot, fall back to the initiator's players before it left, with
  `LAUNCH_RULE_INITIATOR`. `initiator_players` is never rewritten. That `SHOT` and
  `KILL` carry the same weapon object ID is UNVERIFIED.
- **Player ucids.** Every event is stamped with the ucids of the players in its
  initiator and target. The ucid is the one DCS gives; the API adds nothing to it.
  Logs, metrics and bundles never carry one.
- **Last known state.** For `PLAYER_LEAVE_UNIT`, `LAND`, `TAKEOFF`, `CRASH`, `DEAD` and
  `UNIT_LOST` of a unit the store holds, managed or adopted, `initiator_state` and
  `target_state` carry a `UnitSnapshot`: the last sampled position with its stamp, the
  speed, and the flight state with its stamp. The sidecar fills them from its store with
  no DCS call, so each part may be a sidecar step newer than the event; read the stamps.
  DCS removes a player's aircraft when the player leaves it, so this is the last the
  platform knows of it. The platform gives no verdict on how a flight ended.
- **Seat occupancy.** `ListOccupancy` and `PlayerEvent` say who sat in which unit and
  seat, and when.
- **Route progress.** `RouteEvent` reports `ROUTE_EVENT_KIND_WAYPOINT_REACHED` per
  waypoint and `ROUTE_EVENT_KIND_ROUTE_COMPLETE` once per route, worked out from
  position samples.
- **Loadouts.** `LoadoutEvent` gives the ammunition of a unit players occupy, read at
  its birth and at takeoff, by weapon type.
- **Menu attribution.** A `MenuEvent` names the player who chose the item, or the
  players who could have.
- **Mark ownership.** A mark event's `platform_mark` says whether the mark is one of
  the platform's own, so a controller can tell them from a player's.
- **Sequence numbers and gaps.** Events are numbered and stored, and a `Gap` event
  marks a span where events were lost.

## Freshness

The agent aims to take at most 0.3 % of real time on the simulation thread by default
(`[budget] overhead_share`). Its reads get at most 250 µs of one frame. Commands have
their own budget, 2 ms a frame (`commanded_ms`). At 2,000 objects under Wine, about
0.2 % of frames went over 250 µs, the worst at 3.4 ms (LIVE,
[s11](results/2026-11-14-s11-budget-and-baseline.md)). The agent reads what the budget
allows. Each value has a target
period (`[sampling]` in `agent.toml`, or `SetSampleRates`):

| Value | For | When it is read | How old it can be |
|---|---|---|---|
| Position | every unit, and cargo statics | every second | 1 s. A unit that has not moved 0.5 m in three reads is read every 5 s, so it is seen up to 5 s late once when it starts to move. |
| Position | statics that cannot move | when first seen, and at each full enumeration (60 s) | does not change |
| Life | every unit and static | when first seen; after a hit event names it; in a slow sweep every 60 s; at a capture | about 1 s after a weapon hit. Damage that sends no event shows at the next slow sweep. |
| Life | units players occupy | every 5 s | 5 s |
| Ammunition | units players occupy | when the player takes the slot, and at takeoff | not updated in between |
| Ammunition | AI units | never | unknown |
| Fuel | any unit | never | not tracked |
| Owner and stock | every airbase | every 60 s | 60 s |
| Which objects exist | every group and static | births and deaths as they happen; a full enumeration every 60 s | see "DCS behavior" |

These are targets. When the budget cannot meet them, rates fall in a fixed order:
warehouses first, then life, then positions. Positions a controller subscribed to fall
last. `GetServerStatus.achieved` reports the period each tier achieved. The position of
cargo an aircraft carries is UNVERIFIED.

## DCS behavior to code for

These hold on DCS 2.9.31.29434. Each item links its results, or the spec section that
cites them.

- **Deaths.** A killed ground unit or static is reported dead at once, from a read. DCS
  sends a ground unit's own death event when its wreck explodes, which can be long
  after the unit stopped existing (LIVE, [results](results/2026-11-16-clear-debris.md)). A cargo
  static killed by gunfire sends no death event (LIVE) and is reported missing.
  Aircraft and ships are reported missing when they leave, and dead when their death
  event arrives ([spec/records.md](../spec/records.md), "The object table").
- **Removal by script.** DCS sends no event for an object a script removes (LIVE). The
  platform reports a removed ground unit or static as removed, and anything else as
  missing.
- **Damage without an event.** A scripted explosion, or a script that sets a unit's
  life, sends no hit event. The slow sweep finds the change
  ([spec/sampling.md](../spec/sampling.md)).
- **Rearming.** The platform does not see a rearm. No event came when a truck rearmed
  an AI unit (LIVE, [E38](results/2026-11-14-e38-life-and-ammunition.md)). Whether DCS
  sends one when ground crew rearm a player's aircraft is UNVERIFIED. A player's
  ammunition is read again at the next takeoff. Flares and chaff cannot be read.
- **Restarts.** The sidecar saves positions and life every 5 s, and stock as each change
  is read. After a DCS restart, DCS boots into the mission its own settings name (LIVE
  under Wine, [results](results/2026-12-02-mission-file-rewrite.md); PRIOR on Windows).
  At its first attach, the sidecar loads the active campaign's mission. Once that
  mission runs, each group is spawned from its last stored state, its order continues,
  and airbase owners and stocks are set to their last known values; an airbase whose
  warehouse never samples gets its owner set and keeps its last known stock. Until then
  the sidecar spawns, destroys and sets nothing. After a crash the restored values are up
  to one checkpoint old. Ammunition is not stored. If someone loads another mission, the
  sidecar does no work in it until a `Reload`, an activation or the next DCS start.
- **Ruins.** A destroyed campaign static stays dead and stays in the world. After a
  reload or restart, DCS shows a dead static in its place. How a restored ruin looks
  depends on its type ([spec/world.md](../spec/world.md), "Ruins").
- **Capacity.** DCS simulates on one core. The platform is measured at 500, 1,200 and
  2,000 objects (LIVE, [s11](results/2026-11-14-s11-budget-and-baseline.md)).

## Example messages

These were captured from a run of the hello flow against the fake sidecar, then
trimmed. They are Protobuf JSON: 64-bit integers are strings, enum values are names,
and a field at its default value (0, false, empty) is left out. A field marked
`optional` in the schema, and a message field, appear when set, even at 0 or empty:
`waypointIndex: 0` is waypoint 0. The lease ID is
replaced with `"…"`.

**Put a group.** The controller holds the lease, has created and activated campaign
`1795722999663`, and puts a convoy with a route order. `PutGroupRequest`:

```json
{
  "write": {
    "lease": { "epoch": "1795722999660", "leaseId": "…" },
    "idempotency": { "key": "hello/hello-1795722999661/convoy" },
    "campaignId": "1795722999663"
  },
  "spec": {
    "label": "convoy",
    "country": 2,
    "category": "GROUP_CATEGORY_GROUND",
    "units": [
      { "type": "M-113", "label": "lead",
        "position": { "theater": "Caucasus", "north": -290000.0, "east": 680000.0 } },
      { "type": "M-113", "label": "second",
        "position": { "theater": "Caucasus", "north": -290000.0, "east": 680020.0 } }
    ]
  },
  "order": {
    "route": {
      "waypoints": [
        { "position": { "theater": "Caucasus", "north": -289000.0, "east": 680000.0 },
          "speed": 10.0 }
      ]
    }
  }
}
```

`alt` is 0 and so is left out. `PutGroupResponse` comes back once the store holds the
group; DCS has not spawned it yet:

```json
{ "groupId": "1", "unitIds": ["2", "3"], "specRevision": "1", "revision": "2" }
```

**See it in the world.** A later `ListWorldResponse` holds the group, `LIVE`, with its
units where they are now (trimmed to the group and one unit):

```json
{
  "revision": "54",
  "campaignId": "1795722999663",
  "entities": [
    { "group": {
        "id": "1", "label": "convoy", "managed": true,
        "state": "ENTITY_STATE_LIVE",
        "coalition": "COALITION_BLUE", "country": 2,
        "category": "GROUP_CATEGORY_GROUND", "theater": "Caucasus",
        "specRevision": "1", "orderRevision": "1",
        "units": [
          { "id": "2", "groupId": "1", "type": "M-113", "label": "lead", "alive": true,
            "position": { "theater": "Caucasus", "north": -289000.0, "east": 680000.0 },
            "lifeMax": 1.0 }
        ] } }
  ]
}
```

Watch from `revision` 54 on campaign `1795722999663` to get every change after it.

**Route events.** When the convoy reaches its one waypoint, the event stream delivers
two events: `WAYPOINT_REACHED` for waypoint 0, then `ROUTE_COMPLETE`. The second:

```json
{
  "event": {
    "sequence": "2",
    "campaignId": "1795722999663",
    "stamp": {
      "wall": "2026-11-26T19:56:41.720769882Z",
      "modelTime": 25.700000000000095,
      "missionGeneration": 2,
      "frame": "259",
      "agentBoot": "1795722996410"
    },
    "route": {
      "kind": "ROUTE_EVENT_KIND_ROUTE_COMPLETE",
      "groupId": "1",
      "orderRevision": "1",
      "modelTime": 25.800000000000097,
      "observed": true
    }
  }
}
```

`waypointIndex` is set only on `WAYPOINT_REACHED`. `observed` is true because the
position came from DCS.

**An effect.** The controller sets the lead's life to 0 with a `Damage` effect.
`life_percent` is 0, so JSON leaves it out:

```json
{
  "write": {
    "lease": { "epoch": "1795722999660", "leaseId": "…" },
    "idempotency": { "key": "hello/hello-1795722999661/damage" },
    "campaignId": "1795722999663"
  },
  "effect": { "damage": { "unitId": "2" } }
}
```

`DoEffectResponse` carries the outcome once the agent answers:

```json
{ "result": { "outcome": "OUTCOME_APPLIED", "costUs": 10, "code": "RESULT_CODE_APPLIED" } }
```

## Test without DCS

`nanoprobe-fake-sidecar` is the real API server over a simulated DCS. It is in each
release archive, beside `nanoprobe-sidecar` for Windows and Linux. The macOS archive
holds it alone, as one program for Apple silicon and Intel Macs
([install.md](install.md), "macOS"). In a checkout, run it with
`cargo run -p nanoprobe-fake-sidecar --`. A controller connects to it as it does to the
sidecar.

```sh
nanoprobe-fake-sidecar --listen 127.0.0.1:47311
```

- `--listen ADDR` sets the address; port 0 picks a free port. The default is
  `127.0.0.1:47311`, the sidecar's.
- `--run PROGRAM [ARGS...]` starts the server, runs the program with
  `NANOPROBE_ADDR` set to the server's URL, then stops and exits with the program's
  exit code. Use it in a test script or CI.

`--help` lists the other options: a store folder, a tokens file, a mission already
loaded. Without `--store` the campaigns are in memory and end with the process.

The simulation models DCS from the project's own results. It does not run DCS. A
controller that passes against it can still fail on a real server: test there before
you rely on it.

## Recipes

Each recipe names the calls. The hello examples run recipes 1 and 2 in full:
[hello-rust](../examples/hello-rust), [hello-python](../examples/hello-python),
[hello-kotlin](../examples/hello-kotlin). [first-campaign.md](first-campaign.md)
runs them against the fake sidecar, with no DCS.

**1. Connect and take control.** `Hello` with your schema version. Check `role`.
`AcquireLease`; renew at a third of `ttl` on a timer. On `LEASE_LOST` or
`NOT_CONTROLLER`, acquire again and resend in-flight calls with their keys.
`ReleaseLease` on exit.

**2. Start a campaign and spawn a group.** `CreateCampaign` with the `mission_file` name
and `activate`. `PutGroup`
with ID 0, a `GroupSpec` and a route order; keep the returned `group_id` and
`spec_revision`. `ListWorld`, then `WatchWorld` from its revision, until the group's
state is `LIVE` and `applied_spec_revision` reaches the returned `spec_revision`.

**3. Survive a disconnect.** Store, durably, the campaign ID, the last world revision
and event sequence you processed, and every in-flight call's idempotency key. On
reconnect: `Hello`, take the lease, and resend in-flight calls with the same keys. Then
`WatchWorld` from the revision and `SubscribeEvents` after the sequence, both on that
campaign ID. On `REVISION_EXPIRED`, list again.

**4. Fire an effect and read its outcome.** `DoEffect` with a fresh key. If the outcome
is `PENDING`, call `GetOutcome` with that key later. Never send an effect again with a
new key unless you want it twice.

**5. Keep far groups out of DCS.** Players are named by `ucid`, and their aircraft are
adopted groups in the World service. Find a player's group with `Player.unit_id` or
`ListWorld`. Periodically `QueryArea` around it, or `WatchWorld` its `PositionBatch`.
`Materialize` groups that come within your radius; `Dematerialize` those that leave a
larger radius, so they do not flap. The hysteresis is yours to choose. `QueryArea`
returns adopted groups too: skip those with `managed` false when you pick what to
materialize, since they fail with `UNMANAGED_ENTITY`, or set `managed_only`.

**5a. Tell how a flight ended.** `SubscribeEvents` and watch for `PLAYER_LEAVE_UNIT`.
Read `initiator_state`: `flight_state` (`GROUND` or `AIR`, `UNSPECIFIED` if not known),
`position` and `speed`, with their stamps. Compare the position with your bases and the
speed with your own limit. A unit on the ground, slow, near a base ended in a landing;
one in the air left its slot in flight. What a player that leaves in flight counts for
is your call: the platform gives no verdict. `LAND`, `CRASH` and `DEAD` events for the
unit carry the same state. Use `ucid` to credit the player.

**6. Redraw a map layer.** Each tick, build the whole layer as labeled items and call
`ReplaceMarkupGroup`. Unchanged items keep their DCS IDs, so the map does not flicker.
Hide the layer with `PutMarkupGroup` and `visible` false.

**7. Release a held member.** Watch for a unit whose `left` is `UNIT_LEFT_MISSING` or
`UNIT_LEFT_REMOVED`. Decide: `ResolveMember` with `DEAD` to record a death, or
`RESTORE` to let its group's next spawn include it.

**8. Change the weather and reload.** `UpdateMission` with `start`, typed weather
(`conditions`) and dynamic-spawn airports in the field mask, then `Reload`. Set only the
weather fields you change: the others keep the mission file's. The sim keeps the
temperature within the map's range for the mission's date, so set a date that fits it
(LIVE, `docs/results/2026-11-26-mission-content.md`, runs 1, 3 and 4). Give
dynamic-spawn airports their aircraft with `SetWarehouseStock`; after later loads the
sidecar restores the aircraft stock last seen there. `Reload` is refused with
`FAILED_PRECONDITION` while `load_owed` holds: a load is owed, in flight, waiting under
`copy_held`, or applied with its generation not yet begun (right after an activation, a
`CreateCampaign` that activates, another `Reload`, or a DCS start). Wait until
`GetServerStatus` no longer reports `load_owed`: the next `mission_generation` shows in
`now`, or the status reports `load_failed` with its cause. Then send `Reload` again with
a new idempotency key.

**8a. Brief the next mission.** `SetMissionFile` for each image and sound, by its path
in a folder of `[missions] template_dirs`. Then `UpdateMission` with `briefing` (the
sortie name, the situation and each coalition's task) and `briefing_images` (file names,
in order, per coalition, and `coalition_selection` for the screen where a player picks
a coalition), and `Reload`. The name and description in the server list are server
settings (`serverSettings.lua`), which nanoprobe does not change. A sound with the name
of one the mission file's triggers play replaces its bytes, so the trigger plays the new
sound (ED-CODE: a trigger names the file by its key; that a client hears it is
UNVERIFIED). After the load, `DoEffect` plays a file by its name with `sound` and shows
one with `picture` (LIVE, `docs/results/2026-11-26-mission-content.md`, runs 3 and 4),
or broadcasts one on a frequency in Hz, AM or FM, with `broadcast`. DCS takes that call
form (LIVE, run 5); that a client hears a broadcast sent through `DoEffect` is
UNVERIFIED. Give a looping broadcast a name
and stop it with `broadcast_stop`. Stop a broadcast before a load: that the load ends
it is UNVERIFIED.

**9. Offer a menu.** `PutMenuItem` with `submenu` for a folder and without for a
command. Subscribe to events and act on each `MenuEvent` by `item_id`.
