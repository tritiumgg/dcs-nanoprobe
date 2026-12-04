# Campaign missions

A campaign runs on a mission that you make in the DCS Mission Editor and save as a
`.miz` file in the mission folder that `[missions] dir` names (spec/config.md).
`CreateCampaign` names the file by its file name. nanoprobe ships none.

A campaign has one mission file and one theater: the file's `theatre`. The sidecar never
writes your file. At each load it builds a play copy from the file and loads the copy.
You may edit and save your file at any time, while the campaign runs included.

## Make a mission

1. Start DCS with the map installed and open the Mission Editor.
2. Create a mission on the map. Give it the coalitions, countries, date, start time,
   weather and briefing the campaign should start from when a controller sets none of
   its own.
3. Optionally set an airport's dynamic spawn and hot start in its warehouse. A
   controller can change both with `UpdateMission` (`dynamic_spawn`). The sidecar writes
   them as `dynamicSpawn` and `allowHotStart` of the airport in the `warehouses` member
   (LIVE, docs/results/2026-11-15-s19-shell-reload-health.md).
4. Place only what every run of the campaign should have. Units placed in the file are
   left to DCS, and the platform never manages them. Do not give a group, unit or
   static a name in the platform's own format, `np` followed by `!`, `.` or `#`
   (spec/world.md, "Names").
5. Save the mission in the mission folder. A file name is 1 to 128 bytes of `A`-`Z`,
   `a`-`z`, `0`-`9`, `_`, `-`, `.` and space, ends in `.miz`, and does not start with
   `.`. A controller names it with the same case, also on a file system that ignores
   case.

A `.miz` file is a ZIP archive. Its `theatre` member holds the theater's name, such as
`Caucasus` or `Afghanistan`. That name is the campaign's theater for its whole life. A
mission whose `theatre` differs from the campaign's fails the checks below.

Two campaigns that are not finished cannot name one file. To run two campaigns on one
mission, save it under two names. A finished campaign releases its file name.

## What the sidecar changes

Each load (an activation, a `Reload`, and the load at every DCS start) reads your file
just before and builds a play copy: your file with only the values the campaign sets
changed, and every other byte kept. A value the campaign has not set keeps your value, so
your edits take effect at the next load (spec/persistence.md, "The campaign's mission").
The values the campaign can set are the parameters of `UpdateMission`:

- the date and start time (the campaign's clock);
- the weather;
- the briefing text and images;
- the campaign's image and sound files (`SetMissionFile`);
- each named airport's dynamic spawn and hot start;
- the forced options (`forcedOptions`);
- the side of each country (`coalitions`), with the country's placed units.

An airport with dynamic spawn turned on gets a limited aircraft stock, which the
controller sets with `SetWarehouseStock`. After a load the sidecar restores the aircraft
stock last seen there, as it restores every stock. An aircraft kind the last sample did
not list is not set; whether DCS still lists a kind used up to 0 is UNVERIFIED, so such a
kind may come back at the mission file's count (spec/world.md, "Airbase owner and
stock").

Play runs on two play copies, `.nanoprobe/a/<name>` and `.nanoprobe/b/<name>` in the
mission folder. DCS holds the `.miz` it runs open for the whole mission and refuses every
writer on Windows, and every Wine process under Wine (LIVE,
docs/results/2026-12-02-mission-file-rewrite.md). DCS holds your file only while it runs
it, as it does when DCS's server settings name it as the boot mission. A save then fails
until the campaign's play copy loads. The sidecar never opens your file for writing and
writes nothing else in the folder.

Airbase owners and warehouse stocks are not written into the file. After a mission
starts, the sidecar sets each airbase's owner and stock to the last known values, and
skips the fuel and munitions of a warehouse DCS keeps unlimited (spec/world.md, "Airbase
owner and stock").

### Weather, briefing and files

- **Weather.** Typed weather sets only the fields the controller gives; the rest stay
  your mission's. Any typed field makes the weather static, so a mission saved with
  dynamic weather loses it. Save the mission with the clouds, wind and temperature a
  campaign should start from.
- **Briefing text.** The sidecar writes the controller's text under the keys the
  mission's sortie, description and tasks name, in `l10n/DEFAULT/dictionary` and in
  every other language's dictionary the mission has. A mission saved in a language
  other than English keeps its other texts.
- **Briefing images and files.** A briefing image may be a file the mission holds in
  `l10n/DEFAULT/` or one the controller adds with `SetMissionFile`. A file with the same
  name as one in the mission replaces it, so a trigger of your mission that plays
  `alarm.ogg` plays the controller's `alarm.ogg` (ED-CODE: the trigger names the file by
  its key; that a client hears the new file is UNVERIFIED). Give the mission's sounds and
  images short names of letters, digits, `_`, `-` and `.` so a controller can replace
  them.
- **Forced options and coalitions.** A forced option the controller sets replaces the
  mission's value for that key. A country the controller moves to another side moves
  with its placed units. Whether DCS spawns a group of a country that is in no
  coalition is UNVERIFIED.

## Edit the mission while the campaign runs

Save over the file as you would any mission. The running mission does not change. The
change takes effect at the next load: a `Reload`, an activation, or the next DCS start.

Each load checks the file first. The file passes when:

- it is a `.miz` of at most 16 MiB whose `mission` and `warehouses` parse;
- its `theatre` is the campaign's;
- it places no group, unit or static whose name has the platform's format;
- every parameter the campaign stores still applies: each airport that `dynamic_spawn`
  names is in its `warehouses`, each briefing image is a campaign file or in its
  `l10n/DEFAULT/`, and each country that `coalitions` names is a DCS country.

A file that passes becomes the sidecar's last good copy, which the store keeps. A file
that fails a check or cannot be read (missing, renamed, locked) is not used: the load
builds from the last good copy, and the status reports `file_rejected` with the failed
check. The campaign keeps running. Fix the file and save it again; the next load uses
it. `CreateCampaign` refuses a file that fails a check, with `MISSION_FILE_REJECTED`.
`UpdateMission` checks your file against the parameters as the call would leave them,
builds a play copy in memory, and refuses what would not build. It never replaces the
last good copy: only a load does.

Do not rename or delete the file of a campaign that is not finished.

## Which mission DCS boots

DCS's own server settings name the mission DCS boots into (LIVE under Wine, a container
restart brought back the server's own mission,
docs/results/2026-12-02-mission-file-rewrite.md; PRIOR on Windows). They do not choose
the campaign's mission: with a campaign active, the sidecar loads the campaign's play
copy at its first attach after each DCS start, whatever mission DCS booted. You do not
change the settings when campaigns change. Name a mission no campaign names, such as a
small lobby mission, because DCS holds the file it runs. A DCS start therefore runs the
boot mission first and the campaign's mission after it, and a player who joins between
the two goes through the second load. With no campaign active, the sidecar loads
nothing.

If an administrator loads another mission in DCS, the sidecar spawns, destroys and sets
nothing in it, and the status reports `other_mission`. Your own file loaded right after
the campaign's mission is another mission too, unless its date and start time are less than a
second from the play copy's: then it is read as a restart of the play copy (spec/persistence.md,
"A clock that went back"). A `Reload`, an activation or the
next DCS start brings the campaign's mission back.

To change missions, finish the campaign and create another that names another file or
the same file, or suspend it and create another that names another file. Activating a campaign loads its mission.

## Keep the files

Uninstall removes the profile's `nanoprobe/` folder, `nanoprobe/missions/` included. Keep
your mission files in a folder outside `nanoprobe/`, such as `<profile>/Missions/nanoprobe`,
and set `[missions] dir` and `dcs_dir` to it.

## Templates and presets

Group templates, static templates, payload presets and mission files (`SetMissionFile`)
are files a controller names by path. Each must be inside a folder that
`[missions] template_dirs` lists. The campaign's own mission is not one of them.

## Group templates

The Mission Editor saves a group's layout as a group template: the unit types, each
unit's offset and heading, and a country. DCS ships its own in one file,
`MissionEditor/data/scripts/templates.lua` in its install (ED-CODE,
docs/results/2026-11-18-spawn-template.md). Where the editor saves a user's own, and
that the file has the same form, is UNVERIFIED; look for a `templates.lua` under
`MissionEditor` in the Saved Games profile.

A controller makes a group from one with `PutGroupFromTemplate`:

1. The administrator copies the file into a folder that `[missions] template_dirs`
   lists. Nothing in the DCS install is changed.
2. The controller names the file's path as the sidecar opens it, the template's name
   in the file, and an anchor: the point on the map where the template's origin goes.
3. Optionally it gives a heading, which turns the whole layout about the anchor; a
   country, which replaces the template's own; and a label.

The sidecar reads the file once and keeps the group it made. The file can be changed,
moved or deleted after the call, and the group is changed afterwards with `PutGroup`.
Only ground groups are built: a template whose `type` is not `"vehicle"` is refused.
The file is read as data and never run. A file over 1 MiB, or one that holds anything
but the one `templates = {...}` table of plain values, is refused
(spec/world.md, "Group templates").

## Static templates

The Mission Editor saves the objects of the open mission as a static template, a
`.stm` file in `StaticTemplate/` of the Saved Games profile. DCS ships its own in
`MissionEditor/data/scripts/StaticTemplate/` in its install (ED-CODE,
docs/results/2026-11-23-static-templates.md). A static template holds absolute places
on one map, and the editor loads it where it was saved.

A controller makes every ground group and static of one with `PutFromStaticTemplate`:

1. The administrator copies the file into a folder that `[missions] template_dirs`
   lists. Nothing in the DCS install is changed.
2. The controller names the file's path as the sidecar opens it.
3. Without an anchor, every object goes where the file has it, on the file's map, which
   must be the campaign's. With an anchor, the center of the layout goes to the
   anchor, on the campaign's map.
4. Optionally it gives a heading, which turns the whole layout about its center; a
   country, which replaces the file's countries; and a label, which is put in front of
   each object's name from the file.

The call makes all of the file's objects or none. The answer lists the groups, each
with its units, and the statics, in the order the file holds them. The sidecar keeps
what it made; the file can be changed, moved or deleted after the call. Give a group
its orders afterwards with `SetOrder`: the routes and tasks in the file are not used.

Only ground groups and statics are built. A heliport static, such as a FARP or a
helipad, makes its airbase as one placed with `PutStatic` does, with the radio
frequency, modulation and callsign the file gives it. A FARP's warehouse
starts empty. A helipad's is expected to start empty too; that is not checked. A file
that holds planes, helicopters, ships, a complex, a static linked to a unit or a grass
airfield is refused whole.
While the mission runs, the objects spawn on DCS at the platform's usual pace, by
default one at a time. While it is paused, they spawn together in the restore burst
(spec/persistence.md, "Restore burst"). Each shows its own error if DCS refuses it
(spec/world.md, "Static templates").

## Payload presets

The Mission Editor keeps named loadouts per aircraft type as payload presets, one file
per type. DCS ships its own in `MissionEditor/data/scripts/UnitPayloads/` and in each
module's `UnitPayloads/` folder in its install (ED-CODE,
docs/results/2026-11-24-payload-presets.md). The editor saves a user's own in a folder
of the Saved Games profile, `MissionEditor/UnitPayloads/` (ED-CODE).

A controller gives an aircraft a preset's pylons in `PutGroup`, with the unit's
`payload_preset`:

1. The administrator copies the type's file into a folder that
   `[missions] template_dirs` lists, or lists the profile's `MissionEditor/UnitPayloads`
   folder there. Never list a folder of the DCS install.
2. The controller names the file's path as the sidecar opens it and the preset's
   `name` in the file, not the `displayName` the editor shows.
3. It gives the rest of the payload as usual, in `extra.payload`: `fuel` in kilograms,
   `flare`, `chaff` and `gun`. A preset holds none of them, and an aircraft given no
   `fuel` starts with part of its internal fuel, 45 % in the one check made. It does
   not also write `pylons` there.

The sidecar reads one named file. It does not merge the user's presets over the
shipped ones as the editor does, so name the file that holds the preset. The unit
keeps the pylons; the file can be changed, moved or deleted after the call, and the
preset's name is not stored. The file is read as data and never run. Most shipped
files start as plain data; a file with Lua code in it, such as a local constant or a
function, which some shipped ones have, is refused whole. Save the preset from the
editor instead, or copy the pylons into `extra.payload.pylons` by hand: the editor saves
a preset in the data form (spec/world.md, "Payload presets"). A bare task name in a
preset's `tasks`, such as `CAS`, is the one exception the reader takes: `tasks` is not
used. A pylon whose `CLSID` is `""` leaves that station empty.

## Check the mission files

`nanoprobe doctor` checks the mission folder. It fails when a `--mission` file is
missing and when a `.miz` there is over 16 MiB, has a `mission` or `warehouses` that do
not parse, has no `theatre` member, or places a platform name. The theater check and the
parameter check apply only to a campaign ("Edit the mission while the campaign runs").
Without `--missions` or
`--mission`, a profile with no `Missions/nanoprobe` folder gets only a note. Name the
folder with `--missions DIR` when it is not `Missions/nanoprobe` in the profile, and each
mission file your campaigns use with `--mission NAME`:

```sh
nanoprobe doctor --missions /path/to/missions --mission Caucasus-war.miz
```
