# ADR 0057: The operator supplies the campaign's mission, and the active campaign's mission loads at every DCS start

## Status

Accepted. Supersedes [ADR 0007](0007-campaign-mission-shells.md), and
[ADR 0006](0006-templates-are-files-copied-at-set-time.md) for mission templates; group,
static and payload-preset files keep ADR 0006. Amends
[ADR 0053](0053-mission-content.md): its content is set with `UpdateMission`.

## Context

A campaign must survive a restart of DCS. Operators restart DCS on schedules of their
own, to free memory, and DCS also crashes. After a restart DCS loads the mission its own
server settings name, not one the sidecar chose. The sidecar does not restart or
schedule DCS; each operator uses their own means. Under ADR 0007 the campaign's mission
is a shell the sidecar writes from a template per theater, so after a restart DCS runs a
mission that is not the campaign's, and the campaign waits for a controller's `Reload`.

Operators already make the missions their servers run, in the Mission Editor, and want
to keep editing them while a campaign runs.

What DCS does with a mission file (LIVE, Windows and Wine, DCS 2.9.32.30490,
[results](../results/2026-12-02-mission-file-rewrite.md)):

- DCS holds the `.miz` it runs open for the whole mission and refuses every writer on
  Windows, and every Wine process under Wine, DCS's own Lua included.
- It lets go of the file when another mission loads and when the mission stops, and it
  reads the file from disk at every load.

Restarts also exposed two faults of the current rules. The campaign clock counts model
time from the last agent boot, so a mission change inside one DCS process makes it
jump. And only owners and stocks a controller set survive a new mission; changes DCS
made to the others reset to the mission file.

## Decision

**The operator's file is the campaign's source.** `CreateCampaign` names a `.miz` by
its file name in `[missions] dir`. The campaign's theater is the file's `theatre`, for
the campaign's whole life: a campaign does not span theaters. No two campaigns that are
not finished name the same file; a finished campaign releases its file name. There are
no shared `<theater>.miz` templates, no `SetCampaignTemplate` and no shell slots.

**The sidecar never writes the operator's file.** The operator may edit and save it at
any time. Each load builds a play copy from the file as read just before: a copy with
only the members the campaign sets changed and every other byte kept. The members are
those of ADR 0053 and the former shell table (date and start, weather, briefing text and
images, the campaign's files, dynamic spawn), the forced options (`forcedOptions`) and
the coalitions (below). A member the campaign has not set keeps the operator's value, so
the operator's edits take effect at the next load.

**The last good copy.** The store keeps the last version of the operator's file that
passed the checks: it parses, its `theatre` is the campaign's, it places no name the
platform reserves (spec/world.md, "Names"), and every campaign parameter still applies
to it (an airport a parameter names still exists). A file that fails a check, or cannot
be read, is not used: the load builds from the last good copy, and a health reason
names the failed check. `CreateCampaign` refuses a file that fails a check.

**Two play copies with the campaign's file name.** Play runs on
`[missions] dir/.nanoprobe/a/<name>` and `.nanoprobe/b/<name>`, never on the operator's
file. Each load writes the play copy DCS does not run, through a temporary file renamed
over it, and loads it; a refused rename means DCS still holds the copy, and the load
waits. A `Reload` is refused until the owed load's generation begins.

**The active campaign's mission loads at every DCS start.** At the sidecar's first
attach after each DCS start, with a campaign active, the sidecar builds a play copy and
loads it, whatever mission DCS started and whether or not players have connected. The
mission DCS's server settings name is only the mission DCS boots into; the operator
need not change it when campaigns change. With no campaign active the sidecar loads
nothing. Activation loads the campaign's play copy too, as before (ADR 0008 holds).

**No work outside the campaign's mission.** A generation is the campaign's mission when
the file name DCS reports (no folder) is the campaign's file name and either a load the
sidecar sent began it, or it restarts the running play copy in the same agent boot; the
boot mission, a first generation no sent load began, never is. Until the generation of a
load the sidecar sent begins (an activation's, a `Reload`'s or the start load), and after
someone else loads another mission (an administrator in the web GUI), the sidecar spawns, destroys and sets nothing, and no entity materializes; samples
taken then change no last known or desired value. It still reads players, events and
health, reports a health reason, and emits a mission event naming the mission DCS runs.
It does not load the campaign's mission again until a `Reload`, an activation or the
next DCS start.

**Mission options and coalitions are parameters.** `UpdateMission` sets forced options,
written into the mission's `forcedOptions`, and the side of each country, written into
`coalitions`, with the country's entry and its placed units moved to the new side in
`coalition`. They take effect at the next load. Groups the store spawns carry their
country, so their side follows it.

**The campaign clock is DCS's.** The clock is the start in the running generation of
the campaign's mission plus that generation's model time, counted from each new
generation, not from each agent boot. Every load the sidecar builds carries the clock as
its start. While the campaign's mission does not run, the clock is the record's. When the
running play copy is restarted, it starts at its own start, earlier than the clock
reached; the sidecar records it in an event and a health reason, and the next load
carries the clock as it is then. The time the restart set back is not recovered. The
agent reports the start each generation runs with, so a generation that no load the
sidecar sent began, directly after the campaign's mission, with a start one second or
more from the running play copy's (the operator's own file, for example) is another
mission. The operator's file less than one second from the play copy's start, or any
generation whose start is unknown, reads as a restart of it.

**Owners and stocks are restored to their last known values.** The store keeps the last
sampled owner and inventory of every airbase, written at the checkpoint as positions
are. After a new generation of the campaign's mission the reconciler sets the owner and
the stock once where the first sample differs from the last known value, and does not
read those first samples as play. A controller's set value and a change DCS made both
become the last known value. Unlimited warehouses are skipped (an unlimited warehouse
ignores a set, LIVE, E6).

**`UpdateMission` and `GetMission`** replace `SetNextMission`: an update with a field
mask of the campaign mission's parameters, and a read of them. `NextMission` loses its
theater.

**Changing missions.** An operator finishes a campaign with `FinishCampaign` and starts
another with `CreateCampaign` naming another file or the same file, or suspends it and
starts another that names another file. Activating it loads its mission.

Rejected:

- **Shells in the sidecar's own folder only (ADR 0007).** A restarted DCS runs the
  operator's mission, not the campaign's, until a controller reloads.
- **The operator's file as a play copy, kept current by the sidecar.** Windows locks it
  while it runs, and a sidecar write can overwrite an edit the operator saves at the
  same moment.
- **Writing the running file in place.** Windows refuses it; under Wine only a native
  Linux process can, and the design must work on Windows.
- **Loading at start only when DCS started the campaign's file, or only with no player
  connected.** An activation of another campaign would not survive a restart, and the
  campaign could wait a whole DCS run.
- **Restarting or scheduling DCS from the sidecar.** Operators keep their own schedules
  and tools.
- **Templates per theater.** Campaigns do not span theaters.

## Consequences

- A DCS restart, planned or a crash, runs the boot mission and then the campaign's play
  copy with current content: each restart has two mission loads, and a player who joins
  in between goes through the second. What is lost at a DCS crash: positions and life
  since the last checkpoint, what DCS did in its last frames, effects in flight, fuel and
  ammunition (ADR 0029), and AI speed that differs from its initial setting.
- While the sidecar is down after a DCS restart, the boot mission runs with no work done;
  the load comes at the sidecar's first attach, however late.
- An administrator's restart of the running mission inside DCS starts the clock at the
  play copy's start, earlier than the clock reached; the event and the health reason say
  so. The operator's own file loaded right after it, with a start less than one second
  from the play copy's, or any such generation whose start the agent reports as unknown,
  reads as such a restart.
- Operators edit their file freely; an edit that breaks a check is reported and not used.
- The sidecar writes only `.nanoprobe/` in the operator's folder.
- A backup and an export carry the last good copy with the campaign's parameters.
- Theater changes by `Reload` and multi-theater campaigns are gone.
- `CreateCampaign` changes, `SetCampaignTemplate` goes, and `SetNextMission` becomes
  `UpdateMission`: a schema break, logged in `proto/BREAKING.md`. The store encoding
  changes for the last good copy and the airbase states.
- The restore of an airbase's stock skips an aircraft kind whose sample lists no aircraft,
  because that reads as unlimited. An airport whose `dynamic_spawn` is on has a limited,
  empty aircraft stock in the play copy, so its last known aircraft are not restored;
  the controller sets them with `SetWarehouseStock` after a load. The reconciler reads
  only samples, and the airport number the build writes is not known to equal the name a
  sample carries (UNVERIFIED).
- ED-CODE: the `forcedOptions` key names the Mission Editor writes (`spec/persistence.md`).
  LIVE under Wine: another process can read the `.miz` DCS runs
  (`docs/results/2026-12-03-campaign-mission-live.md`, section 6); Windows is UNVERIFIED.
  The build falls back to the last good copy if it cannot read it.
- UNVERIFIED: whether DCS spawns a group of a country that is in no coalition; whether a
  server browser shows the folder of the loaded mission; whether a country can change
  side without a load.
