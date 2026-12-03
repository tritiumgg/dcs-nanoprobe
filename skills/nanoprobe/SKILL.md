---
name: nanoprobe
description: Write, debug or run a nanoprobe controller, a program that runs a persistent DCS World campaign through nanoprobe's gRPC API (package nanoprobe.v1alpha1), or install and operate nanoprobe on a DCS server. Use when code calls SessionService, CommandsService, WorldService, EventsService or another nanoprobe service, when handling nanoprobe errors, leases, idempotency keys, revisions or events, or when running nanoprobe doctor, nanoprobe-sidecar or a nanoprobe upgrade.
license: MIT
---

# nanoprobe

nanoprobe runs a persistent campaign on a DCS World server. The agent, a DLL inside
DCS, reads state and applies commands. The sidecar, beside DCS, stores the world, makes
DCS match it, and serves a gRPC API on `127.0.0.1:47311` by default. A controller calls
only the sidecar.

The documents below win over this file. Read them from a local checkout or an unpacked
release folder when one is present, at the same paths, else from GitHub.

| Document | Path in the repository | On GitHub |
|---|---|---|
| Controller guide | `docs/controller-guide.md` | <https://github.com/tritiumgg/dcs-nanoprobe/blob/main/docs/controller-guide.md> |
| Operator guide | `docs/operator-guide.md` | <https://github.com/tritiumgg/dcs-nanoprobe/blob/main/docs/operator-guide.md> |
| Every setting | `docs/configuration.md` | <https://github.com/tritiumgg/dcs-nanoprobe/blob/main/docs/configuration.md> |
| Generating a client | `docs/api-clients.md` | <https://github.com/tritiumgg/dcs-nanoprobe/blob/main/docs/api-clients.md> |
| Schema | `proto/nanoprobe/v1alpha1/` | <https://github.com/tritiumgg/dcs-nanoprobe/tree/main/proto/nanoprobe/v1alpha1> |
| Errors and health | `spec/errors.md` | <https://github.com/tritiumgg/dcs-nanoprobe/blob/main/spec/errors.md> |
| World model | `spec/world.md` | <https://github.com/tritiumgg/dcs-nanoprobe/blob/main/spec/world.md> |
| Hello examples | `examples/hello-{rust,python,kotlin}` | <https://github.com/tritiumgg/dcs-nanoprobe/tree/main/examples> |

Use the schema of the release the server runs. Each GitHub release carries
it as `nanoprobe-<version>-schema.tar.gz` and `-schema.binpb`. `Hello` returns the
server's version.

## Writing a controller

1. Read the controller guide whole before writing code. Read the proto file of each
   service you call for exact fields.
2. Start from the hello example in the user's language, or the one closest to it.
3. Follow these rules.
   - Call `Hello` first. Take the lease with `AcquireLease` and renew it at a third of
     its `ttl`. Every changing call carries the lease and an idempotency key, most in a
     `Write` with a campaign ID (0 is the active campaign). CampaignService calls carry
     `lease` and `idempotency` as their own fields.
   - Give every change its own idempotency key, and resend a change only with its own
     key. A new key sends an effect twice. Store the key durably before the call, so a
     restarted controller resends with it.
   - A set-state call (`Put*`, `SetOrder`, `Materialize`, ...) returns once the store
     holds the change. DCS may not hold it yet. Watch the entity's
     `applied_spec_revision` or `applied_order_revision`, its state, and `last_error` in
     `WatchWorld`.
   - An effect or a query can return `PENDING`. Read the final outcome with
     `GetOutcome` and the same key. Every outcome comes in a successful response; only a
     call the server refused is a gRPC error.
   - Match errors on `ErrorDetail.reason`. The message text can change. The guide's
     "Errors and retries" table says which reasons to retry and how.
   - Read the world with `ListWorld`, then `WatchWorld` from the listed revision. On
     `CONSUMER_TOO_SLOW` or a dropped stream, watch again from the last revision you
     processed, on the `campaign_id` the list returned. On `REVISION_EXPIRED`, list
     again.
   - Store the last event sequence you processed and subscribe after it. A resume
     returns only higher sequence numbers and never repeats an event. With
     `[store] enabled = false` a sidecar restart loses the campaigns (a stored
     campaign ID gives `CAMPAIGN_NOT_FOUND`) and the server log starts again at 1:
     read it from 0. A `Gap` event means events were lost: treat the span as
     incomplete.
   - Order events by `sequence`, never by `Stamp.wall`: `wall` is an estimate and can
     go backward.
   - Compare `Stamp.agent_boot` for equality only, and only together with
     `mission_generation`. An `agent_boot` of 0 matches nothing.
   - Code for missing event fields. DCS does not always send the same fields for one
     event type.
   - Moving groups between DCS and the campaign (`Materialize`, `Dematerialize`) is the
     controller's policy. The sidecar never does it on its own.
   - These calls are in the schema and not built; they fail with `UNIMPLEMENTED`:
     `RegisterSchema`, `PublishEvent`, `PutData`, `GetData`, `PlaySound`,
     `ErasePlayer`, and `DoEffect` `explosion`, `smoke`, `flare` and `illumination`.
     Play a sound with `DoEffect` `sound`. Keep data about one group in its
     `components`.
   - A route has one speed and one road flag: every waypoint gives the same `speed`
     and `on_road`. A waypoint's `extra` is refused, and its `alt` is not sent. An
     orbit's `radius` must be 0. A `PutGroup` replacement names exactly the group's
     units, keeps its category, country and `virtual`, and gives no unit a
     `position`; a `PutStatic` revision keeps the country.
   - Units players occupy and their DCS groups are adopted entities: `ListWorld`,
     `WatchWorld` and `QueryArea` serve them with `managed` false, DCS names as labels,
     state `LIVE`, revisions 0. `WorldFilter.managed_only` leaves them out. They carry
     position, `speed`, `sampled` and `flight_state` (`GROUND`, `AIR`, else
     `UNSPECIFIED`) with `flight_state_at`. A watch sends a unit again when it starts
     or stops moving or changes flight state; read the current `speed` and stamps with
     `ListWorld` or `QueryArea`. They take effects, marks, drawings, menu
     items and attack orders. `PutGroup`, `SetOrder`, `SetOptions`, `Materialize`,
     `Dematerialize`, `RemoveEntity`, `ResolveMember`, `SetLostPolicy` and `Capture` on
     one fail with `UNMANAGED_ENTITY` (checked before the other fields), ended or not.
     Skip `managed` false when you pick what to materialize.
   - An adoption ends at the unit's `OBJECT_GONE` (`alive` false, or `left`), the group's
     at its last unit's, and at a new agent boot, mission load or campaign. The watcher
     gets the last state, then a `Removal` with `REMOVAL_CAUSE_ADOPTION_ENDED`. A
     unit's ID never returns; a group's returns when a player takes another unit of the
     same group in the same mission. Its marks, drawings and menu items stay stored
     and belong to it again, but are not sent to DCS again (UNVERIFIED whether DCS
     still shows them).
     An ended entity is not an attack target.
   - `WorldEvent.initiator_state` and `target_state` (`UnitSnapshot`: position, `sampled`,
     `speed`, `flight_state`, `flight_state_at`) are set on `PLAYER_LEAVE_UNIT`, `LAND`,
     `TAKEOFF`, `CRASH`, `DEAD` and `UNIT_LOST` for units the store holds. Read them on
     the leave event to tell how a flight ended. The platform gives no verdict; the
     controller decides.
   - A move to another crew station is `LEAVE_UNIT` then `ENTER_UNIT` with the new
     `seat`, in the same unit. `SendChat` with a `ucid` reaches a connected
     player who holds no slot.
   - A group or static takes the coalition the mission gives its country. Place a
     neutral object with a country the campaign's mission file lists as neutral, or set a
     country's side with `UpdateMission` `coalitions`.
   - A campaign runs on one mission file, named by `CreateCampaign` `mission_file`, in
     the operator's mission folder. Its `theatre` is the campaign's only theater. The
     sidecar never writes the file; it loads play copies built from it, at an
     activation, a `Reload` and every DCS start.
   - Weather, briefing text, briefing images, forced options, coalitions and mission
     files take effect at the next load. Add files with `SetMissionFile` first, then
     `UpdateMission` (field mask over `NextMission`; `GetMission` reads it), then
     `Reload`. Set only the weather fields you change in `conditions`; the mission
     file keeps the rest. Play or show a file after the load by its name (`DoEffect`
     `sound`, `picture`, `broadcast`).
   - While the campaign's mission does not run (a load is owed, or someone loaded
     another mission), the sidecar spawns, destroys and sets nothing. `DoEffect`,
     `Capture`, `Materialize`, `InvokeLua` and `EvalLua` return `MISSION_NOT_LOADED`;
     every other call is stored and takes effect once the campaign's mission runs.
     Read the reasons in `GetServerStatus`. With `load_owed`, wait for the load. With
     `load_failed`, fix the cause the status names, then call `Reload`. With
     `other_mission`, call `Reload` to bring the campaign's mission back.
4. Test against the fake sidecar before a real server:
   `nanoprobe-fake-sidecar --listen 127.0.0.1:47311` from a release folder (on macOS,
   the `macos-universal` archive; `docs/install.md`, "macOS"), or
   `cargo run -p nanoprobe-fake-sidecar -- --listen 127.0.0.1:47311` in a checkout.
   `--run PROGRAM [ARGS...]` runs a test with `NANOPROBE_ADDR` set and exits with its
   code. It simulates DCS; passing against it does not prove behavior on a real server
   (`docs/controller-guide.md`, "Test without DCS").

## Running nanoprobe on a server

Read the operator guide, then `docs/install.md` for the steps.

- Nothing goes into the DCS install. Install writes only into the Saved Games profile.
- Run `nanoprobe doctor` after every install, upgrade and DCS update.
- `nanoprobe-sidecar health --config sidecar.toml` exits 0 `healthy`, 1 `hung`,
  2 `gone`, 3 `disabled`, 4 no answer. nanoprobe never restarts DCS; the host does.
- Never read or copy `serverSettings.lua`, `network.vault`, token files, or
  `autoexec.cfg` beyond its two `net.*` keys.
- Uninstall deletes the profile's `nanoprobe/` folder, a mission folder there
  included. Move the campaigns' mission files and template files out first.
- Back up every campaign before an upgrade. A newer sidecar migrates the store, and
  there is no downgrade.

## Contributing to nanoprobe itself

Read `AGENTS.md` at the repository root. It holds the project's rules and the
contributor workflow.
