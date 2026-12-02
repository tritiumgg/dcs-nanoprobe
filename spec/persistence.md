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
| `template` | `theater TEXT PRIMARY KEY`, `body BLOB` | One per theater the campaign has its own template for: the bytes of the `.miz` file as they were when `SetCampaignTemplate` named it (plan revision 35). A schema 1 file without the table gains it at open. |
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
| `schema` | The schema version, a number. 4 is this document. |
| `campaign_id` | The campaign ID. It must equal the folder's name. |
| `journal_bytes` | The bytes of the bodies of the journal rows, decimal text. The sidecar writes it in the transaction that adds journal rows and in the one that deletes them. A file without it gets it at open, from one sum over the table. |
| `campaign` | The campaign record: ID, name, state (`active`, `suspended`, `finished`), theaters, the theater to load, clock, created time, the author's component schema versions, and the outcome of a finished campaign. Its `state` key keeps its layout in every schema version, so the state is read before a migration. The platform schema version is `schema`. |
| `world` | The next `EntityId`, the store revision, whether the store is open, the loaded mission (agent boot, mission generation, theater), the last agent record folded in (agent boot and record number) with the stamp it was read under (agent boot, mission generation, campaign), which records delivered again before their next `FRAME` keep, the desired airbase owners and warehouse stocks with their revisions, the sample rates the controller set, the mission load an activation or a reload owes (the shell as DCS opens it, the start written into it, and the command's epoch and sequence number once sent; absent when none is owed), the start written into the running mission's shell, the model time of that generation's first sample with its agent boot and generation, the shell slot DCS may hold (the last load applied, or one sent whose outcome is unknown, left in flight, or dropped by a suspend), the next mission's settings (`SetNextMission`), the agent's country-to-coalition map, the model time of the last samples, the route events not yet published, and the campaign model time: `played_s`, with the agent boot, generation and model time of the sample it was last counted at (`played_at`), both written at checkpoint rate. A body without `played_s` reads 0. |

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

The server store's schema is 2. Step 2 makes `player` hold one row per ucid (`ucid TEXT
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
| Create | A new folder with its store (the campaign record, state `suspended`, or `active` when the call activates it, and an empty world) and its events file. A call that activates a campaign whose theater has no template is refused before the folder is made. |
| Activate | A finished campaign is refused (`FAILED_PRECONDITION`) before anything is opened or migrated. The campaign's shell is written first (see "Mission shells"); a theater with no template, a template that does not parse, a shell that does not render, or an airport the template lacks is refused before anything is created, suspended, opened or sent: the active campaign stays active. A shell that cannot be saved is refused after the active campaign's groups are captured; nothing is suspended, opened or sent. The active campaign, if any, is suspended first. Then the target's store is opened (and migrated), its state set to `active`, and its mission loaded: the load is owed in `meta.world` from the activation's commit, before the call answers, and the `MISSION_LOAD` is sent once the agent is attached and knows the campaign. The commit that folds in its result clears it: `APPLIED` clears it; `NOT_SENT` keeps it owed and it is sent again with the same file; any other outcome is logged and clears it. If the open fails, no campaign is active. Exactly one campaign is active per DCS instance. |
| Reload | `Reload` on the active campaign. Refused before the capture: no active campaign, an owed load, a theater with no template, a template that does not parse, a shell that does not render, and an airport the template lacks. A shell that cannot be saved is refused after the capture: the groups are captured, and nothing is suspended, opened or sent. So is a `SetNextMission` or `SetCampaignTemplate` that lands during the capture and makes the shell fail. The driver captures every group DCS holds, as Suspend does; then writes the shell for the next mission's theater (the loaded one when it names none; the campaign's own theater when the loaded one is not one of the campaign's, as after a DCS restart into a foreign mission), and commits a checkpoint and the owed load together. The call answers `PENDING`; the load then runs as an activation's does, with the same spawning hold. A theater change is a reload whose shell is on another theater: entities on a theater that is not loaded stay `virtual` and return when it is loaded again. |
| Suspend | The driver captures every managed group and static DCS holds (`CAPTURE`; never an adopted group, spec/world.md "Adopted entities") and waits up to `result_wait_s` for the results, which the store takes as they arrive. Then it tells the agent there is no active campaign (`CAMPAIGN` 0), writes the campaign clock into the record, takes a final checkpoint, sets the state to `suspended`, clears an owed mission load, and closes the store cleanly. DCS keeps running whatever it has, unmanaged. A repeat of the call under its answered key captures nothing. |
| Finish | As suspend, with state `finished` and the outcome record. A finished store is read-only: it is never activated or migrated again, only read. |
| Set a template | `SetCampaignTemplate` names a `.miz` file by its path as the sidecar opens it, or no path to remove the template. The sidecar reads the file once, checks it, and writes its bytes to the campaign's row of the `template` table in one store commit; with no path it removes the row. The copy is the campaign's template from then on: an activation, a reload, a backup, a restore, an export and a restarted sidecar use the row and never open the path, and a change to the file takes effect when the template is set again. Refused, each with the campaign's template left as it was (spec/errors.md): a theater that is not one of the campaign's; a path that is not absolute, or that does not resolve, after symbolic links and `..`, to a file in a folder that `[missions] template_dirs` lists (spec/config.md); a file that cannot be read; a file over 16 MiB; one whose `theatre` member does not name the theater exactly; one whose `mission` or `warehouses` does not parse with the fields the shell writer changes; one that places a group, unit or static whose name reads as a platform name (spec/world.md, "Names"); and, under "Free space", one the file system has no room for. A repeat of an answered call gets its first answer, whatever has become of the file. |
| Backup | A backup with reason `manual` (`BackupCampaign`), refused under "Free space". `ListCampaignBackups` reads the folder without opening the store. |
| Export | `ExportCampaign` streams the campaign's store and event history as JSON lines (see "Export"). It reads the files and makes no copy. |
| Delete | `DeleteCampaign` (admin), with the campaign's name to confirm, on a campaign that is not active and has no backup running: its store is closed and its folder and shells removed. Never automatic. |

A switch of the active campaign (`ActivateCampaign`, or `CreateCampaign` that
activates) captures and suspends the active one as Suspend does.

### Sidecar start and stop

At start the sidecar takes the lock, opens the server store, and lists the folders. It removes the read copies under each campaign's `.read/` and the temporary files in `[missions] dir`'s `shells/` that a stopped sidecar left. It
reads each campaign's record and checkpoint without opening its store, and opens its
events file, applying the retention. A folder whose store or events file cannot be read
is skipped; its ID is never given to a new campaign. A campaign whose record is
`active` was active when the sidecar stopped: its store is opened and it is the active
campaign again. If its `meta.world` owes a mission load that was never sent (no command
named), it is sent once the agent is ready. If the owed load names its command and that
command is in `inflight`, the sidecar waits for its result and never sends it twice. If
the command is not in `inflight`, the load is logged and cleared. A clean stop keeps an
owed load. With no owed load there is no mission load. While a load
is owed, and after its `APPLIED` until the store records a mission other than the one
the load was sent in, no group of the campaign is spawned (the rest of the reconciler's work goes on), so a campaign never spawns into the mission before
its own. More than one such campaign stops the start.

A store is opened when a call first names its campaign, to read or to change it, and
when it is activated. It stays open until the campaign is suspended or finished. Every
open of a store writes it (it marks the store open), so an open that is not followed by
a close counts as an unclean stop. A clean stop of the sidecar closes every open store;
the active one takes a checkpoint first and keeps its state `active`. A stop after a
panic closes nothing. A read opens no store (see "Reading a campaign that is not open").

### Mission shells

A campaign's mission is a shell the sidecar writes from a template (plan 4.4): the
campaign's own template for the theater (the `template` table), else the shared one,
`<theater>.miz` in `[missions] dir` (spec/config.md). The shell is a copy of the
template with only these values changed, every other byte of every member kept:

| Member | Value | From |
|---|---|---|
| `mission` | `date` (`Day`, `Month`, `Year`) and `start_time` | `NextMission.start` when set, else the campaign clock, else the template's own |
| `mission` | `weather` | `NextMission.conditions` merged over the template's ("Weather"), or `NextMission.weather` in place of it, else the template's |
| `mission` | `sortie`, `descriptionText`, `descriptionBlueTask`, `descriptionRedTask`, `descriptionNeutralsTask`, `maxDictId` | A key for each text `NextMission.briefing` sets ("Briefing text") |
| `mission` | `pictureFileNameB`, `pictureFileNameR`, `pictureFileNameN`, `pictureFileNameServer` | `NextMission.briefing_images` ("Briefing images") |
| `l10n/<locale>/dictionary` | The text under each key | `NextMission.briefing`, in every locale the template holds and in `DEFAULT` |
| `l10n/DEFAULT/mapResource` | A key for each file and image that has none | The campaign's files and `NextMission.briefing_images` |
| `l10n/DEFAULT/<name>`, `l10n/<locale>/<name>`, `KNEEBOARD/IMAGES/<name>`, `KNEEBOARD/<type>/IMAGES/<name>` | The file's bytes, in place of the template's or added after its members | The campaign's files ("Mission files") |
| `warehouses` | `airports[<id>].dynamicSpawn`, `allowHotStart`; `unlimitedAircrafts` false, and `aircrafts = {}` when the airport has no `aircrafts`, where `dynamicSpawn` is true | `NextMission.dynamic_spawn`, by the airport ID in the template's `warehouses`; airports not named, and airports named with `enabled` false, keep the template's `unlimitedAircrafts`; airports not named keep every flag. An ID the template does not hold is `INVALID_FIELD` |

Airbase owners and warehouse stocks are not written into the file: the reconciler sets
them after the new mission starts, as after any generation change.

Dynamic spawn offers an airport only to a player of the coalition
`DCS.getAirdromesCoalition()` gives it, and offers the aircraft in its stock (ED-CODE,
`Scripts/UI/MultiplayerSelectRoleMap/MultiplayerSelectDynamicDialog.lua`; LIVE for a
stocked FARP, docs/results/2026-11-16-person-tests-2.md). The editor writes an empty
aircraft list, or none, for an unlimited airport (ED-CODE, `MissionEditor/modules/me_mission.lua`), and an
unlimited warehouse ignores a set (LIVE, E6). So an enabled airport's aircraft are
limited, and the controller sets its aircraft stock (`SetWarehouseStock`) and its owner
(`SetAirbaseOwner`). The owner `SetAirbaseOwner` sets is the coalition
`getAirdromesCoalition` gives (LIVE, docs/results/2026-11-17-person-fixes.md).
Limited aircraft also limit what AI spawned
at that airport by the mission can use. Munitions and fuel keep the template's flags.
Units placed in a template stay unmanaged (spec/world.md, "Managed and unmanaged").

Each campaign has two shell slots, `shells/<campaign ID>.a.miz` and `.b.miz`. A shell
goes to the slot the owed load, else the last applied load, did not name, through a
temporary file that is flushed and renamed, so a file DCS may still hold is never
rewritten. The owed load names its slot, and a resend after `NOT_SENT` loads the file
already written.

`NextMission` is kept in `meta.world` until `SetNextMission` replaces it whole. It
applies to a shell for its theater, or for any theater when it names none; a shell for
another theater is written with the template's weather and flags and the campaign clock.
Its `start` is used once: the commit that owes the load clears it, and the clock takes it
when the load is applied (below); a load refused or rejected leaves the clock where it
was. The campaign clock is the start written into the running mission's shell
plus the model time since that generation's first sample; with no mission of its own
running it is the clock in the campaign record, which suspend, finish, checkpoints and
every shell write update. A load's start takes over at its `APPLIED`, counted from the
next generation's first sample; a load refused or rejected keeps the running mission's
start, or with none the record's clock. A DCS restart runs a mission the campaign did not load: the clock reached before
it is written to the record, and the clock stays there until the campaign's next load.
A load whose outcome is `UNKNOWN`, or that left the commands in flight, and one a suspend
dropped after it was sent, count as holding their slot. Dates and times are the mission's own calendar time, carried
in Timestamp fields with no time-zone conversion.

### Weather

`NextMission.conditions` is the weather in the Mission Editor's terms. Each field left
unset keeps the template's value: the sidecar reads the template's `weather` table, sets
the fields given, checks the result as a whole, and writes the table back. Any field set
also writes `atmosphere_type` 0, so a template with dynamic weather becomes static, and
`enable_fog` false, so the legacy fog never applies; `cyclones`, `type_weather`, `name`
and `modifiedTime` stay the template's. The keys, units and ranges are the editor's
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

`NextMission.weather`, the deprecated whole table, replaces the template's as it is; it
must hold `clouds` and `season` tables, without which the editor's loader raises
(ED-CODE, `me_weather.lua` `setData`). Setting it together with `conditions` is
`INVALID_FIELD`.

### Briefing text

The mission's sortie name and texts are keys into the dictionaries: `mission.sortie`,
`descriptionText`, `descriptionBlueTask`, `descriptionRedTask` and
`descriptionNeutralsTask` each hold `DictKey_<field>_<N>`, and
`l10n/<locale>/dictionary` maps the key to the text (ED-CODE, `Scripts/dictionary.lua`,
`me_mission.lua`). For each text `NextMission.briefing` sets, the sidecar writes the
text under the key the template's field names, in `l10n/DEFAULT/dictionary` and in every
other locale's dictionary the template holds, so every client reads the controller's
text. It removes no key. A field that holds no `DictKey_` string gets a new key,
`DictKey_<field>_<N>` with `N` above `mission.maxDictId`, which is raised; the sidecar
never writes plain text into `mission`. A dictionary the template lacks for `DEFAULT` is
added. Text is UTF-8, at most 65,536 bytes, with no NUL; it is written as a Lua string
with byte escapes.

### Briefing images

`mission.pictureFileNameB`, `R` and `N` (each coalition's briefing) and
`pictureFileNameServer` (the coalition selection screen) are lists of resource keys, and
`l10n/DEFAULT/mapResource` maps a key to a file name in `l10n/DEFAULT/` (ED-CODE,
`me_mission.lua`, `me_setImage.lua`, `Scripts/dictionary.lua`).
`NextMission.briefing_images` sets a list in order, 0 to 16 images, from `blue`, `red`,
`neutral` and `coalition_selection`; a list not set keeps the template's.
Each name is a campaign file of kind `MISSION` or a file in the template's
`l10n/DEFAULT/`, and a PNG or JPEG by its name. A file `mapResource` already maps keeps
its key; one it does not gets `ResKey_np_<N>`, numbered with the dictionary keys above
`maxDictId`. A name neither the campaign nor the template holds is `INVALID_FIELD`
(`next`) at `SetNextMission`, and the shell write refuses it again.

### Mission files

`SetMissionFile` names an image or sound file by its path as the sidecar opens it,
under `[missions] template_dirs`, as `SetCampaignTemplate` does (ADR 0006). The sidecar
reads the file once, checks it, and keeps its bytes in the `mission_file` table; every
shell written from then on carries it, and the path is never read again. A backup and a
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
  and `Picture` effects, a broadcast and the template's triggers name it. Kind `KNEEBOARD` goes to
  `KNEEBOARD/IMAGES/<name>`, kind `KNEEBOARD_TYPE` to `KNEEBOARD/<type>/IMAGES/<name>`;
  a kneeboard file is an image. The editor keeps `KNEEBOARD` members of a mission it
  saves (ED-CODE, `Scripts/dictionary.lua`), and a UH-1H cockpit shows a page from each
  folder (LIVE, `docs/results/2026-11-26-mission-content.md`, runs 3 and 4).
- A name is 1 to 64 characters of `A`-`Z`, `a`-`z`, `0`-`9`, `_`, `-` and `.`, and no
  two paths in the mission differ only in case: two `KNEEBOARD_TYPE` types that differ
  only in case are `INVALID_FIELD` (`aircraft_type`), whatever the names, and two names
  of one kind and type that differ only in case are `INVALID_FIELD` (`name`). A file the
  template holds under the same folder and exact name is replaced: its bytes in the
  shell are the campaign's, and a file of the same name in an `l10n/<locale>/` folder is
  replaced too. Such a name may be outside the rule, if it holds no `/`, `\`, `..` or
  NUL and a template of the campaign holds it. The same holds against a template of the
  campaign at `SetMissionFile`: a type whose folder differs only in case from one the
  template holds is `INVALID_FIELD` (`aircraft_type`), and a name that differs only in
  case from a file in the kind's folder is `INVALID_FIELD` (`name`); the shell write
  refuses such a name again for a template set later.
- A file a stored `NextMission.briefing_images` names cannot be removed
  (`FAILED_PRECONDITION`, `field` `name`).

A file set while a mission runs is in the next shell, not in the running mission's
`.miz`: it plays or shows after the next load.

### When the content takes effect

Everything in "Weather", "Briefing text", "Briefing images" and "Mission files" is
written into the shell, so it takes effect at the next mission load: a `Reload`, an
activation, or a load of the next mission's theater. `Reload` writes the shell from the
stored next mission and the campaign's files, and loads it. `SetNextMission` renders the
shell for its theater (the campaign's when it names none) when the template is at hand
and refuses what would not render, so a reload does not find the fault; dynamic-spawn
airports keep their check at the load. Typed weather, the deprecated weather, briefing
text and images follow `NextMission`'s theater rule above; the campaign's files go into
every theater's shell.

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
`inflight`, `template` (theater, size and SHA-256
of the campaign's copy), `mission_file` (kind, type, name, size and SHA-256) and `checkpoint` rows, then `event`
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
copy, `SetCampaignTemplate` (with the template's size added) and `SetMissionFile` (with
the file's) are refused with
`SPACE_LOW` when the free bytes are fewer than that; a scheduled backup is then skipped,
logged, and tried one interval later. A failed store write still stops the sidecar.

### Restore a backup

`nanoprobe restore --store <dir> --campaign <id> --backup <n>`, with the sidecar
stopped, restores backup `n` over a campaign's store. It takes the store dir's lock, so
it refuses while a sidecar runs. It copies the current store, with its WAL applied, to
`restore-<unix ms>/store.sqlite` in the campaign's folder before it removes anything;
removes the store's WAL files; copies the backup in under a temporary name and renames
it over the store. A crash after the WAL files go and before the rename leaves the store
without its last commits; the copy aside holds them. Then
the restored store's next `EntityId` is the larger of the two copies', and its revision
the larger of the two plus 2^32, so no ID or revision handed out before is given again;
it is marked closed, its record is `suspended` unless the backup is `finished`, and its
commands in flight, its owed mission load and a start set for the next shell are
cleared; its shell slot is the replaced store's, since DCS may hold that file. The event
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
reads the store and every entity it should hold in DCS is `materializing` once the new
mission generation is seen (spec/world.md, "Lifecycle"). Each group is spawned from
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

A static in state `dead` is restored as a ruin: under DCS authority and on the loaded
theater, the reconciler spawns it with `dead = true` in the new generation, never alive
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
