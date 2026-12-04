# Error model

An error is reported where it is found, with a fixed reason a program can match and a
text a person can read. No layer turns a failure into a success, and no layer retries
what the layer below refused.

## Layers

| Layer | How it reports | Reference |
|---|---|---|
| Agent | A `result` code and a message in a `RESULT` record; a log record; flags and counters in the status block | spec/commands.md, spec/records.md, spec/transport.md |
| Sidecar | A command outcome in the store; a health verdict; a log record | below |
| Public API | A gRPC status code with an `ErrorDetail` (`proto/nanoprobe/v1alpha1/common.proto`) | below |

## Inside DCS

- A Lua error in a handler, an extension or a DCS call is caught by `pcall` and becomes
  a result: `LUA_ERROR` or `DCS_REFUSED`, with the error text as the message.
- A Rust panic is caught at the entry point. The agent logs it, sets the lifecycle
  state to `DISABLED`, and does no more work in this DCS process.
- A native exception is recorded in `crash.log` with the breadcrumb (spec/install.md).
  The status block keeps the breadcrumb for the command-line inspector to read after
  DCS dies.
- Bytes from the sidecar that fail a check are refused: a bad payload is the result
  `BAD_PAYLOAD`; a bad ring position detaches the agent (spec/transport.md).

## Command outcomes

The sidecar journals every command and resolves it to one outcome:

| Outcome | From | Meaning |
|---|---|---|
| `pending` | no result yet | Journalled, and not yet written or not yet answered |
| `applied` | result `APPLIED` or `AT_REVISION`; result `TOO_LARGE` for a set-state command or an effect | DCS is in the commanded state. After `TOO_LARGE` the command ran and the value it returned is lost; the message says so. |
| `refused` | result `DCS_REFUSED`, `NOT_BOUND` or `LUA_ERROR`; result `TOO_LARGE` for a query | The command reached DCS and failed, or a query's value does not fit a record. The message says why. |
| `rejected` | result `STALE_EPOCH`, `WRONG_CAMPAIGN`, `WRONG_GENERATION`, `NOT_READY`, `NO_CAMPAIGN`, `BAD_PAYLOAD`, `UNKNOWN_OPCODE` or `RAW_LUA_OFF` | The agent did not try it |
| `unknown` | no result, and the agent's `in_head` is past the command, or the command's `agent_boot` ended before it answered (spec/commands.md, "Unanswered commands") | The agent may have taken it; its result is lost |
| `not_sent` | a command the agent never took | It did not happen. An effect or a client's query is not sent again. For a set-state command, or a query the sidecar itself needs (the `CAPTURE` of a dematerialization), what DCS still needs is derived from the store and sent as a new command. |

`DUPLICATE` says only that the agent handled the sequence number before. The command's
outcome is the one journalled from its first result, or `unknown` when there is none.
`DUPLICATE` never becomes `applied`.

What the sidecar does with an outcome:

| Class | `refused` | `rejected` | `unknown` |
|---|---|---|---|
| set-state | A spawn becomes `unspawnable`. A ruin's spawn (spec/world.md, "Ruins") leaves the static `dead`: the error is kept as its last error until a spawn of the ruin applies, and the spawn is not sent again at that revision in that generation by the same sidecar process (a restarted sidecar tries once more). A destroy is sent again (destroying nothing is `APPLIED`) up to `destroy_retries` (spec/config.md); a dematerializing entity then goes `lost` with the error. Any other is reported and not sent again until its revision changes. | After `STALE_EPOCH`, `WRONG_CAMPAIGN`, `WRONG_GENERATION` or `NOT_READY`, what DCS still needs is derived from the store and sent under the current epoch. Others are reported. | What DCS needs is derived again from the store's desired state and sent as new commands; the old payload is never sent again. For a spawn, `AT_REVISION` then shows it was applied. A destroy is sent again up to `destroy_retries`, as for `refused`. A capture-and-destroy is not sent again, nor after `refused` or `TOO_LARGE`: the sidecar takes the last checkpointed state and sends a destroy. |
| effect | Reported | Reported | Reported. Never sent again. |
| query | Reported, and not sent again | Reported | Sent again under a new sequence number |

The sidecar builds no command whose payload is over an eighth of the inbound ring. A
call that would need one fails with `INVALID_FIELD`.

`BAD_PAYLOAD` and `UNKNOWN_OPCODE` mean the sidecar and the agent disagree, which the
layout hash should have caught. The sidecar logs them as errors.

## Public API

Every failed call returns a gRPC status whose details hold one `ErrorDetail`: a
`reason` from the table, a message, and the entity or field the error is about.

| gRPC code | Reason | When |
|---|---|---|
| `INVALID_ARGUMENT` | `INVALID_FIELD` | A field is missing, out of range or malformed |
| `INVALID_ARGUMENT` | `IDEMPOTENCY_MISMATCH` | An idempotency key was used before with a different request |
| `NOT_FOUND` | `ENTITY_NOT_FOUND`, `CAMPAIGN_NOT_FOUND`, `EXTENSION_NOT_FOUND`, `PLAYER_NOT_FOUND` | The named thing does not exist, or was removed and purged (spec/world.md, "Removal") |
| `NOT_FOUND` | `OUTCOME_NOT_FOUND` | `GetOutcome` names an idempotency key that is unknown or no longer remembered |
| `ALREADY_EXISTS` | `CAMPAIGN_EXISTS` | A campaign with that name exists |
| `ALREADY_EXISTS` | `INVALID_FIELD`, `field` `label` | A put of a mark or drawing whose label another item holds, or one in another markup group holds (spec/world.md, "Labels and markup groups") |
| `NOT_FOUND` | `INVALID_FIELD`, `field` `name` | A `RemoveMarkupGroup` that names a markup group the campaign lacks |
| `INTERNAL` | `INTERNAL` | A put of a mark or drawing, or a `ReplaceMarkupGroup`, when the campaign has used every entity ID. Nothing is written |
| `FAILED_PRECONDITION` | `INVALID_FIELD`, `field` `event_sequence` | A `RemovePlayerMark` whose event the log no longer holds, or is from another mission generation or DCS process than the running one |
| `FAILED_PRECONDITION` | `NO_ACTIVE_CAMPAIGN` | The call needs a campaign, names campaign 0, and no campaign is active |
| `FAILED_PRECONDITION` | `CAMPAIGN_NOT_ACTIVE` | The call acts on DCS (`DoEffect`, `Capture`, `Materialize`, `InvokeLua`, `EvalLua`) and names a campaign that is not the active one |
| `FAILED_PRECONDITION` | `CAMPAIGN_READ_ONLY` | The campaign is finished |
| `FAILED_PRECONDITION` | `NOT_CONTROLLER` | The call needs the controller lease and carries none, or carries a wrong lease ID |
| `FAILED_PRECONDITION` | `LEASE_HELD` | Another controller holds the lease |
| `FAILED_PRECONDITION` | `RAW_LUA_OFF` | The call needs raw Lua, which the agent has off |
| `FAILED_PRECONDITION` | `MISSION_NOT_LOADED` | `DoEffect`, `Capture`, `Materialize`, `InvokeLua` or `EvalLua` while the campaign's mission does not run: a load is owed or not yet begun, or another mission runs (spec/persistence.md, "No work outside the campaign's mission"). Every other call is stored and takes effect once the campaign's mission runs. Nothing is sent |
| `FAILED_PRECONDITION` | `THEATER_NOT_LOADED` | Not given: a campaign has one theater, and `MISSION_NOT_LOADED` covers a mission that is not the campaign's |
| `FAILED_PRECONDITION` | none (`UNSPECIFIED`) | An activation, a `CreateCampaign` that activates, or a `Reload`, whose play copy does not build (the message starts `the play copy`), or that cannot be written for a reason other than a refused rename (`could not be written`: disk full, permission; a refusal of both copies' renames means something holds them (DCS holds the one it runs), refuses nothing and shows as `copy_held`). The write failure, and a build that an `UpdateMission` landing during the capture makes fail, come after the capture: the groups are captured, and nothing is suspended, opened or sent; otherwise nothing is created, suspended, captured, opened or sent. A file `[missions] dir` cannot give (missing, unreadable, failing a check) refuses nothing: the build uses the last good copy. With `[missions] dir` or `dcs_dir` empty, the play copy does not build (the message names the key) |
| `FAILED_PRECONDITION` | none (`UNSPECIFIED`) | A `Reload` while `load_owed` holds (a load is owed, in flight, waiting under `copy_held`, or applied with its generation not yet begun). Nothing is captured |
| `FAILED_PRECONDITION` | none (`UNSPECIFIED`) | An activation, or a `CreateCampaign` that activates, while a load the sidecar sent awaits its generation (in flight, or applied with its generation not yet begun). An owed load not yet sent, one waiting under `copy_held` included, does not refuse it: the suspend clears it. Nothing is created, suspended, captured, opened or sent |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `mission_file` | A `CreateCampaign` whose mission file name is empty, is not a file name the rule of spec/config.md (`[missions] dir`) allows, or with `[missions] dir` or `dcs_dir` empty (the message names the key). Nothing is created |
| `NOT_FOUND` | `MISSION_FILE_NOT_FOUND`, `field` `mission_file` | A `CreateCampaign` whose file is not in `[missions] dir` with that name exactly, or is not a regular file. Nothing is created |
| `FAILED_PRECONDITION` | `MISSION_FILE_REJECTED`, `field` `mission_file` | A `CreateCampaign` whose file cannot be read (`could not be read`), is over 16 MiB (`at most`), is not a `.miz` whose `mission` and `warehouses` parse (`does not parse`), has no `theatre` member (`has no theatre`), or places a group, unit or static whose name reads as a platform name (`places the platform name`); the message names the check (spec/persistence.md, "The last good copy"). Also an activation of a campaign that names no mission file (`names no mission file`), and the sidecar's start with such a campaign `active`, which opens it, owes no load and reports this reason in the status. Nothing is created or changed |
| `ALREADY_EXISTS` | `MISSION_FILE_IN_USE`, `field` `mission_file` | A `CreateCampaign` whose file name a campaign that is not finished names, or one whose file name the server store's play copy record of that name ties to a campaign whose folder does not read; the message names the campaign's ID. Nothing is created |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `path` | A call whose path fails the path rules (spec/persistence.md, "Paths under template_dirs"): not absolute for the sidecar's system (the message has `is not an absolute path`); does not resolve to a file in a folder that `[missions] template_dirs` lists, which covers a missing file, a folder, a path outside the folders and an empty list alike (`is not a file in a folder`; the sidecar's log has the cause); or cannot be read (`could not be read`). Nothing is changed |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `path` | A `PutGroupFromTemplate` whose path fails the path rules (spec/persistence.md, "Paths under template_dirs"), with the messages of the `path` row above; names a file over 1 MiB (`a group template file is at most`); or names a file that is not a group template file: one the reader refuses, with the line (`the file is not a group template file: line`), which covers every statement but one assignment and every value that is not a literal, or one that does not assign a table to `templates` (`does not assign`). No group is made |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `template` | A `PutGroupFromTemplate` whose template name is empty (`a template name is required`) or is not in the file (`has no template named`); or whose template is not a table (`is not a table`), has a `type` other than `"vehicle"` (`does not have the type`), has no units or units that are not tables numbered from 1 (`has no units`, `are not tables numbered`), has a unit with no `name` (`has no` `name`), has a unit whose `dx`, `dy` or `heading` is not a finite number (`is not a finite number`), has no country number while the request gives none (`has no country number`), puts a unit at a place that is not finite (`not at a finite place`), or makes a command over the agent's limit (`the agent takes`). No group is made |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `anchor`, `anchor.theater`, `anchor.north`, `anchor.east`, `anchor.alt` or `heading` | A `PutGroupFromTemplate` with no anchor, an anchor that names no theater or a theater other than the campaign's, or a number that is not finite. These are checked before the file's refusal is given. No group is made. A refused `order` is refused as `PutGroup` refuses it, with the same reason and field, and makes no group either |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `path` | A `PutFromStaticTemplate` whose path fails the path rules (spec/persistence.md, "Paths under template_dirs"), with the messages of the `path` row above; names a file over 1 MiB (`a static template file is at most`); or names a file that is not a static template file (`the file is not a static template file:`): one the reader refuses, with the line; one that does not assign a table to `staticTemplate` (`does not assign`); with no `coalition` table; with no vehicle group and no static (`holds no vehicle group and no static`); holding a plane, helicopter, ship or complex group (`only vehicle groups and statics are built`); with a country `id` that is not a DCS country number (`has no` `id`); a list with two entries under one number, or a coalition or country with two entries under one key (`has two entries`); a group with no units; a unit with no `type`; an `x`, `y` or `heading` that is not a finite number; a linked static (`a linked static is not built`); a grass airfield (`is a grass airfield`); a static value the store cannot encode, such as a table nested too deep (`cannot be stored`). Each of these names where in the file it is, when it is about one entry. Also: without an anchor, a file with no `theatre` (`has no` `theatre`) or with a theater the campaign does not use (`the campaign does not use the theater`); with or without one, a place that is not finite (`is not at a finite place`) and a spawn command over the agent's limit (`the agent takes`). No entity is made |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `anchor`, `anchor.theater`, `anchor.north`, `anchor.east`, `anchor.alt` or `heading` | A `PutFromStaticTemplate` whose anchor names no theater or a theater other than the campaign's, or with a number that is not finite. Checked before the file's refusal is given. No entity is made |
| `INTERNAL` | `INTERNAL` | A `PutFromStaticTemplate` that needs more entity IDs than the campaign has left (`the campaign has used every entity ID`), as `PutGroup` gives it. No entity is made |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `spec.units[i].payload_preset.path` | A `PutGroup` unit whose preset path fails the path rules (spec/persistence.md, "Paths under template_dirs"), with the messages of the `path` row above; names a file over 1 MiB (`a payload preset file is at most`); names a file that is not in the data form (`the file is not a payload preset file in the data form`): one with Lua code or any other statement, with the line and `save the preset from the Mission Editor`; one with no `payloads` table, with two entries under one key in `payloads` (`has two entries under`), or with no string `unitType` or `name`; or names a file whose presets are for another type than the unit's (`the file's presets are for the type`, with both types). No group is made |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `spec.units[i].payload_preset.name` | A `PutGroup` unit whose preset name is empty (`a preset name is required`), is not in the file (`has no preset named`; `displayName` is not matched) or is in it twice (`more than one preset named`); or whose preset has no `pylons` table, two entries under one key in `pylons` (`has two entries under`), a pylon entry that is not a table, has no string `CLSID` or no `num` from 1 to 1,000, two entries for one pylon (`has two entries for pylon`), or `settings` that are not a table, hold `nil` (`holding` `nil`), cannot be stored (`cannot be stored`) or cannot be carried by the API unchanged (`cannot carry unchanged`). No group is made |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `spec.units[i].extra.payload.pylons` or `spec.units[i].extra.payload` | A `PutGroup` unit that names a payload preset and also carries `extra.payload.pylons` (`carries no` `pylons`), or whose `extra.payload` is not an object. No group is made |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `spec.units` | A `PutGroup` whose units name more than 16 distinct payload preset paths (`names at most 16 payload preset files`). No file is read and no group is made |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `mission.start` | A `UpdateMission` whose start is not a date from year 1 to year 9999 |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `mission.weather` or `mission.conditions` | A `UpdateMission` whose whole weather table lacks a `clouds` or `season` table, or is set together with `conditions` |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `mission.conditions` or `mission.conditions.<field>` | A `UpdateMission` whose typed weather has a value out of range or unknown, manual fog keys out of order, or keys without mode `MANUAL` (spec/persistence.md, "Weather") |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `mission.briefing.<field>` or `mission.briefing_images.<list>` (`blue`, `red`, `neutral`, `coalition_selection`) | A `UpdateMission` whose briefing text is over 65,536 bytes or holds NUL, or whose image list has over 16 names or a name that is not a PNG or JPEG file name |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `mission` | An `UpdateMission` whose play copy does not build: from the operator's file when it passes the checks with the parameters as the call would leave them, else from the last good copy (spec/persistence.md, "When the content takes effect"): a cross-field weather check fails on the merged table, a briefing image is neither a campaign file nor in the source the build uses, or an airport `dynamic_spawn` names is not in that source's `warehouses`. Nothing is changed |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `update_mask` | An `UpdateMission` whose field mask names a path that is not a field of `NextMission`, or `theater`. Nothing is changed |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `mission.forced_options`, `mission.forced_options.<key>` or `mission.coalitions` | An `UpdateMission` with a forced option whose key breaks the key rule (`mission.forced_options`) or whose value is not a boolean, number or string (`mission.forced_options.<key>`), or with over 64 keys; or a coalition entry that is named twice or whose coalition is unspecified (`mission.coalitions`; spec/persistence.md, "Forced options and coalitions"). A coalition entry whose country is in none of the source's coalition lists is not a DCS country number: the play copy does not build, and the field is `mission`. Nothing is changed |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `kind`, `aircraft_type`, `name` or `path` | A `SetMissionFile` with no kind; a type given for a kind but `KNEEBOARD_TYPE`, or a bad one; a name with a separator, `..` or NUL or no known extension, a sound for a kneeboard, a name outside the name rule that the last good copy does not hold, or one that differs only in case from a campaign file or from a file the last good copy holds in the kind's folder; a path that fails the path rules, a file over 8 MiB, or one whose bytes are not of its name's type (spec/persistence.md, "Mission files"). Nothing is changed |
| `RESOURCE_EXHAUSTED` | `FILES_FULL` | A `SetMissionFile` that would leave the campaign with over 64 files or 64 MiB of them. Nothing is changed |
| `FAILED_PRECONDITION` | `INVALID_FIELD`, `field` `name` | A `SetMissionFile` removal of a file the stored next mission's briefing images name |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `effect.broadcast.<field>` or `effect.broadcast_stop.name` | A `Broadcast` or `BroadcastStop` effect with a name, file, position, frequency, modulation or power outside its rules (spec/commands.md, "Layout: BROADCAST") |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `clock` | A `CreateCampaign` whose `clock` is not a date from year 1 to year 9999. Nothing is created |
| `FAILED_PRECONDITION` | none (`UNSPECIFIED`), `field` `campaign_id` | A `DeleteCampaign` of the active campaign or of one with a backup running |
| `FAILED_PRECONDITION` | none (`UNSPECIFIED`), `field` `static_id`, `spec.type` or `spec.further_units[i].type` | A `PutStatic` revision of a static in state `dead`, or one that changes a heliport's type or a kept further unit's type. Nothing is written (spec/world.md, "Revising a static") |
| `INVALID_ARGUMENT` | `INVALID_FIELD`, `field` `confirm_name` | A `DeleteCampaign` whose `confirm_name` is not the campaign's name |
| `INTERNAL` | `INTERNAL` | A `DeleteCampaign` whose folder could not be removed; the campaign stays listed with what is left |
| `FAILED_PRECONDITION` | `UNMANAGED_ENTITY`, `entity_id` | A `PutGroup`, `SetOrder`, `SetOptions`, `Materialize`, `Dematerialize`, `RemoveEntity`, `ResolveMember`, `SetLostPolicy` or `Capture` whose subject (`group_id`, `entity_id`, `entity_ids` or `unit`) is a unit or group the sidecar adopted, while the store holds it, whether its adoption has ended or not (spec/world.md, "Adopted entities"). Nothing is written. The check comes before the request's other fields: a request that names an adopted entity fails with `UNMANAGED_ENTITY` even when another field is invalid. An ID the store does not hold is `ENTITY_NOT_FOUND`. An attack order may name an adopted unit or group whose adoption has not ended as its `target_id`; one whose adoption has ended is refused as a removed target is |
| `FAILED_PRECONDITION` | `CONFIRMATION_REQUIRED` | A delete without its confirmation field |
| `ABORTED` | `LEASE_LOST` | The caller's lease epoch is not the current one |
| `RESOURCE_EXHAUSTED` | `QUEUE_FULL` | The command queue to DCS is full |
| `RESOURCE_EXHAUSTED` | `CONSUMER_TOO_SLOW` | A stream's consumer fell behind; the stream ends |
| `UNAVAILABLE` | `DCS_NOT_READY` | An effect or a query needs a running DCS, and none is attached, the lifecycle state is `LOADING`, or the verdict is `hung`; `AdjustWarehouseStock`, `SendMessage` and the mark clear also need the campaign's mission to run (spec/persistence.md, "No work outside the campaign's mission") |
| `UNAUTHENTICATED` | `TOKEN_REQUIRED` | A network listener got no valid token |
| `PERMISSION_DENIED` | `ROLE_REQUIRED` | The token's role does not allow the call |
| `OUT_OF_RANGE` | `SEQUENCE_EXPIRED` | An event sequence number is older than the retained history |
| `OUT_OF_RANGE` | `REVISION_EXPIRED` | A watch starts at a revision older than the changes the store keeps. The consumer lists again. |
| `UNAVAILABLE` | none (`UNSPECIFIED`) | The server is stopping. A stream ends with it, and a changing call that arrives is refused with it; the client connects again and resumes from its last revision or sequence number |
| `UNIMPLEMENTED` | `UNVERIFIED` | A call path not yet verified on DCS; permanent until a release verifies it. The detail's `field` names the field |
| `UNIMPLEMENTED` | none (`UNSPECIFIED`) | The call is in the schema and this server does not build it yet. The detail's `field` names the method. These are: `RegisterSchema`, `PublishEvent`, `PutData`, `GetData`, `PlaySound`, `ErasePlayer`, and `DoEffect` with `explosion`, `smoke`, `flare` or `illumination` (field `DoEffect for this effect`) |
| `RESOURCE_EXHAUSTED` | `SPACE_LOW` | The store's file system has less free space than the campaign holds there (its store, the store's WAL and its events file), plus a file being added: a backup, a read copy, a `CreateCampaign` (its mission file) and a `SetMissionFile` are refused. A load is never refused with `SPACE_LOW`: when the store has no room for the operator's file, the build uses the last good copy. A play copy that cannot be written to `[missions] dir` (disk full) is refused as `could not be written`. A store write that fails still stops the sidecar |
| `RESOURCE_EXHAUSTED` | `DCS_IDS_FULL` | A put of a mark, a drawing or a markup group, or a set of its items, needs more DCS IDs than the pool has left in the DCS process now running (spec/world.md, "DCS IDs"). Nothing is written; items already shown stay. The server status reports the DCS IDs left. A new DCS process starts with every ID free |
| `INTERNAL` | `INTERNAL` | A fault in the sidecar |

A set-state call succeeds when the desired state is journalled. It does not wait for
DCS, and it succeeds while DCS is absent. What DCS then does is reported through the
World service: every entity the controller sets shows its spec revision, the revision
DCS has applied, and the last error; a group or static also shows its lifecycle
state.

Every command result in a response carries the agent's `result` code
(spec/commands.md) beside the outcome, so a program can tell `WRONG_GENERATION` from
`RAW_LUA_OFF` without reading the message.

An effect or a query call returns once the agent's result arrives, with the outcome in
the response. If none arrives within `result_wait_s` (spec/config.md) the call returns
with the outcome `pending`; the caller reads the final outcome and the value the call
would have returned later, with the call's idempotency key (`GetOutcome`). A repeat of
the call after that returns the current outcome too, not the `pending` one. `QUEUE_FULL` is for these calls only: a set-state call
changes the store and is never queued. `refused`, `unknown` and `not_sent` are outcomes in a successful
response, not gRPC errors: the call was valid and the platform did what it could.

Every changing call names its campaign. Campaign 0 is resolved when the call arrives:
to the active campaign, or to none when no campaign is active. A call that needs a
campaign then fails with `NO_ACTIVE_CAMPAIGN`. A call that does not (a message, a
sound, a chat line, a reload, and the Session, Mission and Campaign calls) goes ahead
with no campaign, which is how a server is run between campaigns. The World service
needs a campaign: while none is active the sidecar's mirror of DCS is not served. The
Events service then serves the server log. A stream that names
campaign 0 is tied to the campaign active when it starts, and ends with
`CAMPAIGN_NOT_ACTIVE` when the active campaign changes.

A spec or an order may be written to a suspended campaign, which is how a new campaign
gets its first specs before it is activated; nothing is sent to DCS for it.

Every changing call carries an idempotency key; the lease calls are the exception. An
empty key is `INVALID_FIELD`. A repeated call with the same key and the same request,
the lease left out of the comparison, returns the first call's response and does
nothing else; while the first call is still waiting, the repeat waits with it. A key
is remembered for `idempotency_keep_h` hours (spec/config.md): a call that resolved to a
campaign in that campaign's store, written with its change, and in the server store's
index of keys; a call on no campaign in the server store (spec/persistence.md,
"Idempotency keys"). A key is therefore one key on the whole server: a repeat sent
after the active campaign changed still finds the first call.
After the time passes a repeat is a new call. A call that fails is not remembered: a
repeat of it after the cause is fixed, such as a new lease or an active campaign, runs
as a new call.

`GetOutcome` reads a remembered call by its key and returns the campaign the call acted
on. For an effect or a query it also returns the outcome and the value. A set-state call
has no outcome of its own, so for one `result` is absent: what DCS did with it shows in
the World service as the entity's applied revisions and last error. Repeating a
set-state call with the same key returns its first response, revisions included. A key
that is unknown or no longer remembered is `OUTCOME_NOT_FOUND`.

A subscription that asks for positions faster than the cap gets them at the cap; that
is not an error. A stream that falls behind is ended with `CONSUMER_TOO_SLOW`, and the
consumer lists or subscribes again from its last revision or sequence number.

### Roles

A loopback listener with no `tokens_path` gives every caller the `admin` role. With
tokens, a caller sends `authorization: Bearer <token>` as gRPC metadata.

| Role | May call |
|---|---|
| `observer` | Every call that changes nothing: Session `Hello`; the World, Events and Players lists and streams; `GetServerStatus`; `ListLua`; campaign list, get and export; `GetData` |
| `controller` | The above, the lease calls, and every changing call except those below |
| `admin` | The above, `EvalLua`, `RegisterLua`, `RemoveLua`, `DeleteCampaign`, `ErasePlayer`, and every Moderation call (`Kick`, `Ban`, `Unban`, `ListBans`, `MovePlayer`) |

`GetOutcome` needs the role of the call whose outcome it reads.

## Health

The sidecar publishes one verdict about DCS, with the time since the last heartbeat.
It cannot see the DCS process: it judges from the mapped file, which it reads whether
or not it is attached, and from its own handshake attempts. The first row that
matches decides:

| # | When | Verdict |
|---|---|---|
| 1 | The file is ready, its lifecycle state is `DISABLED`, and a TCP connect to the handshake port is not refused | `disabled` |
| 2 | The heartbeat advanced within `heartbeat_stale_s` | `healthy` |
| 3 | The lifecycle state is `LOADING` and the heartbeat advanced within `loading_limit_s` | `healthy` |
| 4 | No connect to the handshake port tried in this stall has finished, and no session is attached | the verdict before; `gone` before the sidecar's first verdict |
| 5 | A TCP connect to the handshake port is refused | `gone` |
| 6 | Otherwise | `hung` |

- A stall begins when the sidecar reads a heartbeat that advanced, or finds a session
  attached, and lasts until the next such read. Rows 1, 5 and 6 read the last connect
  tried in the current stall that finished; row 4 holds while there is none.
- A connect finishes when it is refused, accepted, or reaches the probe's timeout. One
  that reaches the timeout counts as not refused. A try that fails in any other way,
  or whose connect was never made, is no connect; the sidecar tries again a second
  later and logs repeated failures.
- The probe's timeout is 100 ms on Unix and 5 s on Windows (`REFUSAL_WAIT` in the
  sidecar), whatever `handshake_timeout_s` says. Windows reports a refusal only after
  about 2 s (PRIOR).
- The verdict can read `healthy` while the heartbeat's age is past
  `heartbeat_stale_s`, until a connect of the new stall finishes. Operators act on the
  verdict, not on the heartbeat's age.
- `heartbeat_stale_s` applies in every lifecycle state but `LOADING`. No frame runs
  during a load, so the heartbeat stands still and the agent answers no handshake;
  only `loading_limit_s` bounds a load.
- Being attached decides no verdict of its own; it only keeps row 4 from holding the
  verdict before. A DCS whose heartbeat advances is
  `healthy` even when the sidecar cannot attach to it. The status reports that apart:
  whether the sidecar is attached, and why the last attach failed: one of the agent's
  reasons (`version`, `token`, `disabled`, `no_file`) or one of the sidecar's own
  (`layout_hash`, `boot_mismatch`, `bad_file`, `no_answer`, `no_listener`).
- A disabled agent does no work and stores no heartbeat, and its process still holds
  the listening socket. So `disabled` needs that socket: once the process is gone the
  file still says `DISABLED`, the connect is refused, and the verdict is `gone`.
- `gone` means nothing listens: no DCS process holds a running agent. A DCS whose
  agent never ran, because the kill switch was there at start, has no fresh heartbeat
  and no listener, and is also `gone`.
- An agent that could not open its socket still runs: its heartbeat advances and its
  flags say `NO_HANDSHAKE`. DCS is `healthy`, and the status reports that the sidecar
  cannot attach, with the reason `no_listener`.
- A DCS that crashed stays alive in its crash-report window and runs no frames (LIVE,
  docs/results/2026-11-11-first-dll-and-spikes.md, "Crash capture"). That its
  handshake port still accepts a connect, which makes it `hung` and not `gone`, is
  UNVERIFIED until step S19 (E22).

While the verdict is `hung`, the status reports the state `SIM_STATE_HUNG`, and while it
is `gone`, `SIM_STATE_GONE`. When the verdict enters `hung`, the sidecar publishes a
lifecycle event with `SIM_STATE_HUNG`; when it leaves, one with the state the status
then reports. The event goes to the active campaign's history, or to the server log.

The sidecar takes no action on a verdict. Starting, stopping and restarting DCS belong
to the host. The health command's exit code is 0 for `healthy` and differs for each
other verdict (spec/config.md).

The status also reports the free bytes on the store's file system, and whether they
are below what the active campaign holds there (spec/persistence.md, "Free space").
Space is not part of the verdict or of the health command's exit code: a full disk must
not make a watchdog restart DCS. Nor are scheduled backups: the status reports the last
one that succeeded, the last one that failed and why (`last_backup`,
`last_backup_failure`, `backup_error`; spec/persistence.md, "Backups").

### The campaign's mission

The status reports the active campaign's mission apart from the verdict: whether it runs
(spec/persistence.md, "No work outside the campaign's mission"), the file name DCS
reports, and each reason that holds now. None is part of the verdict or of the health
command's exit code: an operator or a controller acts on them, never a watchdog.

| Reason | Holds while |
|---|---|
| `load_owed` | A load of the campaign's mission is owed or in flight, until its generation begins, the load fails (`load_failed`), its agent boot ends after its `APPLIED` (the new boot's start load replaces it), or the campaign is suspended or finished: an activation's, a `Reload`'s, or the one at a DCS start |
| `load_failed` | A load of the campaign's mission (an activation's, a `Reload`'s or the one at a DCS start) did not build, could not be written, was refused or rejected, brought no `LOADING` within 60 s of its `APPLIED`, or was owed with its command not in `inflight` at the sidecar's start; the status names the cause. Tried again only at a `Reload`, an activation or the next DCS start. A generation that the failed load's `MISSION_LOAD` began (the next in the same agent boot after its `mission_gen`) is still the campaign's mission and clears it. Cleared when a new load of the campaign's mission is owed, or when the campaign stops being active |
| `other_mission` | A generation that is not the campaign's mission runs (spec/persistence.md, "No work outside the campaign's mission"); the status names its file. The boot mission while its start load is owed or in flight does not set it; only `load_owed` holds; when that start load fails, the boot mission sets it and emits its `OTHER_MISSION` event, once; so does the generation that runs when an activation's load fails. Cleared when the generation of a load of the campaign's mission begins, and at a new agent boot's first attach |
| `copy_held` | A play copy could not be written: both renames were refused; the status gives the operating system's error (`copy_error`). The call that owes the load is not refused: it commits and answers, and the load waits with the build in memory and tries the write again each second. Cleared when the write lands or when the owed load ends |
| `file_rejected` | The operator's file failed a check, could not be read, would not fit in the store at the last build, which used the last good copy, or the active campaign names no mission file (`names no mission file`); the status names the check. Cleared at a build that uses the file |
| `clock_rewound` | A restart of the campaign's mission (spec/persistence.md, "No work outside the campaign's mission": the running play copy loaded again, or a generation read as one: the operator's own file less than one second from the play copy's start, or any start when the agent reports it unknown or the store holds none) began with the play copy's start, earlier than the clock reached ("A clock that went back"); the status gives both times. Cleared when the generation of a load of the campaign's mission begins |

`other_mission` and `clock_rewound` each come with a mission event when they begin
(`OTHER_MISSION` and `CLOCK_REWOUND`; spec/persistence.md, "No work outside the
campaign's mission"), in the active campaign's history.
