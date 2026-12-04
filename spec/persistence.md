# Persistence

How the sidecar keeps a campaign, and what outlives a campaign, across a sidecar
restart, a DCS restart, a mission reload and a campaign switch. The world model and the
lifecycle are in spec/world.md; the settings are the `[store]` table of spec/config.md.

## Files

`[store] dir` holds one folder per campaign, named by its campaign ID in decimal, the
server folder `server`, and the lock file `lock`.

| File | Holds |
|---|---|
| `lock` | Nothing. The sidecar holds an exclusive OS lock on it while it runs (below). |
| `<id>/store.sqlite` | The campaign's store: its record, the entity tables, the journal, the commands in flight, the idempotency keys of calls on it, and the last checkpoint. |
| `<id>/events.sqlite` | The campaign's event history. |
| `<id>/backups/<n>/store.sqlite` | Backup `n`, a consistent copy of the store. `n` counts up from 1 and is never reused in the folder. |
| `<id>/backups/<n>/backup.txt` | One line: the time in milliseconds since the Unix epoch, the store's schema version, the store revision, and the reason (`scheduled`, `manual` or `pre_migration`), separated by spaces. Written last: a numbered folder without it is a backup cut short, which is not listed and is removed at the next backup. |
| `<id>/backups/next` | The last backup number given, in decimal, so a number is not reused after its folder is pruned. |
| `<id>/backups/events.sqlite` | One copy of the event history, shared by every backup. |
| `server/store.sqlite` | The server store (below). |
| `server/events.sqlite` | The server event log: events recorded while no campaign is active. |
| `server/backups/...` | The server store's backups, laid out as a campaign's. One is taken with each scheduled backup of the active campaign (reason `scheduled`) and before a migration (`pre_migration`), with the same retention. Its revision in `backup.txt` is the command epoch. |

Every `.sqlite` file runs SQLite with `journal_mode = WAL` and `synchronous = NORMAL`: a
transaction survives a crash of the sidecar process and of DCS. A power loss may lose
the last transactions, never corrupt a file.

A campaign's folder holds all of the campaign's own state, so copying, moving or
deleting the folder is copying, moving or deleting the campaign. It does not hold what
the server derives for it: the command epoch and the ucids the server has seen are in
the server store. A player is named by the ucid DCS gives, so a campaign folder copied
to another server names its players the same (spec/world.md, "Players").

With `[store] enabled = false` there are no files: the stores and logs are in memory,
and the author keeps state through capture and restore (spec/world.md).

### The lock

At start the sidecar creates `lock` if it is missing and takes an exclusive OS lock on
it (`flock` on Linux and macOS, `LockFileEx` on Windows), without waiting. If another
process holds it, the sidecar refuses to start and says so. The lock ends with the
process, so a crash leaves no stale lock. Two sidecars never write one store dir.

## Encodings

In a store file (a campaign's or the server's), every `body` and every `meta` value is
one `lv` value (spec/transport.md, "Encodings"):
a table with string keys, except `schema`, which is a number. A `u64` (an `EntityId`,
a revision, an epoch, an object ID, a time in milliseconds) is written as its decimal
text, because an `lv` number is a double. A list is a table with keys 1 to n. A
nested Lua value (a group's or unit's extra keys, an option
value) is written as its own `lv` encoding inside a string, so a row's nesting
stays fixed. A reader ignores keys it does not know, and a missing key
takes its default (nil, false, 0, the empty string or the empty table). So a field
added in the same schema version reads back from an older file.

The store encodes with a checked writer: a value nested deeper than the codec allows
or a table with more pairs than it allows is an error, and the change that carries it
is refused (`INVALID_FIELD` for an API call). The transport codec's writer, which
writes nil there, is never used for the store. The encoding of every row kind and of
an event body is pinned in `spec/persistence.golden`, which the tests check.

An events file's `meta` values are UTF-8 text. An event `body` is the Protobuf encoding
of the `Event` message of the package named in the events file's `meta`
(`nanoprobe.v1alpha1`), as the Events service sends it.

## The store file

| Table | Columns | Rows |
|---|---|---|
| `meta` | `key TEXT PRIMARY KEY`, `value BLOB` | One per key below |
| `entity` | `id INTEGER`, `kind TEXT`, `body BLOB`; the key is `id` and `kind` | One per group or static (`kind` is `group`) and one per unit (`unit`), until the purge takes a removed entity's rows (spec/world.md, "Removal"). A static is its own unit, so its `EntityId` has both rows. |
| `extension` | `name TEXT PRIMARY KEY`, `body BLOB` | One per registered Lua extension, and one tombstone per removed one |
| `journal` | `seq INTEGER PRIMARY KEY`, `at_ms INTEGER`, `kind TEXT`, `entity INTEGER`, `body BLOB` | One per journal entry, in order. The numbers start at 1; the first row is the oldest entry kept (see "Journal retention") |
| `inflight` | `epoch INTEGER`, `seq INTEGER`, `body BLOB`; the key is `epoch` and `seq` | One per command sent with no outcome yet |
| `idempotency` | `key TEXT PRIMARY KEY`, `at_ms INTEGER`, `request_hash BLOB`, `response BLOB` | One per changing call answered on this campaign |
| `checkpoint` | `seq INTEGER PRIMARY KEY`, `body BLOB` | The last checkpoint, one row |
| `mission_source` | `id INTEGER PRIMARY KEY`, `at_ms INTEGER`, `sha256 BLOB`, `body BLOB` | At most one row, with `id` 1: the last good copy of the operator's mission file ("The last good copy"). `at_ms` is when the file was read, milliseconds since the Unix epoch; `sha256` is the 32 bytes of the SHA-256 of `body`; `body` is the file's bytes as read. A load that reads a file that passes the checks replaces the row. From schema 5. |
| `airbase` | `name TEXT PRIMARY KEY`, `body BLOB` | One per airbase the campaign has a last known owner or inventory for, mission airbases and spawned FARPs alike (spec/world.md, "Airbase owner and stock"). The sidecar writes the rows at the checkpoint, as positions are, and deletes the row of a removed FARP's airbase at the next sample or restore of that name. From schema 5. |
| `marker` | `id INTEGER PRIMARY KEY`, `body BLOB` | One per mark, drawing and menu item, live or removed, until the purge takes a removed one (spec/world.md, "Labels and markup groups") |
| `layer` | `name TEXT PRIMARY KEY`, `body BLOB` | One per markup group. The commit of `RemoveMarkupGroup` deletes the row; a markup group made again under the name starts with its defaults. |
| `dcs_issue` | `boot INTEGER PRIMARY KEY`, `body BLOB` | One per agent boot of the newest 16: the high-water mark of the one pool of DCS mark IDs, as the next slot to give (spec/world.md, "DCS IDs"). A schema 2 file without the table gains it at open. |
| `mission_file` | `kind INTEGER`, `aircraft_type TEXT`, `name TEXT`, `body BLOB`; the key is `kind`, `aircraft_type` and `name` | One per mission file the campaign carries ("Mission files"): `kind` 1 for the mission's resources, 2 for a kneeboard page for every aircraft, 3 for one aircraft type, which `aircraft_type` names (empty otherwise); the name as `SetMissionFile` gave it; the bytes as they were when it named the path. From schema 3. |

A removed extension keeps its `extension` row as a tombstone: `removed` is true, the
body holds no source, and `spec_rev` is the highest revision the extension had. A
registration of the name after a reopen gets a revision above it.

`meta` keys:

| Key | Value |
|---|---|
| `schema` | The schema version, a number. 5 is this document. |
| `campaign_id` | The campaign ID. It must equal the folder's name. |
| `journal_bytes` | The bytes of the bodies of the journal rows, decimal text. The sidecar writes it in the transaction that adds journal rows and in the one that deletes them. A file without it gets it at open, from one sum over the table. |
| `campaign` | The campaign record: name, state (`active`, `suspended`, `finished`), `theater` (the `theatre` of the mission file, for the campaign's whole life), `mission_file` (the operator's file name in `[missions] dir`; absent for a campaign that names none), clock, created time, the author's component schema versions, and the outcome of a finished campaign. Its `state` key keeps its layout in every schema version, so the state is read before a migration. A record of schema 4, which lists `theaters`, reads as its first theater with no mission file. The platform schema version is `schema`. |
| `world` | The next `EntityId`, the store revision, whether the store is open, the loaded mission (`loaded`: agent boot, mission generation, theater, `mission`, the file name DCS reports for it without its folder, and `by_load`, whether a load the sidecar sent began it), the last agent record folded in (agent boot and record number) with the stamp it was read under (agent boot, mission generation, campaign), which records delivered again before their next `FRAME` keep, the desired airbase owners and warehouse stocks with their revisions, the sample rates the controller set, the mission load an activation, a `Reload` or a start load owes (`owed_load`: the play copy's path as DCS opens it, `copy`, `a` or `b`, the start written into it, and the command's epoch and sequence number once sent; absent when none is owed), the start written into the running play copy (`mission_start_ms`), the model time of that generation's first sample with its agent boot and generation (`model0`), the campaign clock reached when a generation began earlier (`clock_reached_ms`, for `CLOCK_REWOUND`), the next mission's parameters (`next_mission`, `UpdateMission`), the loads of the campaign's mission (`loads`) and the generations that counted as it (`generations`), the agent's country-to-coalition map, the model time of the last samples, the route events not yet published, and the campaign model time: `played_s`, with the agent boot, generation and model time of the sample it was last counted at (`played_at`), both written at checkpoint rate. A body without `played_s` reads 0. |

`world.loads` is a list with one table per load of the campaign's mission the sidecar
began (an activation, a `Reload` or a start load), whatever its outcome, oldest first:
`agent_boot`; `sent_gen`, the agent's `mission_gen` when the `MISSION_LOAD` was sent
(absent for a load that was not sent); `began_gen`, the generation the load began (absent
until one begins); `start_ms`, the start the load's play copy carries (absent for a
file the sidecar did not write); `outcome`, `applied` or `failed` (absent until known); and `cause`,
the text of a failure. The sidecar updates the newest record as the load advances.
`world.generations` is a list of `[agent_boot, mission_gen]` pairs, one per generation
that counted as the campaign's mission, oldest first ("No work outside the campaign's
mission"). Both lists hold the records of the newest 4 agent boots, and at most 256
records each, the oldest going first, so a DCS that loads missions without end does not
grow `meta.world` without bound: the status reasons read the running boot and the one
before it. A `Restore` clears both lists, `clock_reached_ms` and `mission_start_ms`
("Restore a backup").

An `airbase` body holds `coalition` (the last sampled owner, decimal text; absent when
no sample gave one), `stock` (the last sampled inventory, as the nested encoding of a
`WAREHOUSE` record's `stock`: `weapon` and `aircraft` by name, `liquids` by number;
absent when no sample gave one), `agent_boot` and `mission_gen`, the generation of the
owner's sample, and `stock_agent_boot` and `stock_mission_gen`, the generation of the
stock's sample (spec/world.md, "Airbase owner and stock": the parts restore separately).
A body without `stock_agent_boot` reads `agent_boot` and `mission_gen` as both parts'
generation.

An entity body carries every field of its row in spec/world.md: for a group or static
its spec, order and revisions, lifecycle state, authority, lost policy, error, whether
it is removed, when (`removed_at_ms`) and whether by the expiry (`expired`), when it
became `dead` (`dead_at_ms`; a body without these reads them as absent), and the
reconciler's per-generation bookkeeping (spawned, with `spawned_rev`, the highest spec
revision a spawn of it resolved `applied` at in that generation, which a body without it
reads as its stored `spec_rev` when it has a last spawn, spec/world.md "Revisions";
spawn unknown; order sent; destroy failures; and for a dead static the generation its
ruin's spawn was written in and the generation DCS holds its dead object in, which a
body without them reads as absent); for a unit its spec, last observed state, death
fact, missing or removed mark, whether the agent reported that mark in an `OBJECT_GONE`
(only a reported mark outlives a mission generation, spec/world.md "Respawn gate"), and
DCS object ID. A group's body records whether it is a `group` or a `static`. A heliport
group's static body also carries its further units (`further`), each with its
`EntityId`, type, place, heading and further keys (spec/world.md, "Heliport groups"); a
body without the key has none. It carries the `EntityId`s of the further units a
revision dropped (`retired`), which still stand for the static until the next mission
load; a body without the key has none. A further unit has no `unit` row. A load refuses
a store whose further or retired IDs are at or past the next `EntityId`, are also a
group or unit, or are held twice.

An adopted group (spec/world.md, "Adopted entities") is a `group` row with state
`adopted` and `adopted_in`, the agent boot and mission generation it was adopted in. It
has no spec beyond its country, coalition, category, theater and label, no order,
options, components or lost policy, and `spec_rev` 0. `members` lists the units
adopted in it now, and a unit whose adoption ended until another unit is adopted in
the group. Its units are `unit` rows with their type, label, last observed
state, death fact or left mark, and DCS object ID, and no skill or further keys. Its
removal is the end of its adoption, so a removed adopted group's body needs no cause.
Flight state, speed and the sample stamp are not stored.

A `marker` body holds `kind` (`mark`, `drawing` or `menu`), `spec_rev`, `scope`,
`target`, `removed`, `removed_at_ms` and `removed_cause` (`expired` or `evicted`; absent
for the controller's). A mark adds `theater`, `x`, `y`, `z`, `text` and `read_only`; a
drawing `typed`, its typed shape (spec/world.md, "Drawings"), as a nested table of `theater`,
`color` and `fill` (four numbers each), `line_type` (the DCS value, 0 to 6), `text`,
`read_only`, `kind` (`line`, `polygon`, `arrow`, `text_box`, `quad`, `freeform`, `circle`,
`rectangle`, `oval` or `rounded_rectangle`), `points` (a list of north, east pairs: the
kind's points, or its one point or center) and the kind's sizes by their field names
(`font_size`, `radius`, `length`, `width`, `half_length`, `half_width`, `corner_radius`,
`heading`). The sidecar makes the drawing's DCS arguments from it at load. A drawing body with
`shape` and `args` in place of `typed` holds those arguments; it reads back typed where they
are a layout `PutDrawingRequest.shape` and `args` take, and is sent as stored. Each of them
holds `dcs_id` (absent for 0: an item DCS holds no
ID for), `rank` (absent for 0; the draw rank: the value of a counter of adds when an add of the item was
last sent, rising with every add the item is given; 0 for an item never sent), and `label`,
`layer` and `expires_at` when set. A menu item adds `parent`, `submenu` and `text`. A `layer` body holds
`visible`, and `expire_after_s` and `cap` when set. A `dcs_issue` body holds
`ordinal` (the order the boots began in, rising; the newest is the current boot) and `next`,
the next slot of the pool as decimal text (0 when none was given). A removed item keeps its
markup group's name though the markup group may have no row.

The journal holds the entries spec/world.md says are journalled, each with its `kind`
(`command`, `outcome`, `death`, `removed` with its `cause`, `controller`, `expired`,
`evicted` or `adoption_ended` (an entry without one is the controller's), `adopted` with
the unit and its group when the sidecar adopts a unit, `purged`, `layer` with its `name`
and whether it was `removed`, and so on), the entity it names (0 for none), the wall
time it was made and its fields. The journal is an audit trail: the sidecar appends to
it and never reads an entry's body back. An `inflight` row is inserted with the `command` entry that
sends it and deleted with the entry that gives its outcome, in the same transaction; it
is what a restarted reconciler reads to learn which commands it is owed a result for.

The checkpoint row holds `seq`, `at_ms` (wall time), `revision`, `model_time` and
`mission_gen` (the samples' model time and generation), `agent_boot` (the loaded
mission's agent boot; a body without it reads 0), and `achieved` (below). A new
checkpoint replaces it, with `seq` one more.

### Journal retention

The journal is bounded by time and by size, each from the active campaign's store. The
time limit, `journal_retention_days` (30 by default), above 0 deletes the entries older
than the retention. The size limit, `journal_max_mb` (1,024 by default), above 0 deletes
the oldest entries while the bytes of the bodies kept are over it; that is the running
count in `meta.journal_bytes`, so no pass scans the table. Either limit deletes an
entry. The delete runs when a campaign is activated, when the sidecar starts with one
active, and once an hour while it is active. A suspended campaign's journal is pruned
at its next activation. A finished campaign's journal is never deleted.

The cutoff is the earlier of now and the newest entry's `at_ms`, less the retention.
The delete takes the oldest entries in sequence order. The time limit takes entries up
to the first one inside the retention, so an entry whose time is out of order ends it
there; the size limit goes on past that entry until the bytes over the limit are
deleted. The journal stays contiguous. The newest entry is always kept, so the sequence
numbers go on from it after a restart. When the clock is behind the newest entry's
`at_ms` the time limit is skipped: a clock set back must not delete the journal. The
size limit still applies. A pass that deletes nothing for that reason logs a warning; with
the store off the skip is silent.

The delete runs in batches of at most 1,000 entries, one per driver step, with the
step's commit between two batches. A large backlog does not hold the writer.

With the store off (`[store] enabled = false`), the same limits delete entries from the
journal each store holds in memory, once an hour, except a finished campaign's. The size
is the bytes of each entry's body as the store file would encode it, kept as a running
count.

Markup group entries and the entries of a markup group replacement follow the same limits. A
replacement that changes nothing journals nothing.

`inflight` is not touched, and a restart needs nothing from the journal. A command
whose `command` entry was deleted and that has no outcome is still owed, and its
outcome resolves it.

A backup holds the journal and the entity rows as they were when taken: older backups
keep the rows of entities purged since. Older backups, and a `pre_migration`
backup kept outside `backup_keep`, hold deleted entries until those backups are
deleted. A delete does not shrink `store.sqlite`: the freed pages are reused by later
writes. A backup is made with `VACUUM INTO` and is compact. An author who wants the
full audit trail with retention on exports regularly (see "Export").

## Writes

The sidecar writes the store in one SQLite transaction at a time, so the file always
holds one state the sidecar had, never part of one.

**Group commit.** The driver commits at most once per step. During a step the
reconciler folds in what it read and decides its commands; the commands are written to
the inbound ring but held back from the agent. At the end of the step the sidecar
commits the events file, then the store, then lets the held commands through and
acknowledges the records it read. An API call that changes a store commits the same
way before it answers. So a command is on disk before it reaches DCS, a result or fact
read from DCS is on disk before the agent learns it was read, and a change the API
acknowledged survives a sidecar crash. A loaded mission goes to disk with the
transitions it causes.

A commit writes:

| Written | When |
|---|---|
| The journal entries made since the last commit, and the `inflight` rows they insert or delete | Every commit |
| Every group, unit or extension row whose spec, order, lifecycle, authority, policy, error, death, mark or object ID changed | Every commit |
| Every `marker` row that changed or was purged, and every `layer` row that changed or was removed | Every commit |
| Every `dcs_issue` row that changed or fell out of the newest 16 boots: few rows, all compared | Every commit |
| `meta.world` (with the desired airbase owners and warehouse stocks) and `meta.campaign` when they changed | Every commit |
| The idempotency rows of calls answered | Every commit |
| Positions and life: the sampled state | Only at a checkpoint |

A commit finds the changed rows from marks: a change to a group, or to one of its
units, marks the group, and the commit compares only the marked groups and their
members with what the file holds. A new store file and the first commit after a new
mission generation compare every row. A checkpoint compares the groups marked since the
last checkpoint, and their members, sampled state included. Debug builds compare every
row at every commit and checkpoint and fail when the marks missed one. A marker's
change marks its row the same way. Markup groups are few: every commit compares them all. The
commit that writes a `ReplaceMarkupGroup`, a cap's evictions or an expiry holds its rows, its
journal entries, its idempotency row and its commands in flight in one transaction, and
the marks are cleared only after it commits. The reconciler takes the DCS ID of a mark or
drawing add in the step that sends it: the pool's high-water mark and the item's `dcs_id`
are written in the same commit as the `command` entry that carries the ID, and the command
reaches DCS after it. A restart never gives an ID again that a command already sent or about
to be sent carried. A put, `PutMarkupGroup` or `ReplaceMarkupGroup` that needs slots the pool lacks
(spec/world.md, "DCS IDs") is refused before any write.

A checkpoint is a commit that also writes every row whose sampled state changed, and
replaces the checkpoint row. Neither a commit nor a checkpoint reads the rows nothing
changed, so their cost does not grow with the entities a campaign keeps. It is taken every `checkpoint_s` while the campaign is
active, skipped when the store revision did not move since the last one, and taken at
suspend and finish and at a clean stop. `Campaign.last_checkpoint` shows the last one.

Writes happen on the driver thread, under the hub lock. A write that fails stops the
sidecar through its panic path (spec/errors.md, `UNAVAILABLE`): the sidecar never lets a
command through it could not journal, and never answers a call whose change is not on
disk.

What each failure loses:

| Data | Written | Lost if DCS crashes | Lost if the sidecar crashes |
|---|---|---|---|
| Specs, orders, components, extensions | in the step or call that changes them, before any command that carries them reaches DCS and before the call answers | nothing | nothing |
| Results, deaths, removals, revivals | at the end of the step that reads them, before the agent learns they were read | what DCS did in its last frames before the crash and had not yet written | nothing: unacknowledged records are read again |
| The desired warehouse stocks | in the call that sets them, before it answers, or at the end of the step that reads a DCS change or an applied `WAREHOUSE_ADJUST` result | a change DCS made that no sample read yet; read again from the agent | nothing: unacknowledged records are read again |
| Positions and life | every `checkpoint_s` | up to `checkpoint_s` | up to `checkpoint_s`; read again from the agent |
| Events | at the end of the step that makes them, before they are published | nothing published | nothing published |
| Effects | journalled as sent | may or may not have applied; never sent again | never sent again |
| Owed mission load | in the activation's or the reload's commit (with a checkpoint for a reload); cleared in the commit that journals its outcome | nothing | sent again at start if it never reached DCS |

### A crash between the two commits

The events file commits before the store. Each event made from an agent record carries
that record's identity (agent boot and record number) in its row. The store keeps the
last agent record it folded in (`meta.world`); the sidecar acknowledges records to the
agent only after both commits, and after a restart the agent's link delivers again
every record it was not told was read.

- A crash before the events commit loses nothing: both commits are missing, and every
  record of the step is read again.
- A crash between the commits leaves the events of the step in the events file and its
  facts out of the store. The records are read again: their facts are folded in, and an
  event whose record identity is already in the events file is not appended again.
- A crash after the store commit, before the acknowledgment: the records are read
  again, and a record at or below the store's last folded record is dropped.

So each fact is folded in once and each event is recorded once, whatever the crash
point.

### Achieved periods

The agent samples positions, vitals and warehouse stock in tiers whose
period stretches when the frame budget is short (spec/sampling.md). A value read in a
starved tier can be much older than its target period. The checkpoint therefore
records, per tier, the period achieved at that moment, in seconds, next to the target.
A restore that uses a checkpointed value can tell how old it may be.

`achieved` is a list of `{tier, target_s, achieved_s}`, where `tier` is `position`,
`vitals`, `warehouse` or `enumeration`, the field names of the API's
`SampleRates`. `Campaign.last_checkpoint` shows the checkpoint as a `CheckpointInfo`:
`taken` from `at_ms`, `sim` from `model_time` and `mission_gen`, and `achieved` from
the achieved periods; the targets are not shown.

## Opening a store

1. Read `meta.schema`. A version newer than the sidecar's is refused: the sidecar does
   not open the campaign and reports the version it found.
2. An older version is migrated (below).
3. Load `meta`, the entities, the extensions, the markers, the markup groups, the `inflight`
   rows and the checkpoint row into memory. The journal is not read. A tombstone is not an extension: it sets the
   name's revision floor and the agent's pending removal, so `EXTENSION_REMOVE` is sent
   until the agent confirms it.
4. Copy the idempotency rows younger than `idempotency_keep_h` into the server store's
   key index (below).

The open refuses a store whose markers break the rules spec/world.md sets: a marker ID
at or past the next `EntityId` or also a group or unit; a label or `dcs_id` held by two
live marks or drawings (any number may hold 0); a `rank` held by two live marks or drawings
(any number may hold 0); a mark's or drawing's `dcs_id`, live or
removed, other than 0 and outside the pool (2^30 to 2^31 - 1); a `dcs_issue` row
with a next slot past the pool's size; a live item whose markup group has no row;
a menu item whose parent is not a menu item; a label or a markup group name
out of its limits; a markup group with a cap of 0; a campaign model time that is not
finite or is negative. A menu item has no `dcs_id` or `rank` and skips the ID checks.
The draw counter is rebuilt as the highest `rank` any row holds, removed rows included. The label
index is rebuilt from the live rows. The current agent boot is the `dcs_issue` row with the
highest `ordinal`, and its next slot is the stored mark, raised to one past the
highest `dcs_id` any row holds, removed rows included, so no ID DCS may hold is given again.

The spatial grid and the change list a watch resumes from are not stored. The grid is
rebuilt from the units' last positions. A watch that resumes from before the open gets
a resync (spec/errors.md).

`meta.world` records whether the store is open: true from an open, false after a
clean close (suspend, finish, a clean stop). An open that finds it true follows an
unclean stop: the store revision may have been handed out past the last write, so the
open moves it forward by 2^32 and writes that at once. A revision handed out before the
stop is never handed out again, and a watch that resumes from one gets a resync.

A new store file is made under a temporary name, filled in one transaction (tables,
`schema`, `campaign_id`, the record and an empty world), flushed and renamed into
place. A crash leaves either no file or a whole one.

## Schema version and migration

The schema version is a number, one more at each change to this document's tables or
bodies that an older sidecar would read wrongly. A migration is a list of steps, one
per version. Each step keeps its own decoder for the version it reads, frozen when the
step is written: a later change to the current decoders never changes what an old step
reads. On open, a store at version N below the current version M:

1. Is backed up (below) with reason `pre_migration`, whatever the backup schedule,
   unless the newest complete backup already has schema N and the store's current
   revision. Listing campaigns reads each store's record and version without opening
   it, so it migrates nothing.
2. Has steps N+1 to M applied in one transaction, and `meta.schema` set to M in it.
3. Is opened.

A step that fails rolls back the transaction: the store stays at version N, the backup
is kept, and the campaign is not opened.

| Step | What it does |
|---|---|
| 2 | Creates the `marker`, `layer` and `dcs_issue` tables, empty |
| 3 | Creates the `mission_file` table, empty. A next mission in `meta.world` without the new keys reads as before |
| 4 | Changes no table: no table of the store holds a player key. It marks the version from which a campaign's event history names players by ucid. The history is a file of its own, rewritten at load ("Event history"). From this version an `entity` body may have state `adopted` and `adopted_in`, and the journal may hold `adopted` entries and `adoption_ended` removals, which an older sidecar cannot read |
| 5 | Creates the `mission_source` and `airbase` tables, empty, and drops `template`. In `meta.campaign` it removes `theaters` and sets `theater` to the first of them, and the record names no mission file: its state is kept, and an activation of it is refused (`MISSION_FILE_REJECTED`, `names no mission file`). In `meta.world` it removes `shell_slot` and `owed_load`: a load owed to no mission file is not sent. The `loads`, `generations` and `clock_reached_ms` keys are absent in a schema 4 body and read as empty, and a `loaded` without `mission` and `by_load` reads as no file name and false. The `pre_migration` backup keeps the templates. |

There is no downgrade. A sidecar of schema 2 refuses a schema 3 file, as it refuses any
newer version. The way back is to restore the `pre_migration` backup, which loses every
change made after the migration. Migrating the author's components is the
author's step, run through the Extension service after the platform's steps; the
campaign record keeps each component schema's version for it.

## Backups

A backup is a consistent copy of the store, taken with SQLite's `VACUUM INTO` through a
connection of its own, on a worker thread: the driver starts it and goes on stepping,
and collects the result in a later step. `BackupCampaign` answers when the worker is
done. The copy is flushed to disk before its `backup.txt` is written and flushed. A
backup is taken every `backup_interval_h` while the campaign is active (reason
`scheduled`), on request through the API (`manual`), and before a migration
(`pre_migration`). Suspend and finish take none: their final checkpoint is in the store
itself. One backup of a campaign runs at a time; a request while one runs waits for it.

A scheduled backup that fails is logged, naming the store that failed and, when SQLite
failed, its extended result code, and is taken again one interval later. One skipped for
low free space (see "Free space") counts as failed. `GetServerStatus` reports, since the
sidecar started, when the last scheduled backup that succeeded was taken
(`last_backup`), when the last one that failed was due (`last_backup_failure`), and why
(`backup_error`). A failed backup does not change the health verdict or the health
command's exit code, as low free space does not: a watchdog must not restart DCS for
it.

No file operation of the store needs a temporary file: backups, the read copy, the
export, a restore, the journal's, the event history's and the idempotency keys'
retention and the purge run on a host with no writable temporary folder, such as a
container image with none run as a user.

Retention: after each backup the sidecar keeps the newest `backup_keep` scheduled and
manual backups of the campaign and deletes the older ones. It keeps, in addition, the
newest `pre_migration` backup of each schema version, outside `backup_keep`; older
`pre_migration` backups of the same version are deleted. A backup's number counts up
from 1 and is never reused in the folder, so a deleted number does not come back.

There is no restore call; a backup is restored offline (see "Restore a backup").

The event history is not copied into each backup: `backups/events.sqlite` is one copy,
extended at each backup with the events it lacks (`INSERT ... WHERE seq > ` its newest
sequence number). Events the retention deleted from the history since are deleted from
the copy too, so `backup_keep` does not multiply the history. The copy's `meta.bytes`
(below) is the sum over its own rows: it is removed before the extension, which runs
outside a transaction, and written in the transaction that deletes the copy's old rows.
A copy stopped between the two has no `bytes` and gets it at its next open.

## Event history

`events.sqlite` holds a campaign's events:

| Table | Columns | Rows |
|---|---|---|
| `meta` | `key TEXT PRIMARY KEY`, `value BLOB` | `format` (1, a number), `campaign_id` (decimal text; 0 for the server log), `package` (the Protobuf package of the bodies, `nanoprobe.v1alpha1`), `bytes` (decimal text: the bytes of the bodies of the event rows; written in the transaction that adds rows and in the one that deletes them, except in the backups' copy (see "Backups"); a file without it gets it at open, from one sum over the table), `player_ids` (`ucid`: the bodies name players by ucid; a file made now has it, and a file made before has none until the rewrite below) |
| `event` | `seq INTEGER PRIMARY KEY`, `wall_ms INTEGER`, `source TEXT`, `body BLOB` | One per event |

`source` names what the event was made from, so an event made again after a crash is
not logged twice. It is unique where it is not null:

- An event made from an agent record: `<agent boot>:<record number>` for the record's
  first event, and `<agent boot>:<record number>:<i>` for its event at index `i`
  (from 1) when one record makes several. A record's events are logged in one
  transaction, so the first one's key stands for all of them. The event's
  `Stamp.agent_boot` is the key's boot, set when it is logged and when it is read
  back, so a body stored without the field reads it too (spec/records.md, "Stamps").
- A route event (spec/world.md), which the sidecar makes again from samples read
  again: `route:<group EntityId>:<order revision>:<waypoint index or end>`.
- Any other event the sidecar makes: null.

A file without `player_ids` holds bodies that name players by the keyed hash that came
before the ucid (a campaign made by a sidecar of schema 3 or below, the server log of
a sidecar before the server store's schema 2, or a copy of either). The sidecar rewrites
the player fields of every body in one transaction when it loads the file: `WorldEvent`
initiators, targets and launch players, `PlayerEvent`, `AuthorEvent`, `MenuEvent`, `LoadoutEvent` and
`ModerationEvent`. Each key becomes the ucid `legacy_player_key` pairs it with, and the
transaction sets `player_ids`. A key with no pair stays as it was; the sidecar counts
those and logs the count once for the file, never a key. A backup copy of the file keeps
the file's own mark and starts again when the source was rewritten since the copy.

Sequence numbers grow by one from row to row. The driver commits the events of a step
in one transaction before it publishes them (above), so a number a client has seen is
on disk and is never given to another event. The Events service reads rows by `seq`.

The event history is bounded by time and by size. The time limit,
`event_retention_days` (90 by default), above 0 deletes the events older than the
retention: the cutoff is the earlier of now and the newest event's `wall_ms`, less the
retention. The size limit, `events_max_mb` (1,024 by default), above 0 deletes the oldest
events while the bytes of the bodies kept are over it; that is the running count in
`meta.bytes`, so no pass scans the table. Either limit deletes an event. The delete runs
at open and once an hour, and takes the oldest events in sequence order, in batches of
at most 1,000, one per driver step, with the step's commit between two batches. The time
limit takes events up to the first one inside the retention; the size limit goes on past
that event until the bytes over the limit are deleted. The newest event is always kept,
so the sequence numbers go on from it after a restart. When the clock is behind the
newest event's `wall_ms` the time limit is skipped: a clock set back must not delete the
history. The size limit still applies. A pass that deletes nothing for that reason logs
a warning, once a pass for each log. A finished campaign's
history is not deleted. With the store off, the same limits delete events from the logs
held in memory, once an hour, by each event's encoded size. The server event log keeps
its time limit only. The Events service serves the log from the first sequence number it
still holds; a request to read on from before it, whether the time limit or the size
limit deleted it, is refused with `SEQUENCE_EXPIRED` (spec/errors.md).

## The server store

`server/store.sqlite` holds what outlives a campaign. It is built as a campaign store:
`meta.schema`, migration, backups and the same `lv` bodies.

| Table | Columns | Rows |
|---|---|---|
| `meta` | `key TEXT PRIMARY KEY`, `value BLOB` | `schema`; `epoch`, the command epoch (spec/commands.md); `open`, as a campaign store's |
| `player` | `ucid TEXT PRIMARY KEY`, `body BLOB` | One per ucid the server has seen (spec/world.md, "Players") |
| `legacy_player_key` | `key TEXT PRIMARY KEY`, `ucid TEXT` | The pairs of the keyed hash that named players before the ucid did, kept by the migration to schema 2 and by `players.json`. They rewrite the keys an events file still holds ("Event history"). Empty on a store made at schema 2. |
| `idempotency` | `key TEXT PRIMARY KEY`, `at_ms INTEGER`, `campaign INTEGER`, `request_hash BLOB`, `response BLOB` | One per changing call answered: for a call on no campaign, the whole answer; for a call on a campaign, the index (`campaign` set, `request_hash` and `response` null) |
| `extension` | `name TEXT PRIMARY KEY`, `body BLOB` | Server-scoped extension data, by name |
| `deleted_campaign` | `id INTEGER PRIMARY KEY`, `at_ms INTEGER` | One per campaign deleted through the API, so its tag is never given again (spec/world.md, "Names") |
| `dcs_issue` | `boot INTEGER PRIMARY KEY`, `next INTEGER` | At most one row: the agent boot the last campaign closed in, and the next slot of the shared pool of DCS mark IDs it left. A file without the table gains it at open. |
| `play_copy` | `name TEXT PRIMARY KEY`, `body BLOB` | One per mission file name (the key is the name in lower case: names that differ only in case are one) a load has written a play copy for ("Writing a play copy"). The body holds `copy` (`a` or `b`), the play copy DCS may hold for that name, and `campaign`, the ID of the campaign that wrote it, decimal text. A load, or one sent whose outcome is unknown, left in flight, or dropped by a suspend, replaces it. A file without the table gains it at open. |

A DCS process has one pool of mark and drawing IDs, and the shim's process mark covers every
campaign the process runs: a campaign switch frees no ID. So the campaigns of a boot share one
mark. A campaign keeps its own mark committed with its commands (the `dcs_issue` row of its
store). Its closing transaction (suspend or finish) writes the server store's `dcs_issue` row
first, as it writes an idempotency index row: the campaign's current agent boot and mark, never
lower than the row's for the same boot; the row of another boot is replaced. When a campaign
activates, its store takes the server row's mark for that boot, now if the store is in that
boot and otherwise when it begins it, so its first add takes an ID above every earlier
campaign's. A boot that began with no row, or a campaign that ended without its closing
transaction (a crash), leaves the row lower than the shim's mark. The shim then refuses the
campaign's first add, `DCS_REFUSED` with the message `id <ID> at or below the process mark <N>`
(spec/commands.md); the reconciler raises the campaign's mark past N (past the refused ID when
the message names none) and sends the add once more under a fresh ID. A second such refusal at
the same revision is final.

The command epoch is written before any command of the new epoch reaches DCS. It
grows across a campaign switch and a sidecar restart.

The server event log is `server/events.sqlite`, laid out as a campaign's, with
`campaign_id` 0 and its own sequence numbers. `server_log_days` is its retention, by
the rule above.

A player's ucid is the same in every campaign of the server. An existing
`players.json` in `[store] dir` (written before the server store) is read once into the
server store and renamed `players.json.migrated`: its ucids become players, its pairs go
to `legacy_player_key`, and its secret is not kept.

The server store's schema is 3. Step 3 creates the `play_copy` table, empty. Step 2 makes `player` hold one row per ucid (`ucid TEXT
PRIMARY KEY`, `body BLOB`), taken from the ucid column of the rows it held, copies the
key-to-ucid pairs to `legacy_player_key`, and drops `player_secret`. The store is backed
up before the step, as a campaign store is.

The `server` folder is made with mode 0700 on Linux and macOS, and set to it at every
open: it holds ucids and their backups.
`players.json.migrated` is set to mode 0600 before it is renamed and is kept as the
record of the migration. Nothing in the `server` folder, `players.json` or
`players.json.migrated` is ever put in a diagnostics bundle or a campaign backup.

## Idempotency keys

A changing call's key (spec/errors.md, "Idempotency") is written with its change:

- A call that acted on a campaign writes its `idempotency` row in that campaign's
  store, in the same transaction as the change; a call that suspends or finishes the
  campaign writes it in the closing transaction. The server store's index row (`key`,
  `at_ms`, `campaign`) is written before that transaction. An index row whose
  campaign store never got the key finds nothing, and the repeat runs as a new call.
- A call on no campaign writes its whole row in the server store.

A repeat looks in the index, then in that campaign's store; with no index row, in the
store of the campaign the call names, or the active one. A finished campaign's store
is read for it without being opened. When a campaign's store is opened, its rows
younger than `idempotency_keep_h` are copied into the index. A stored key older than
`idempotency_keep_h` is forgotten: the repeat runs as a new call. Rows older than
`idempotency_keep_h` are deleted from every open store once an hour.

## Size

What a long campaign keeps is bounded by time, and the journal and the event history
also by size: removed entities by `removed_keep_h`, dead groups by `dead_keep_h`
(spec/world.md, "Removal" and "Expiry"), the journal by `journal_retention_days` and
`journal_max_mb`, the event history by `event_retention_days` and `events_max_mb`,
idempotency keys by `idempotency_keep_h`. Ruins a controller makes and never removes are kept, by design
(spec/world.md, "Ruins"). `GetServerStatus` reports the active campaign's size in
`store_size`:

| Field | What |
|---|---|
| `groups_live`, `groups_dead`, `ruins`, `awaiting_purge`, `units` | Rows held: groups and statics neither dead nor removed; dead groups, which expire; dead statics not removed; removed entities whose rows are kept; unit rows |
| `oldest_removal` | The removal time of the oldest entity awaiting purge |
| `journal_rows`, `oldest_journal_entry`, `event_rows`, `oldest_event` | The journal and the event history kept, and the time of the oldest of each |
| `journal_bytes`, `event_bytes` | The bytes of the journal's entries and of the events kept, the numbers `journal_max_mb` and `events_max_mb` are compared with |
| `store_file_bytes`, `events_file_bytes` | `store.sqlite` and `events.sqlite` with their WAL files; 0 with the store off |
| `purged`, `expired`, `purged_deaths`, `orphan_destroys` | Since the campaign's store was opened (its activation, or the sidecar's start with it active; with the store off, since the campaign was made): entities purged, dead groups expired, late deaths dropped for purged units, drift destroys of objects of entities the store does not hold |
| `work_set` | The groups in the reconciler's work set: those the plan has something to do for. The plan also visits every group with an object bound. |

## Campaign operations

What each operation of the Campaign service does to the files:

| Operation | Files |
|---|---|
| Create | `CreateCampaign` names the campaign's mission file by its file name in `[missions] dir` ("The campaign's mission"). The sidecar reads the file and checks it ("The last good copy"): a name that is not a plain `.miz` file name, a file that is missing or cannot be read, a file that fails a check, and a file name that a campaign that is not finished names are refused before the folder is made, and so is a call that activates while a load the sidecar sent awaits its generation (spec/errors.md). Then a new folder with its store (the campaign record with its file name and the file's theater, state `suspended`, or `active` when the call activates it, the file's bytes as the last good copy, and an empty world) and its events file. With no clock given, the campaign's clock is the file's date and start time. |
| Activate | A finished campaign is refused (`FAILED_PRECONDITION`) before anything is opened or migrated, and so is a campaign that names no mission file, as one an older sidecar made, and so is an activation while a load the sidecar sent awaits its generation (in flight, or `APPLIED` with its generation not begun; an owed load not yet sent, one waiting under `copy_held` included, does not refuse it: the suspend clears it). The campaign's play copy is built and written first ("The campaign's mission"), from the operator's file, or the target's last good copy when the file fails a check ("The build"), with the target's parameters, files and clock, which the build reads from a read copy as in "Reading a campaign that is not open" (migrated if older); a play copy that does not build (with `[missions] dir` or `dcs_dir` empty it does not build, and the message names the key) is refused before anything is created, suspended, opened or sent: the active campaign stays active. A play copy that cannot be written for a reason other than a refused rename (disk full, permission) is refused after the active campaign's groups are captured; nothing is suspended, opened or sent. A refused rename of both copies means something holds them (DCS holds the one it runs) and refuses nothing: the call commits the owed load with the build kept in memory and answers, and the write is tried each second under `copy_held` ("Writing a play copy"). The active campaign, if any, is suspended first. Then the target's store is opened (and migrated), and its state is set to `active` with the clock the build read written into the record, in the same commit as the owed load, and its mission loaded: the load is owed in `meta.world` from the activation's commit, before the call answers, and the `MISSION_LOAD` is sent once the agent is attached and knows the campaign. The commit that folds in its result clears it: `APPLIED` clears it; `NOT_SENT` keeps it owed and it is sent again with the same file; any other outcome is logged and clears it and sets `load_failed`. The store records the load's agent boot when it is sent and its generation when the generation begins ("The load at every DCS start"). The status reason `load_owed` holds until the load's generation begins or the load fails. If the open fails, no campaign is active. Exactly one campaign is active per DCS instance. |
| Reload | `Reload` on the active campaign. Refused before the capture: no active campaign, `load_owed` holding (a load is owed, in flight, waiting under `copy_held`, or applied with its generation not yet begun), and a play copy that does not build (with `[missions] dir` or `dcs_dir` empty it does not build, and the message names the key). A play copy that cannot be written for a reason other than a refused rename (disk full, permission) is refused after the capture: the groups are captured, and nothing is suspended, opened or sent. A build that an `UpdateMission` landing during the capture makes fail is refused the same way, after the capture. A refused rename of both copies means something holds them (DCS holds the one it runs) and refuses nothing: the call commits the checkpoint and the owed load with the build kept in memory, and the write is tried each second under `copy_held` ("Writing a play copy"). The driver captures every group DCS holds, as Suspend does; then builds and writes the play copy, and commits a checkpoint and the owed load together. The call answers `PENDING`; the load then runs as an activation's does, with the same hold on work. A `Reload` is also how a controller brings the campaign's mission back after someone else loaded another mission. |
| Suspend | The driver captures every managed group and static DCS holds (`CAPTURE`; never an adopted group, spec/world.md "Adopted entities") and waits up to `result_wait_s` for the results, which the store takes as they arrive. Then it tells the agent there is no active campaign (`CAMPAIGN` 0), writes the campaign clock into the record, takes a final checkpoint, sets the state to `suspended`, clears an owed mission load, and closes the store cleanly. DCS keeps running whatever it has, unmanaged. A repeat of the call under its answered key captures nothing. |
| Finish | As suspend, with state `finished` and the outcome record. A finished store is read-only: it is never activated or migrated again, only read. A finished campaign releases its mission file name: a new campaign may name the file. |
| Backup | A backup with reason `manual` (`BackupCampaign`), refused under "Free space". `ListCampaignBackups` reads the folder without opening the store. |
| Export | `ExportCampaign` streams the campaign's store and event history as JSON lines (see "Export"). It reads the files and makes no copy. |
| Delete | `DeleteCampaign` (admin), with the campaign's name to confirm, on a campaign that is not active and has no backup running: its store is closed and its folder removed. Its play copies are removed too when no other campaign that is not finished names its file name. The copy the server store's record names as the one DCS may hold for that file name ("Writing a play copy") is never removed; the other is. The removal does not depend on the operating system refusing a delete. A copy whose removal fails is logged and left. The operator's file is never removed. Never automatic. |

A switch of the active campaign (`ActivateCampaign`, or `CreateCampaign` that
activates) captures and suspends the active one as Suspend does.

### Sidecar start and stop

At start the sidecar takes the lock, opens the server store, and lists the folders. It
removes the read copies under each campaign's `.read/` and the temporary files in
`[missions] dir`'s `.nanoprobe/a/` and `.nanoprobe/b/` that a stopped sidecar left. It
reads each campaign's record and checkpoint without opening its store, and opens its
events file, applying the retention. A folder whose store or events file cannot be read
is skipped; its ID is never given to a new campaign, and its mission file name counts as
named until the folder is deleted or reads again. Only the server store's play copy record
of a file name ties it to such a campaign, so a campaign that never wrote a play copy
is not found, and its file name can be taken. A campaign whose record is `active`
was active when the sidecar stopped: its store is opened and it is the active campaign
again. If its `meta.world` owes a mission load that was never sent (no command named),
it is sent once the agent is ready. If the owed load names its command and that command
is in `inflight`, the sidecar waits for its result and never sends it twice. If the
command is not in `inflight`, the load is logged, ends `load_owed` and sets `load_failed`.
A clean stop keeps an owed
load. More than one such campaign stops the start.

**The load at every DCS start.** With a campaign active, the sidecar's first attach to an
agent boot that has no recorded load of the campaign's mission owes a load of it,
whatever mission DCS started and whether or not players have connected. The store
records the agent boot of every load of the campaign's mission the sidecar starts for
that boot (an activation, a `Reload` or a start load: sent, or failed to build or be
written), whatever its outcome, with the agent's `mission_gen` when the load is sent. It
records each load's outcome (applied, or failed with its cause) beside them, and at the
sidecar's start the status reasons (`load_owed`, `load_failed`) are derived from these
records. The
load's generation is the next generation in the same agent boot after that one, whether
the sidecar sees its `LIFECYCLE` `LOADING` after the load's `APPLIED` or first attaches
while it runs. A first attach to a boot that already
has a recorded load owes none, so a sidecar restart inside one DCS process owes none. If
DCS has no mission at start (no boot mission and no generation), the start load is still
sent at the first attach once the agent is ready. Whether a dedicated server with no
mission running takes a `net.load_mission` is UNVERIFIED; after `net.stop_game` it did
not (LIVE, Wine, docs/results/2026-12-02-mission-file-rewrite.md). Such a load ends
`load_failed` by the 60 s rule. With `[missions] dir` or `dcs_dir` empty, the start load
does not build: it ends as `load_failed`, which names the empty key. A
load owed and never sent when a new boot is attached becomes that boot's start load, and
a load whose agent boot ended before it applied (DCS died with it in flight, so its
outcome is `UNKNOWN`, spec/commands.md "After DCS dies") is replaced by the new boot's.
A load whose agent boot ends after its `APPLIED` and before its generation begins ends
`load_owed` without `load_failed`, and the new boot's start load replaces it.
The load is built and written as an activation's is ("The campaign's mission"),
and the `MISSION_LOAD` is sent once the agent is ready. It is the only load the sidecar
makes on its own. With no campaign active the sidecar loads nothing, and it never starts,
stops or restarts DCS.

`load_owed` holds until the load's generation begins or the load fails. Every load the
sidecar sends (an activation's, a `Reload`'s, the start load) ends the same way: one that
does not build, cannot be written, is refused or rejected, or brings no `LOADING` within
60 s of its `APPLIED` (the time DCS takes to start a load, not to finish one; the
sidecar's own choice; the longest wait from the request's return to `LOADING` was 2.2 s, an
upper bound of `APPLIED` to `LOADING` (LIVE, Wine,
docs/results/2026-12-03-campaign-mission-live.md); the 60 s restarts at the
sidecar's attach for a load applied whose generation has not begun), or is owed with its command
not in `inflight` at the sidecar's start, is logged and ends `load_owed`, and the status
reason `load_failed` (spec/errors.md) names the cause. While another mission or none
runs, the clock is the record's, and `NextMission.start` stays set. A generation that a
failed load's `MISSION_LOAD` began (the next in the same agent boot after its
`mission_gen`) is still the campaign's mission: it clears `load_failed`, and the clock
and `NextMission.start` behave as for a load whose generation began in time.
`load_failed` clears when a new
load of the campaign's mission is owed, or when the campaign stops being active.
`copy_held` clears when the write lands or when the owed load ends. A sidecar that
starts with an owed load it never sent builds the copy again with the start the load
carries, and writes it unless the copy the load names already holds the build's bytes. The
load is tried again only at a `Reload`, an activation or the next DCS start. An `active`
campaign that names no mission file is opened, owes no load, and reports `file_rejected`
(`names no mission file`).

**No work outside the campaign's mission.** A generation is the campaign's mission when
`LIFECYCLE.mission`, without its folder, is the campaign's file name, and either a load
the sidecar sent began it, or it began in the same agent boot directly after a generation
of the campaign's mission with no other mission between, with the start of the running
play copy (an administrator's restart of it). A generation that is the first of its agent boot and that no load the
sidecar sent began, the boot mission, is never the campaign's mission, even with a
matching name. The store records the agent boot and generation of each generation that
counted as the campaign's mission. "Directly after" means exactly one more than a
generation the store recorded as the campaign's mission in the same agent boot
(generations count up by one at each load within an agent boot, spec/world.md). A
generation whose predecessor the store did not record as the campaign's mission (the
sidecar was down for it, for example) is another mission: `other_mission` and its
`OTHER_MISSION` event; the reason holds until the generation of a load of the campaign's
mission begins (a `Reload`, an activation or the next DCS start). At a new agent boot's
first attach, `other_mission` from the previous boot clears; while the new boot's start
load is owed, only `load_owed` holds. The record carries no folder (ADR 0057), but it
carries the start the generation runs with (`LIFECYCLE.start_*`, spec/records.md): a
restart of the running play copy runs with that copy's start, so a generation that no
load the sidecar sent began, directly after the campaign's mission, with the campaign's
file name and another start (the operator's own file, for example) is another mission. A
generation a load the sidecar sent began is the campaign's mission whatever its start.
"The same start" is less than one second from the start the store records for the running
copy. When the agent reports the start as unknown, or the store records no start for the
running copy, a generation with the campaign's file name
directly after the campaign's mission is read as a restart. When a load sent while a generation of the campaign's mission
runs fails, that generation is the campaign's mission again: work resumes, and the clock
is its start plus its model time.

While the campaign's mission does not run (a load is owed, between its `APPLIED` and the
new generation, and after anyone else loads a mission, such as an administrator in the
web GUI) the reconciler spawns, destroys and sets nothing: no entity materializes; a
live entity stays live until the generation changes, and then follows spec/world.md,
"Lifecycle": `virtual` when the new generation is not the campaign's mission,
`materializing` when it is; and no
spawn, destroy, order, capture, owner, stock, marker or menu item is sent. Samples taken
then are not play: they change no last known value and no desired value, and are not
journalled as facts. `Capture`, `Materialize`, `DoEffect`, `InvokeLua` and `EvalLua` are
refused with `MISSION_NOT_LOADED` (spec/errors.md), and so is every effect that sends
to DCS (`DoEffect` carries them all). `AdjustWarehouseStock`, `SendMessage` and the mark
clear send at once and store nothing: they answer `UNAVAILABLE` `DCS_NOT_READY` until the
campaign's mission runs. Every other call that changes the world is stored and takes
effect once the campaign's mission runs. `SendChat`, `Kick`, `Ban`, `Unban` and `ListBans` need only
an attached agent. The
sidecar still reads players, events and health. The status reports the reason
(spec/errors.md, "The campaign's mission"). It loads the campaign's mission again only
at a `Reload`, an activation or the next DCS start.

**The mission event.** A `MissionEvent` has kind `OTHER_MISSION` (the file name DCS runs
and the generation), emitted when a generation of a mission that is not the campaign's
begins (the boot mission emits none while its start load is owed or in flight, and a
sidecar that attaches after a generation began emits the event for it if it has not been
emitted for that agent boot and generation), or `CLOCK_REWOUND` (the file name DCS runs, the clock reached and
the start the generation runs with), emitted when a restart of the campaign's mission
begins ("A clock that went back": the running play copy loaded again). When a
start load fails while the boot mission runs, the boot mission then sets `other_mission`
and emits its `OTHER_MISSION` event, once. When an activation's load fails, the
generation that runs (not the new campaign's mission) does the same. The sidecar emits at most one per agent boot
and generation. It is recorded in the active
campaign's history, and it passes every event filter as gap and lifecycle events do.

A store is opened when a call first names its campaign, to read or to change it, and
when it is activated. It stays open until the campaign is suspended or finished. Every
open of a store writes it (it marks the store open), so an open that is not followed by
a close counts as an unclean stop. A clean stop of the sidecar closes every open store;
the active one takes a checkpoint first and keeps its state `active`. A stop after a
panic closes nothing. A read opens no store (see "Reading a campaign that is not open").

### The campaign's mission

The operator makes the campaign's mission in the Mission Editor and saves it in
`[missions] dir` (spec/config.md); `CreateCampaign` names it by its file name. The
operator's file is the campaign's source, and the sidecar never writes it: the operator
may edit and save it at any time, while the campaign runs included. The campaign's
theater is the file's `theatre`, for the campaign's whole life (ADR 0057).

DCS holds the `.miz` it runs open for the whole mission and refuses every writer on
Windows, and every Wine process under Wine; it lets go of the file when another mission
loads or the mission stops, and reads the file from disk at every load (LIVE, Windows
and Wine, DCS 2.9.32.30490, docs/results/2026-12-02-mission-file-rewrite.md). So play
runs on two play copies with the campaign's file name, `[missions] dir/.nanoprobe/a/<name>`
and `.nanoprobe/b/<name>`, never on the operator's file.

**The build.** Each load (an activation, a `Reload`, the load at a DCS start) reads the
operator's file just before and checks it ("The last good copy"). A file that passes
becomes the last good copy; one that fails a check, or cannot be read, is not used: the
build uses the last good copy, and the status names the failed check. Another process
reads the `.miz` DCS runs under Wine (LIVE, docs/results/2026-12-03-campaign-mission-live.md,
section 6; UNVERIFIED on Windows). A read that fails is a file that cannot be read, so
the build uses the last good copy and the status reports `file_rejected`. Only a load replaces the
last good copy. The play copy is
the source with only these values changed, every other byte of every member kept, so a
value the campaign has not set keeps the operator's, and the operator's edits take
effect at the next load. "The mission's parameters" are the `NextMission` that
`UpdateMission` sets:

| Member | Value | From |
|---|---|---|
| `mission` | `date` (`Day`, `Month`, `Year`) and `start_time` | `NextMission.start` when set, else the campaign clock |
| `mission` | `weather` | `NextMission.conditions` merged over the source's ("Weather"), or `NextMission.weather` in place of it, else the source's |
| `mission` | `sortie`, `descriptionText`, `descriptionBlueTask`, `descriptionRedTask`, `descriptionNeutralsTask`, `maxDictId` | A key for each text `NextMission.briefing` sets ("Briefing text") |
| `mission` | `pictureFileNameB`, `pictureFileNameR`, `pictureFileNameN`, `pictureFileNameServer` | `NextMission.briefing_images` ("Briefing images") |
| `mission` | `forcedOptions` | `NextMission.forced_options` merged over the source's ("Forced options and coalitions") |
| `mission` | `coalitions`, and `coalition.<side>.country` | `NextMission.coalitions` ("Forced options and coalitions") |
| `l10n/<locale>/dictionary` | The text under each key | `NextMission.briefing`, in every locale the source holds and in `DEFAULT` |
| `l10n/DEFAULT/mapResource` | A key for each file and image that has none | The campaign's files and `NextMission.briefing_images` |
| `l10n/DEFAULT/<name>`, `l10n/<locale>/<name>`, `KNEEBOARD/IMAGES/<name>`, `KNEEBOARD/<type>/IMAGES/<name>` | The file's bytes, in place of the source's or added after its members | The campaign's files ("Mission files") |
| `warehouses` | `airports[<id>].dynamicSpawn`, `allowHotStart`; `unlimitedAircrafts` false, and `aircrafts = {}` when the airport has no `aircrafts`, where `dynamicSpawn` is true | `NextMission.dynamic_spawn`, by the airport ID in the source's `warehouses`; airports not named, and airports named with `enabled` false, keep the source's `unlimitedAircrafts`; airports not named keep every flag |

**The last good copy.** The store keeps the last version of the operator's file that
passed these checks, with when it was read and its SHA-256:

- it is a `.miz` (a zip archive) of at most 16 MiB with a `theatre` member, whose
  `mission` and `warehouses` parse with the members the build changes;
- its `theatre` is the campaign's theater;
- it places no group, unit or static whose name reads as a platform name (spec/world.md,
  "Names");
- every mission parameter still applies to it: each airport `dynamic_spawn` names is in
  its `warehouses`, each briefing image is a campaign file or in its `l10n/DEFAULT/`, and
  each country `coalitions` names is a DCS country. A number is a DCS country when
  the file's `coalitions` lists (`red`, `blue`, `neutrals`) hold it: the editor saves
  every country of its database into one of the three lists (ED-CODE:
  `MissionEditor/modules/Mission/CoalitionData.lua`, `loadCoalitions`, DCS 2.9.32.30490).

`CreateCampaign` refuses a file that fails a check. A backup, a restore and an export
carry the last good copy with the campaign's parameters; a read of a campaign that is
not active never opens the operator's file.
A restore of a backup that is not finished refuses when another campaign that is not
finished names the same file (compared without regard to ASCII case), or when the server
store's play copy record of that name ties it to a campaign whose folder does not read.
The restore reads that record through a read-only connection, and refuses when the server
store cannot be read.

**Writing a play copy.** A load writes the play copy DCS does not run: the server store
records, for each file name, the copy (`a` or `b`) DCS may hold, which is the last one
loaded, or one sent whose outcome is unknown, left in flight, or dropped by a suspend.
The copy is written to a temporary file in its folder, flushed and renamed over the
copy. The owed load names its copy, and a resend after `NOT_SENT` loads the file already
written. Under Wine a native Linux sidecar's rename is not refused while DCS runs the
file (LIVE, docs/results/2026-12-02-mission-file-rewrite.md), so the per-file-name
record is what keeps the copy DCS runs from being written; writing over it is harmless
there because DCS reads the file again at each load. On Windows a rename DCS refuses
means it still holds that copy: the other copy is tried, and with both refused the load
waits and tries again each second, and the status says so with the operating system's
error. Two campaigns that are not finished never name one file name (names that differ only in
case are one name), so they never share copies. The sidecar writes nothing in `[missions] dir` outside `.nanoprobe/`.

**Airbase owners and stocks** are not written into the file: the reconciler sets them
after the new mission starts, to their last known values (spec/world.md, "Airbase owner
and stock").

Dynamic spawn offers an airport only to a player of the coalition
`DCS.getAirdromesCoalition()` gives it, and offers the aircraft in its stock (ED-CODE,
`Scripts/UI/MultiplayerSelectRoleMap/MultiplayerSelectDynamicDialog.lua`; LIVE for a
stocked FARP, docs/results/2026-11-16-person-tests-2.md). The editor writes an empty
aircraft list, or none, for an unlimited airport (ED-CODE, `MissionEditor/modules/me_mission.lua`), and an
unlimited warehouse ignores a set (LIVE, E6). So an enabled airport's aircraft are
limited, and the controller sets its aircraft stock (`SetWarehouseStock`) and its owner
(`SetAirbaseOwner`). After a load, the restore of stocks sets its aircraft to the last
known stock (spec/world.md, "Airbase owner and stock"). The owner `SetAirbaseOwner` sets
is the coalition `getAirdromesCoalition` gives (LIVE, docs/results/2026-11-17-person-fixes.md).
Limited aircraft also limit what AI spawned
at that airport by the mission can use. Munitions and fuel keep the source's flags.
Units placed in the operator's file stay unmanaged (spec/world.md, "Managed and
unmanaged").

**The mission's parameters.** `NextMission` is kept in `meta.world`. `UpdateMission`
sets the fields its field mask names, each whole: a path named with its field absent
clears the field, so it keeps the source's value again; an empty mask replaces the whole
`NextMission` with the one given. The paths are the field names of `NextMission`
(`start`, `weather`, `conditions`, `briefing`, `briefing_images`, `dynamic_spawn`,
`forced_options`, `coalitions`); any other is `INVALID_FIELD` (`update_mask`).
`GetMission` reads the stored `NextMission`, of any campaign, with no lease. Each takes
effect at the next load ("When the content takes effect").

**The campaign clock is DCS's.** The clock is the start written into the play copy DCS
runs plus the model time since the first sample of that copy's generation, counted from
each new generation, not from each agent boot. While the campaign's mission does not run
(a load owed or in flight, between its `APPLIED` and its generation, and while another
mission or none runs, after a failed load included) the clock is the one in the campaign
record and does not advance. Suspend, finish, checkpoints and every play copy build
update the record. Every load carries the clock as its start, unless
`NextMission.start` is set: that start is used once, it stays set until a generation of
the load begins, and the clock takes it then; a load that does not begin a generation
leaves it set for the next load. A load's build puts the clock reached into the record,
and the play copy carries that clock as its start, or `NextMission.start` when it is
set. When the load's generation begins,
`NextMission.start` is cleared if it equals the start the copy carried (the load's
record keeps that start); a start set after the build stays set for the next load. The clock is the copy's start plus the generation's model time, counted from that
generation's first sample. A write retried under `copy_held` keeps the build's start.
Samples in the window before the generation are not play, so no play time is lost. When
DCS starts another mission, the clock reached before it is written to the record, and
stays there until the campaign's next load.

**A clock that went back.** When a generation of the campaign's mission that is a restart
of the running play copy begins ("No work outside the campaign's mission": an
administrator restarts the running mission, and DCS loads the same play copy again), it
runs with the play copy's start, which is earlier than the clock reached. The clock is
the start the generation runs with (`LIFECYCLE.start_*`, or the running play copy's
start when the agent reports it as unknown) plus the generation's model time. The sidecar
emits a `CLOCK_REWOUND` mission event with the clock reached and that start, and the
status carries the reason until the generation of the next load of the campaign's
mission begins. That load carries the clock as it is then, counted from the restarted
generation; the time a restart set back is not recovered. The sidecar makes no load of
its own to correct it. Work goes on in the restarted generation. A restart whose start
is less than one second from the clock reached emits nothing and sets no reason.

A generation that no load the sidecar sent began, directly after the campaign's mission,
with the campaign's file name and another start than the running copy's, earlier or
later, is another mission. The operator's own file loaded right after the
campaign's mission, when its date and start time are less than one second from the running
copy's start (the first load of a campaign whose clock has not moved, for example), is
read as a restart of the play copy: its clock is right, and work runs in a mission that
is not the play copy.

Dates and times are the mission's own calendar time, carried in Timestamp fields with no
time-zone conversion.

### Forced options and coalitions

`NextMission.forced_options` sets the mission's `forcedOptions`: the options a client
cannot change, such as labels or external views, by the key the Mission Editor writes: the
mission table's `forcedOptions`, a table keyed by option name that the editor saves from
its options data (ED-CODE: `MissionEditor/modules/me_mission.lua`, `MissionEditor/modules/Options/Data.lua`,
DCS 2.9.32.30490; an empty one is `forcedOptions = {}` in the editor's `empty.mt`).
Names such as `permitCrash`, `externalViews`, `labels` and `cockpitStatusBarAllowed` are
bound in `MissionOptionsView.lua` (ED-CODE, same build); the sidecar does not check a
name against that list. Each key given
replaces the source's value for it, and a key not given keeps the source's. A value is a
boolean, a number or a string. A key is 1 to 64 characters of `A`-`Z`, `a`-`z`, `0`-`9`
and `_`, at most 64 keys.

`NextMission.coalitions` sets the side of countries: each entry names a DCS country
number and a coalition (`RED`, `BLUE` or `NEUTRAL`). The build moves the country's number
to the side's list in `coalitions` (`red`, `blue`, `neutrals`), and the country's entry,
with every unit the operator placed in it, from `coalition.<old side>.country` to the new
side's list. A country not named keeps the source's side. A country named twice, a number
that is not a DCS country, or an unspecified coalition is `INVALID_FIELD`. Groups the
store spawns carry their country, so their side follows it at the next load. Whether DCS
spawns a group of a country in no coalition, and whether a country can change side
without a load, are UNVERIFIED; the platform changes a side only at a load.

### Weather

`NextMission.conditions` is the weather in the Mission Editor's terms. Each field left
unset keeps the source's value: the sidecar reads the source's `weather` table, sets
the fields given, checks the result as a whole, and writes the table back. Any field set
also writes `atmosphere_type` 0, so a source with dynamic weather becomes static, and
`enable_fog` false, so the legacy fog never applies; `cyclones`, `type_weather`, `name`
and `modifiedTime` stay the source's. The keys, units and ranges are the editor's
(ED-CODE, DCS 2.9.31.29434, `MissionEditor/modules/me_weather.lua`, `me_mission.lua`,
`me_utilities.lua`, `dialogs/me_weather_panel.dlg`):

| Field | Key | Range |
|---|---|---|
| `temperature_c` | `season.temperature`, °C; the sim keeps it within the map's range for the mission's date (LIVE, `docs/results/2026-11-26-mission-content.md`, runs 1, 3 and 4; the editor's `applyTempRestrictions`, ED-CODE) | -50 to 50 |
| `qnh_mmhg` | `qnh`, mmHg (the editor's metric unit) | 720 to 790 |
| `visibility_m` | `visibility.distance`, m; the editor has no control for it | 0 to 80,000 (UNVERIFIED that a client sees it) |
| `wind_ground`, `wind_2000m`, `wind_8000m` | `wind.atGround`, `at2000`, `at8000`: `speed` m/s, `dir` the direction the wind blows toward, degrees from north (LIVE, docs/results/2026-11-26-mission-content.md) | 0 to 50; 0 to 359 |
| `ground_turbulence_mps` | `groundTurbulence`, ten times the editor's m/s value (LIVE, runs 1 and 4: 2 m/s is written as 20 and briefed as 2 m/s) | 0 to 6 |
| `clouds.preset` | `clouds.preset`; NONE removes it | the presets below |
| `clouds.base_m` | `clouds.base`, m | 300 to 5000 with no preset, else the preset's range |
| `clouds.thickness_m`, `clouds.density` | `clouds.thickness` m, `clouds.density` | 200 to 2000, 0 to 10; only with no preset |
| `clouds.precipitation` | `clouds.iprecptns`: 0 none, 1 rain, 2 thunderstorm, 3 snow, 4 snowstorm | only with no preset |
| `fog` | `fog2`: absent when off (the editor drops it), `mode` 2 auto, 4 manual with `manual` keys `{time, visibility, thickness}` | 1 to 16 keys, each with a time, times 0 to 86,400 s in whole seconds strictly increasing, visibility 0 to 100,000 m, thickness 0 to 5000 m |
| `dust` | `enable_dust`, `dust_density` (visibility in the dust, m; 0 when off) | 300 to 20,000 |
| `halo` | `halo.preset`: `off`, `auto`, `AtmoHighClouds`, `CirrusOnly`, `HighClouds`, `VolumetricOnly`; `halo.crystalsPreset`: `AllKinds`, `BasicHaloCircle`, `BasicHaloWithSundogs`, `BasicSundogsTangents`, `SundogsArcs`, `Tangents` (`Config/Effects/icehalo.lua`) | crystals only with a preset other than `off` |

Checks across fields, on the merged table: a preset allows no thickness, density or
precipitation from the controller, and its base must be in its range; with no preset,
rain and snow need a density of 5 or more and the thunderstorm kinds 9 or more, rain and
thunderstorm a temperature of 0 or more, snow and snowstorm 0 or less (ED-CODE,
`me_weather.lua` `precptns`); fog that is not off and dust are not both on; the table
holds `clouds` and `season` tables. The cloud presets the editor offers, with the range
of bases each allows (ED-CODE, `Config/Effects/clouds.lua`, `presetAltMin` and
`presetAltMax`, the presets with `visibleInGUI`):

| Preset | Base, m | Preset | Base, m | Preset | Base, m |
|---|---|---|---|---|---|
| `Preset1` | 840-4200 | `Preset13` | 1680-3360 | `Preset25` | 420-3360 |
| `Preset2` | 1260-2520 | `Preset14` | 1680-3360 | `Preset26` | 420-2940 |
| `Preset3` | 840-2520 | `Preset15` | 840-5040 | `Preset27` | 420-2520 |
| `Preset4` | 1260-2520 | `Preset16` | 1260-4200 | `RainyPreset1` | 420-2940 |
| `Preset5` | 1260-4620 | `Preset17` | 0-2520 | `RainyPreset2` | 840-2520 |
| `Preset6` | 1260-4200 | `Preset18` | 0-3780 | `RainyPreset3` | 840-2520 |
| `Preset7` | 1680-5040 | `Preset19` | 0-2940 | `RainyPreset4` | 1260-4200 |
| `Preset8` | 3780-5460 | `Preset20` | 0-3780 | `RainyPreset5` | 1260-2520 |
| `Preset9` | 1680-3780 | `Preset21` | 1260-4200 | `RainyPreset6` | 1260-2940 |
| `Preset10` | 1260-4200 | `Preset22` | 420-4200 | `NEWRAINPRESET4` | 840-5174.4 |
| `Preset11` | 2520-5460 | `Preset23` | 840-3360 | | |
| `Preset12` | 1680-3360 | `Preset24` | 420-2520 | | |

`NextMission.weather`, the deprecated whole table, replaces the source's as it is; it
must hold `clouds` and `season` tables, without which the editor's loader raises
(ED-CODE, `me_weather.lua` `setData`). Setting it together with `conditions` is
`INVALID_FIELD`.

### Briefing text

The mission's sortie name and texts are keys into the dictionaries: `mission.sortie`,
`descriptionText`, `descriptionBlueTask`, `descriptionRedTask` and
`descriptionNeutralsTask` each hold `DictKey_<field>_<N>`, and
`l10n/<locale>/dictionary` maps the key to the text (ED-CODE, `Scripts/dictionary.lua`,
`me_mission.lua`). For each text `NextMission.briefing` sets, the sidecar writes the
text under the key the source's field names, in `l10n/DEFAULT/dictionary` and in every
other locale's dictionary the source holds, so every client reads the controller's
text. It removes no key. A field that holds no `DictKey_` string gets a new key,
`DictKey_<field>_<N>` with `N` above `mission.maxDictId`, which is raised; the sidecar
never writes plain text into `mission`. A dictionary the source lacks for `DEFAULT` is
added. Text is UTF-8, at most 65,536 bytes, with no NUL; it is written as a Lua string
with byte escapes.

### Briefing images

`mission.pictureFileNameB`, `R` and `N` (each coalition's briefing) and
`pictureFileNameServer` (the coalition selection screen) are lists of resource keys, and
`l10n/DEFAULT/mapResource` maps a key to a file name in `l10n/DEFAULT/` (ED-CODE,
`me_mission.lua`, `me_setImage.lua`, `Scripts/dictionary.lua`).
`NextMission.briefing_images` sets a list in order, 0 to 16 images, from `blue`, `red`,
`neutral` and `coalition_selection`; a list not set keeps the source's.
Each name is a campaign file of kind `MISSION` or a file in the source's
`l10n/DEFAULT/`, and a PNG or JPEG by its name. A file `mapResource` already maps keeps
its key; one it does not gets `ResKey_np_<N>`, numbered with the dictionary keys above
`maxDictId`. The source is the operator's file when it passes the checks with the
parameters as the call would leave them, else the last good copy. A name neither the
campaign nor the source holds is `INVALID_FIELD` (`mission`) at `UpdateMission`, and the
build uses the last good copy when the operator's file drops it later.

### Mission files

`SetMissionFile` names an image or sound file by its path as the sidecar opens it,
under the path rules of "Paths under template_dirs" (ADR 0006). The sidecar
reads the file once, checks it, and keeps its bytes in the `mission_file` table; every
play copy built from then on carries it, and the path is never read again. A backup and a
restore carry the files; an export lists each as a `mission_file` line with its kind,
type, name, size and SHA-256. No path removes the file. `ListMissionFiles` lists them.

- A file is a PNG, JPEG (`.jpg`, `.jpeg`), Ogg Vorbis (`.ogg`) or PCM WAV (`.wav`)
  file, by its name, at most 8 MiB. Its bytes are read past the magic bytes: a PNG's
  `IHDR` with its checksum, a JPEG's start of frame, the Ogg stream's Vorbis
  identification header, a WAV file's `fmt ` chunk with format 1. An image is at most
  8192 pixels on a side; a sound has 1 to 8 channels at 8000 to 192,000 Hz. The editor
  offers these types (ED-CODE, `MissionEditor/modules/FileDialogFilters.lua`).
- A campaign holds at most 64 files and 64 MiB of them (`RESOURCE_EXHAUSTED`,
  `FILES_FULL`), and the free space check of "Free space" adds the file's size.
- Kind `MISSION` goes to `l10n/DEFAULT/<name>` with a key in `mapResource`. The `Sound`
  and `Picture` effects, a broadcast and the source's triggers name it. Kind `KNEEBOARD` goes to
  `KNEEBOARD/IMAGES/<name>`, kind `KNEEBOARD_TYPE` to `KNEEBOARD/<type>/IMAGES/<name>`;
  a kneeboard file is an image. The editor keeps `KNEEBOARD` members of a mission it
  saves (ED-CODE, `Scripts/dictionary.lua`), and a UH-1H cockpit shows a page from each
  folder (LIVE, `docs/results/2026-11-26-mission-content.md`, runs 3 and 4).
- A name is 1 to 64 characters of `A`-`Z`, `a`-`z`, `0`-`9`, `_`, `-` and `.`, and no
  two paths in the mission differ only in case: two `KNEEBOARD_TYPE` types that differ
  only in case are `INVALID_FIELD` (`aircraft_type`), whatever the names, and two names
  of one kind and type that differ only in case are `INVALID_FIELD` (`name`). A file the
  source holds under the same folder and exact name is replaced: its bytes in the
  play copy are the campaign's, and a file of the same name in an `l10n/<locale>/` folder
  is replaced too. Such a name may be outside the rule, if it holds no `/`, `\`, `..` or
  NUL and the last good copy holds it. The same holds against the last good copy at
  `SetMissionFile`: a type whose folder differs only in case from one it holds is
  `INVALID_FIELD` (`aircraft_type`), and a name that differs only in case from a file in
  the kind's folder is `INVALID_FIELD` (`name`). An operator's file saved later with such
  a folder or name fails the parameter check, and the build uses the last good copy.
- A file a stored `NextMission.briefing_images` names cannot be removed
  (`FAILED_PRECONDITION`, `field` `name`).

A file set while a mission runs is in the next play copy, not in the running mission's
`.miz`: it plays or shows after the next load.

### When the content takes effect

Everything in "Weather", "Briefing text", "Briefing images", "Forced options and
coalitions" and "Mission files", and every edit the operator saves in the file, is
built into the play copy, so it takes effect at the next mission load: a `Reload`, an
activation, or the load at the next DCS start. `Reload` builds the play copy from the
operator's file, the stored parameters and the campaign's files, and loads it.
`UpdateMission` reads the operator's file and checks it against the parameters as the
call would leave them. It builds the play copy in memory from the file when it passes,
else from the last good copy, and refuses what does not build, with nothing stored, so a
reload does not find the fault. It never replaces the last good copy: only a load does.

### Paths under template_dirs

`SetMissionFile`, `PutGroupFromTemplate`, `PutFromStaticTemplate` and a `PutGroup` unit's
payload preset name a file by its path as the sidecar opens it. The path must be
absolute for the sidecar's system and resolve, after symbolic links and `..`, to a file
in a folder that `[missions] template_dirs` lists (spec/config.md). The sidecar reads the
file once, when the call is made: a repeat of an answered call gets its first answer,
whatever has become of the file.

### Reading a campaign that is not open

A read of a campaign whose store is not open, finished or suspended, opens no store: the
sidecar takes a consistent copy of it with `VACUUM INTO` under `.read/` in the
campaign's folder, migrates the copy if it is older, opens it, and serves the World
lists, the area query and the Lua extension list from it. The other reads (the campaign
record, events, occupancy, export) read the files and make no copy. The copy is dropped once no read named the campaign for 60 s, or when the
campaign's own store opens. A copy is refused under "Free space". Watches stay on the
active campaign.

### Export

`ExportCampaign` streams JSON lines, each a whole object with a `kind`: a `header` line
(export format 1, the campaign ID, the store's schema version, and the Protobuf package
of the events), then `meta` (each key, its value decoded), `entity` (each row, kind and
body decoded), `extension`, `marker` (ID and body), `layer` (name and body), `journal`,
`inflight`, `mission_source` (size, SHA-256 and read time `at_ms` of the last good
copy), `mission_file` (kind, type, name, size and SHA-256), `airbase` (name and body)
and `checkpoint` rows, then `event`
rows with the event's Protobuf encoding in base 64 (`event_b64`). A stored body is
decoded to JSON by the rule of spec/world.md, "Lua tables in the API"; a string that is
not UTF-8 is `{"bytes_b64": ...}`. The store is read in one read transaction on a
connection of its own, so the lines come from one snapshot while the driver goes on
writing; the events run up to the newest at the export's start. The `journal` lines
start at the oldest entry kept ("Journal retention": `journal_retention_days` and
`journal_max_mb`), and the `entity` lines hold
the rows kept: a purged entity has none (spec/world.md, "Removal"). It works on a
campaign in any state.

### Free space

The status reports the free bytes on the file system that holds `[store] dir`. A
campaign holds its store, the store's WAL and its events file there. A backup, a read
copy, a `CreateCampaign` (with the operator's file's size added) and
`SetMissionFile` (with the file's) are refused with
`SPACE_LOW` when the free bytes are fewer than that; a scheduled backup is then skipped,
logged, and tried one interval later. A load is never refused with `SPACE_LOW`: when the
store has no room for the operator's file, the build uses the last good copy, keeps it,
and the status names the cause. A play copy that cannot be written to `[missions] dir`
(disk full) is refused as `could not be written`. A failed store write still stops the sidecar.

### Restore a backup

`nanoprobe restore --store <dir> --campaign <id> --backup <n>`, with the sidecar
stopped, restores backup `n` over a campaign's store. It takes the store dir's lock, so
it refuses while a sidecar runs. It also refuses, and changes nothing, when the backup's
record is not finished and another campaign that is not finished names its file name; the
message names that campaign. It copies the current store, with its WAL applied, to
`restore-<unix ms>/store.sqlite` in the campaign's folder before it removes anything;
removes the store's WAL files; copies the backup in under a temporary name and renames
it over the store. A crash after the WAL files go and before the rename leaves the store
without its last commits; the copy aside holds them. Then
the restored store's next `EntityId` is the larger of the two copies', and its revision
the larger of the two plus 2^32, so no ID or revision handed out before is given again;
it is marked closed, its record is `suspended` unless the backup is `finished`, and its
commands in flight, its owed mission load and a start set for the next play copy are
cleared, and so are its load and generation records, `clock_reached_ms` and the start
of its running play copy. The play copy DCS may hold is in the server store, so a
restore does not change it. The event
history is not rolled back: `events.sqlite` keeps the events after the backup.

An entity made after the backup has no row in the restored store and an `EntityId`
below its counter. An object of one that DCS still holds when the campaign is next
active is destroyed as drift (spec/world.md, "Removal"). An entity purged after the
backup comes back with its rows, removed, and is purged again.

### Timers

While a campaign is active, the driver takes a checkpoint every `checkpoint_s` and
starts a backup (`scheduled`) `backup_interval_h` after the newest backup kept, or
after the activation when there is none. A checkpoint that fails stops the sidecar, as
a failed store write does. A backup that fails is logged and taken again one interval
later.

### Restore

Activation and the return of DCS after a restart take the same path: the reconciler
reads the store and every entity it should hold in DCS is `materializing` once a new
generation of the campaign's mission is seen ("No work outside the campaign's mission";
spec/world.md, "Lifecycle"). Each group is spawned from
its last captured or checkpointed state, and its order is compiled for what remains of
it (`compile(intent, status)`), so a convoy continues to its destination and an order
is not issued twice in one generation.

A member the agent reported gone as `MISSING` or `REMOVED`, with no death fact, is
not re-created by a restore: its group is spawned without it, and the member keeps its
mark across the new generation (spec/world.md, "Respawn gate"). A late death event can
no longer arrive for it (UNVERIFIED: that the agent's memory of rows that left ends with
the mission; the fake sim models it so), so the mark stays until the controller removes the group. A
group whose members are all dead or held goes `lost`, never `dead`. The sidecar cannot
tell a member a script removed from one whose death event is late, so neither comes
back. A kill whose `OBJECT_GONE` was lost with DCS (a crash before the sidecar read it)
leaves no reported mark, and that member is spawned again.

A static in state `dead` is restored as a ruin: under DCS authority and while the campaign's
mission runs, the reconciler spawns it with `dead = true` in the new generation, never alive
(spec/world.md, "Ruins"). The store's two ruin marks name an agent boot and a
generation, so a new generation or a new DCS process owes the spawn again. A sidecar
restart within a generation owes nothing for a ruin whose spawn was answered or whose
static died there. A ruin's spawn left unanswered is sent again, and answered
`AT_REVISION` if it ran (spec/world.md, "Ruins").

### Marks, drawings and markup groups at a restart

- After a new agent boot or mission generation DCS holds no marker (LIVE for a mission
  load, docs/results/2026-11-25-drawing-layers.md, "Run 3, part B"): every live item's
  `dcs_id` reads 0, and the reconciler adds every visible live mark and drawing
  together, ascending by draw rank (an item never sent last, by creation), each under a
  new ID, then the menu items, a parent before its children (spec/world.md, "Redraw
  order"). A new agent boot resets the high-water mark; a mission generation keeps
  it.
- After a sidecar start in the agent boot and generation the store holds as loaded, the
  shim may still hold what the old process set. The reconciler sends the removal of every
  removed marker not purged and of every live item of a hidden markup group, then adds every
  visible live item again, each under a new ID and at a new revision: the agent answers a set
  at a revision it holds `AT_REVISION`, and the shim removes the ID it held. A removal names
  the entity, and the shim removes the ID it holds for it. The high-water marks are those the
  store file holds, so no ID is given twice.
  Removals go before sets in a step, and menu items before their submenu. The purge of a
  removed marker waits until DCS holds it no more.
- Each step sends at most 32 marker commands, and the agent applies them under its
  per-frame commanded-work budget (spec/commands.md, "Budget").
- The campaign model time goes on from `played_at`: the first sample of the same agent
  boot and generation adds the model time since, while the sidecar was down; a new boot
  or generation adds nothing before its own samples.

### Restore burst

While the lifecycle state is `PAUSED` and more groups are waiting to materialize than
`materialize_per_frame`, a ruin owed its spawn counting as one, the reconciler sends
`BURST` on (spec/commands.md) and spawns
every waiting group in the next frame, without the materialization budget
(spec/world.md, "Authority"). It sends `BURST`
off when no group is waiting or the state leaves `PAUSED`; the agent also turns it off
by itself when the state leaves `PAUSED`.

A destroy sent while paused is pending (spec/commands.md, "A destroy while paused is
pending"): the agent writes `OBJECT_GONE` `DESTROYED` at once and DCS lets the objects
go at the resume. A spawn under the same name in the same pause is a new group with new
object IDs. After the resume DCS holds exactly one group per entity: LIVE on the Wine
server, docs/results/2026-11-15-s15-world-commands.md ("Paused replace"). The
sidecar's restore path over it is LIVE on the same server,
docs/results/2026-11-15-s18-persistence-live.md (item 2).
