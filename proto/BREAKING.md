# Accepted breaking changes

`tools/protobreak.sh` runs `buf breaking` against the merge base with the published
branch. A change that edits this file is checked the same way, and its findings are
accepted: the check prints them and passes. A change that leaves this file alone has to
break nothing.

Add one entry per release, in the change that makes the breaks. Name the fields.

## 0.4.0: player keys become ucids (D310)

The API names a player by the ucid DCS gives. The field numbers stay, except that `BanRequest` and `UnbanRequest` carry the ucid in field 2: a 0.3 client's `ucid` in field 3 is ignored.

- `Player.key` becomes `Player.ucid`.
- `Occupancy.player_key` becomes `Occupancy.ucid`.
- `ListOccupancyRequest.player_key` becomes `ucid`.
- `SendChatRequest.player_key` becomes `ucid`.
- `ErasePlayerRequest.player_key` becomes `ucid`, `new_key` becomes `new_ucid`.
- `KickRequest.player_key` and `MovePlayerRequest.player_key` become `ucid`.
- `BanRequest` and `UnbanRequest` lose `oneof target`: `ucid = 2` is one field, and
  field 3 is reserved.
- `Ban.player_key` becomes `Ban.ucid`.
- `PlayerEvent.player_key`, `ModerationEvent.player_key` and `EventFilter.player_key`
  become `ucid`.
- `AuthorEvent.player_keys`, `MenuEvent.player_keys`, `LoadoutEvent.player_keys` and
  `PublishEventRequest.player_keys` become `ucids`.

## 0.5.0: the operator supplies the campaign's mission (ADR 0057)

A campaign has one theater, the `theatre` of the mission file the operator names. Removed field numbers and names are reserved.

- `CreateCampaignRequest.theaters` (3) and `first_theater` (4) are removed. `mission_file` (8) names the file.
- `Campaign.theaters` (4), `loaded_theater` (5) and `templates` (12) are removed. `theater` (13), `mission_file` (14) and `last_good` (15) are added.
- The `SetCampaignTemplate` RPC, `SetCampaignTemplateRequest` and `SetCampaignTemplateResponse` are removed.
- The `SetNextMission` RPC, `SetNextMissionRequest` and `SetNextMissionResponse` are removed. `UpdateMission` and `GetMission` replace them; `UpdateMissionRequest` carries a field mask.
- `NextMission.theater` (1) is removed.
