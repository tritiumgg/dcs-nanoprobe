//! `sidecar <name> --part players-in-world`: player aircraft in the World
//! service and flight state on a running DCS (spec/world.md, "Adopted
//! entities" and "Flight state"; ADR 0056).
//!
//! The run makes a test template from the committed Caucasus one with two
//! blue TF-51D client slots (`crate::miz_clients`): one in the air, one on
//! the ground at Kutaisi. It activates a campaign with that template, then:
//!
//! 1. `ai`: three managed AI groups, given DCS tasks directly in the mission
//!    scripting environment, since the API has no landing order: a UH-1H
//!    told to land in a field for 30 s; a Su-25T given one waypoint over
//!    Senaki-Kolkhi, after which DCS's AI lands at the nearest airbase
//!    (LIVE, docs/results/2026-12-01-players-in-the-world.md), and given a
//!    route away the moment DCS reports its runway touch or landing (a
//!    touch-and-go); a Su-25T made 40 m above the ground at 45 m/s, below
//!    flying speed, with no task (a hard landing or a crash). It
//!    records the sidecar's `Unit.flight_state` as it changes, the world
//!    events with their `initiator_state`, and what DCS itself reports
//!    (`lua/experiments/players-in-world/flight-watch.lua`).
//! 2. `players`: with one client connected, moves it with
//!    `net.force_player_slot` into the air slot, out, into the ground slot,
//!    restarts the sidecar's container, and moves it out. For each it
//!    records the adopted group and unit, the leave event, the world
//!    changes after the leave (the `Removal` and its cause), DCS's own read
//!    of the unit in the leave's handler and at the next two timer ticks,
//!    and after the restart whether the same IDs come back with a flight
//!    state.
//!
//! With `NP_PIW_GO=<folder>`, each player step that the person at the client
//! sees waits until a file named after the step exists in that folder
//! (`join`, `air`, `leave-air`, `ground`, `leave-ground`), so the person can
//! watch each one; without it the steps run at once. The run removes the
//! groups it made; the caller restores the target.

use std::collections::BTreeMap;
use std::path::PathBuf;

use nanoprobe_sidecar::ids::{CampaignId, EntityId, NameKind, name};

use super::payload_preset::obj;
use super::*;

/// The recorder, with placeholders.
const WATCH: &str = include_str!("../../../../lua/experiments/players-in-world/flight-watch.lua");
/// The template file's name in the listed folder.
const FILE: &str = "np-players-in-world.miz";
/// The client groups and their units' names.
const AIR: &str = "np-air";
const GROUND: &str = "np-ground";
/// The client aircraft: free with DCS World (PRIOR).
const CLIENT_TYPE: &str = "TF-51D";
/// The airbase the ground slot is at and the one the touch-and-go uses.
const PARK_AT: &str = "Kutaisi";
const TOUCH_AT: &str = "Senaki-Kolkhi";
/// The field the helicopter lands in: a hello point, on land (LIVE,
/// `sidecar` checks it with `land.getSurfaceType`).
const FIELD: (f64, f64) = crate::sidecar::HELLO_POINTS[0];
/// How long the AI cases may take, model seconds of holds.
const AI_LIMIT: Duration = Duration::from_secs(15 * 60);
/// Model seconds a hold runs between reads.
const HOLD_S: f64 = 5.0;
/// How long a player step waits for what it looks for. A client moved into
/// a slot waits at the briefing until the person at it presses FLY, and DCS
/// makes the aircraft only then (LIVE, docs/results/2026-12-01-players-in-the-world.md).
const STEP_LIMIT: Duration = Duration::from_secs(600);
/// How long a go file is waited for.
const GO_LIMIT: Duration = Duration::from_secs(45 * 60);

/// Run the part; the result goes under `players_in_world`.
pub fn drive(
    run: &dyn Live,
    endpoint: &str,
    token: &str,
    restart_sidecar: &dyn Fn() -> Result<(), String>,
    results: &mut Value,
) -> Result<(), String> {
    let mut v = json!({});
    let out = steps(run, endpoint, token, restart_sidecar, &mut v);
    let stopped = run.eval("sse", "piw-watch-stop", &watch("stop", &[], "", "{}"), 60);
    v["dcs_log"] = stopped.unwrap_or_else(|e| json!({ "error": e }));
    let removed = run
        .profile()
        .remove_file(&format!("{}/own/{FILE}", crate::sidecar::MISSIONS_DIR));
    v["template_removed"] = json!(removed.is_ok());
    if let Err(e) = &out {
        v["error"] = json!(e);
    }
    v["pass"] = json!(out.is_ok() && verdict(&v));
    println!(
        "   {} players-in-world",
        if v["pass"] == json!(true) {
            "ok  "
        } else {
            "FAIL"
        }
    );
    results["players_in_world"] = v;
    out
}

/// The recorder's source for `action`.
fn watch(action: &str, names: &[String], touch_group: &str, touch_route: &str) -> String {
    let list: Vec<String> = names.iter().map(|n| format!("{n:?}")).collect();
    WATCH
        .replace("'<action>'", &format!("{action:?}"))
        .replace("{--[[names]]}", &format!("{{ {} }}", list.join(", ")))
        .replace("'<touch_group>'", &format!("{touch_group:?}"))
        .replace("{--[[touch_route]]}", touch_route)
}

fn steps(
    run: &dyn Live,
    endpoint: &str,
    token: &str,
    restart_sidecar: &dyn Fn() -> Result<(), String>,
    v: &mut Value,
) -> Result<(), String> {
    let mut api = Api::connect(endpoint, token)?;
    let generation = api.status()?.now.map_or(0, |n| n.mission_generation);

    println!("== players-in-world: places");
    let places = run.eval(
        "sse",
        "piw-places",
        &format!(
            "local out = {{}}\nfor _, n in ipairs({{ {PARK_AT:?}, {TOUCH_AT:?} }}) do local b = Airbase.getByName(n)\n  \
             local p = b:getPoint()\n  out[n] = {{ id = b:getID(), x = p.x, z = p.z, y = p.y, surface = land.getSurfaceType({{ x = p.x, y = p.z }}) }}\nend\n\
             out.field = {{ y = land.getHeight({{ x = {fx}, y = {fz} }}), surface = land.getSurfaceType({{ x = {fx}, y = {fz} }}) }}\nreturn out\n",
            fx = FIELD.0,
            fz = FIELD.1
        ),
        60,
    )?;
    v["places"] = places.clone();
    let num = |p: &Value, k: &str| {
        p[k].as_f64()
            .ok_or_else(|| format!("places: no {k} in {p}"))
    };
    let park = &places[PARK_AT];
    let touch = &places[TOUCH_AT];
    let (park_x, park_z, park_y) = (num(park, "x")?, num(park, "z")?, num(park, "y")?);
    let (touch_x, touch_z, touch_y) = (num(touch, "x")?, num(touch, "z")?, num(touch, "y")?);
    let touch_id = touch["id"].as_u64().ok_or("places: no airbase ID")?;
    let field_y = num(&places["field"], "y")?;

    println!("== players-in-world: a template with two client slots");
    let groups = [
        crate::miz_clients::Group {
            name: AIR.into(),
            r#type: CLIENT_TYPE.into(),
            start: crate::miz_clients::Start::Air,
            x: park_x - 15_000.0,
            y: park_z - 15_000.0,
            alt: 2000.0,
            speed: 120.0,
        },
        crate::miz_clients::Group {
            name: GROUND.into(),
            r#type: CLIENT_TYPE.into(),
            start: crate::miz_clients::Start::Ground,
            x: park_x,
            y: park_z,
            alt: park_y,
            speed: 0.0,
        },
    ];
    let template = crate::miz::generate(
        CAUCASUS,
        &crate::miz::Changes {
            client_groups: groups.to_vec(),
            ..crate::miz::Changes::default()
        },
    )?;
    run.profile().write(
        &format!("{}/own/{FILE}", crate::sidecar::MISSIONS_DIR),
        &template,
    )?;
    let c = api.create("players-in-world-live", &["Caucasus"], false)?;
    let req = pb::SetCampaignTemplateRequest {
        write: api.write("template", c),
        theater: "Caucasus".into(),
        path: run.template_path(FILE),
    };
    api.rt
        .block_on(api.campaigns.set_campaign_template(req))
        .map_err(status_text("SetCampaignTemplate"))?;
    let req = pb::ActivateCampaignRequest {
        lease: api.lease.clone(),
        campaign_id: c,
        idempotency: api.key("activate"),
    };
    api.rt
        .block_on(api.campaigns.activate_campaign(req))
        .map_err(status_text("ActivateCampaign"))?;
    loaded(run, &mut api, "Caucasus", generation)?;
    let slots = run.eval(
        "hook",
        "piw-slots",
        "local out = {}\nfor _, s in ipairs(DCS.getAvailableSlots('blue') or {}) do out[#out + 1] = { unitId = tostring(s.unitId), groupName = tostring(s.groupName), type = tostring(s.type) } end\nreturn out\n",
        60,
    )?;
    v["slots"] = slots.clone();
    let slot = |group: &str| -> Result<String, String> {
        slots
            .as_array()
            .and_then(|a| a.iter().find(|s| s["groupName"] == json!(group)))
            .and_then(|s| s["unitId"].as_str().map(str::to_owned))
            .ok_or_else(|| format!("no slot for {group} in {slots}"))
    };
    let (air_slot, ground_slot) = (slot(AIR)?, slot(GROUND)?);

    let mut seen = Seen::default();
    // NP_PIW_SKIP_AI=1 runs the player steps alone, with the recorder on the
    // client units only.
    if std::env::var_os("NP_PIW_SKIP_AI").is_some() {
        let names = [format!("{AIR}-1"), format!("{GROUND}-1")];
        run.eval("sse", "piw-watch", &watch("install", &names, "", "{}"), 60)?;
    } else {
        ai(
            run,
            &mut api,
            c,
            (touch_x, touch_z, touch_y, touch_id),
            field_y,
            &mut seen,
            v,
        )?;
    }
    // NP_PIW_SKIP_PLAYERS=1 runs the AI cases alone.
    if std::env::var_os("NP_PIW_SKIP_PLAYERS").is_some() {
        v["events"] = json!(seen.events);
        return Ok(());
    }
    players(
        run,
        &mut api,
        endpoint,
        token,
        c,
        &air_slot,
        &ground_slot,
        restart_sidecar,
        &mut seen,
        v,
    )?;
    v["events"] = json!(seen.events);
    Ok(())
}

/// What the run has read from the sidecar so far.
#[derive(Default)]
struct Seen {
    after: u64,
    events: Vec<Value>,
    /// Each watched unit's flight state changes: (unit, state, stamp).
    states: BTreeMap<u64, Vec<Value>>,
}

fn stamp(s: Option<&pb::Stamp>) -> Value {
    s.map_or(Value::Null, |s| {
        json!({ "model_time": s.model_time, "generation": s.mission_generation, "frame": s.frame })
    })
}

fn flight(s: i32) -> String {
    pb::FlightState::try_from(s).map_or_else(|_| s.to_string(), |f| f.as_str_name().into())
}

fn snapshot(s: Option<&pb::UnitSnapshot>) -> Value {
    s.map_or(Value::Null, |s| {
        json!({
            "flight_state": flight(s.flight_state),
            "flight_state_at": stamp(s.flight_state_at.as_ref()),
            "speed": s.speed,
            "alt": s.position.as_ref().map(|p| p.alt),
            "sampled": stamp(s.sampled.as_ref()),
        })
    })
}

fn unit_json(u: &pb::Unit) -> Value {
    json!({
        "id": u.id,
        "group_id": u.group_id,
        "label": u.label,
        "type": u.r#type,
        "alive": u.alive,
        "left": pb::UnitLeft::try_from(u.left).map_or_else(|_| u.left.to_string(), |l| l.as_str_name().into()),
        "flight_state": flight(u.flight_state),
        "flight_state_at": stamp(u.flight_state_at.as_ref()),
        "speed": u.speed,
        "alt": u.position.as_ref().map(|p| p.alt),
        "sampled": stamp(u.sampled.as_ref()),
    })
}

fn group_json(g: &pb::Group) -> Value {
    json!({
        "id": g.id,
        "label": g.label,
        "managed": g.managed,
        "state": state_name(g.state),
        "units": g.units.iter().map(unit_json).collect::<Vec<_>>(),
    })
}

/// Every group in the world now, and the revision.
fn world(api: &mut Api, c: u64) -> Result<(u64, Vec<pb::Group>), String> {
    let mut client = api.world.clone();
    api.rt.block_on(async move {
        let mut s = client
            .list_world(pb::ListWorldRequest {
                filter: Some(pb::WorldFilter {
                    campaign_id: c,
                    kinds: vec![pb::EntityKind::Group as i32],
                    ..pb::WorldFilter::default()
                }),
            })
            .await
            .map_err(status_text("ListWorld"))?
            .into_inner();
        let (mut revision, mut groups) = (0, Vec::new());
        while let Some(page) = s.message().await.map_err(status_text("ListWorld"))? {
            revision = page.revision;
            groups.extend(page.entities.into_iter().filter_map(|e| match e.kind {
                Some(entity::Kind::Group(g)) => Some(g),
                _ => None,
            }));
        }
        Ok((revision, groups))
    })
}

/// Read the world events since the last read, and each watched unit's
/// flight state; record what changed.
fn read(api: &mut Api, c: u64, watched: &[u64], seen: &mut Seen) -> Result<(), String> {
    loop {
        let r = api
            .rt
            .block_on(api.events.read_events(pb::ReadEventsRequest {
                filter: Some(pb::EventFilter {
                    campaign_id: c,
                    ..pb::EventFilter::default()
                }),
                after_sequence: seen.after,
                limit: 500,
            }))
            .map_err(status_text("ReadEvents"))?
            .into_inner();
        for e in &r.events {
            seen.after = seen.after.max(e.sequence);
            let entry = match &e.body {
                Some(pb::event::Body::World(w)) => json!({
                    "sequence": e.sequence,
                    "stamp": stamp(e.stamp.as_ref()),
                    "kind": "world",
                    "dcs_id": w.dcs_id,
                    "name": w.name,
                    "initiator_id": w.initiator_id,
                    "target_id": w.target_id,
                    "initiator_type": w.initiator_type,
                    "place": w.place,
                    "initiator_state": snapshot(w.initiator_state.as_ref()),
                    "target_state": snapshot(w.target_state.as_ref()),
                    "players": w.initiator_players.len(),
                }),
                Some(pb::event::Body::Player(p)) => json!({
                    "sequence": e.sequence,
                    "stamp": stamp(e.stamp.as_ref()),
                    "kind": "player",
                    "player_kind": pb::PlayerEventKind::try_from(p.kind).map_or_else(|_| p.kind.to_string(), |k| k.as_str_name().into()),
                    "unit_id": p.unit_id,
                }),
                _ => continue,
            };
            println!("   event {entry}");
            seen.events.push(entry);
        }
        if !r.more {
            break;
        }
    }
    let (_, groups) = world(api, c)?;
    for u in groups.iter().flat_map(|g| g.units.iter()) {
        if !watched.contains(&u.id) {
            continue;
        }
        let list = seen.states.entry(u.id).or_default();
        let now = json!({ "flight_state": flight(u.flight_state), "at": stamp(u.flight_state_at.as_ref()), "alive": u.alive });
        if list
            .last()
            .is_none_or(|l| l["flight_state"] != now["flight_state"] || l["alive"] != now["alive"])
        {
            println!("   unit {} {now}", u.id);
            list.push(now);
        }
    }
    Ok(())
}

fn aircraft(
    label: &str,
    ty: &str,
    category: pb::GroupCategory,
    at: (f64, f64, f64),
    speed: f64,
) -> pb::GroupSpec {
    pb::GroupSpec {
        label: label.into(),
        country: 2,
        category: category as i32,
        units: vec![pb::UnitSpec {
            r#type: ty.into(),
            label: format!("{label}-0"),
            position: Some(pb::Position {
                alt: at.2,
                ..caucasus(at.0, at.1)
            }),
            skill: "High".into(),
            extra: Some(obj(json!({ "speed": speed, "alt_type": "BARO" }))),
            ..pb::UnitSpec::default()
        }],
        ..pb::GroupSpec::default()
    }
}

/// The AI cases.
fn ai(
    run: &dyn Live,
    api: &mut Api,
    c: u64,
    touch: (f64, f64, f64, u64),
    field_y: f64,
    seen: &mut Seen,
    v: &mut Value,
) -> Result<(), String> {
    println!("== players-in-world: AI landing in a field, touch-and-go, flight into the ground");
    let (tx, tz, ty, _) = touch;
    let specs = [
        aircraft(
            "np-heli",
            "UH-1H",
            pb::GroupCategory::Helicopter,
            (FIELD.0 - 3000.0, FIELD.1, field_y + 300.0),
            40.0,
        ),
        aircraft(
            "np-touch",
            "Su-25T",
            pb::GroupCategory::Airplane,
            (tx - 15_000.0, tz, ty + 600.0),
            150.0,
        ),
        aircraft(
            "np-crash",
            "Su-25T",
            pb::GroupCategory::Airplane,
            (FIELD.0 + 4_000.0, FIELD.1 + 4_000.0, field_y + 40.0),
            45.0,
        ),
    ];
    // The recorder is on before the aircraft made below flying speed exists:
    // it may die in the step that spawns it, and never be live. It watches
    // every unit of the campaign, by the platform names' prefix.
    let [heli, touch_spec, crash_spec] = specs;
    let mut made = Vec::new();
    for s in [heli, touch_spec] {
        made.push(super::payload_preset::put(api, c, s).map_err(|s| format!("PutGroup: {s:?}"))?);
    }
    let first = name(NameKind::Unit, CampaignId(c), EntityId(made[0].unit_ids[0]));
    let prefix = format!("{}*", &first[..6]);
    // Away from the runway on the runway's line is not known; north 20 km
    // at 1,500 m is away from it whatever the runway's heading.
    let route_away = format!(
        "{{ {{ type = 'Turning Point', action = 'Turning Point', x = {x}, y = {z}, alt = 1500, alt_type = 'BARO', speed = 150 }} }}",
        x = tx + 20_000.0,
        z = tz
    );
    let touch_group = name(NameKind::Group, CampaignId(c), EntityId(made[1].group_id));
    run.eval(
        "sse",
        "piw-watch",
        &watch(
            "install",
            &[prefix, format!("{AIR}-1"), format!("{GROUND}-1")],
            &touch_group,
            &route_away,
        ),
        60,
    )?;
    made.push(
        super::payload_preset::put(api, c, crash_spec).map_err(|s| format!("PutGroup: {s:?}"))?,
    );
    for m in &made[..2] {
        live(run, api, c, m.group_id)?;
    }
    let units: Vec<u64> = made.iter().map(|m| m.unit_ids[0]).collect();
    let unit_names: Vec<String> = units
        .iter()
        .map(|u| name(NameKind::Unit, CampaignId(c), EntityId(*u)))
        .collect();
    let group_names: Vec<String> = made
        .iter()
        .map(|m| name(NameKind::Group, CampaignId(c), EntityId(m.group_id)))
        .collect();
    v["ai"] = json!({ "groups": made.iter().map(|m| m.group_id).collect::<Vec<_>>(), "units": units, "names": unit_names });

    let tasks = format!(
        "local out = {{}}\nlocal function task(g, t) local grp = Group.getByName(g) if not grp then return 'no group' end local ok, e = pcall(function() grp:getController():setTask(t) end) return ok and 'ok' or tostring(e) end\n\
         out.heli = task({heli:?}, {{ id = 'Land', params = {{ point = {{ x = {fx}, y = {fz} }}, durationFlag = true, duration = 30 }} }})\n\
         out.touch = task({touch:?}, {{ id = 'Mission', params = {{ route = {{ points = {{\n  \
           {{ type = 'Turning Point', action = 'Turning Point', x = {tx}, y = {tz}, alt = {aa}, alt_type = 'BARO', speed = 120 }} }} }} }} }})\n\
         return out\n",
        heli = group_names[0],
        touch = group_names[1],
        fx = FIELD.0,
        fz = FIELD.1,
        aa = ty + 600.0,
    );
    v["ai"]["tasks"] = run.eval("sse", "piw-tasks", &tasks, 60)?;
    println!("   tasks {}", v["ai"]["tasks"]);

    let deadline = Instant::now() + AI_LIMIT;
    let done = |seen: &Seen| {
        let has = |unit: u64, id: u32| {
            seen.events
                .iter()
                .any(|e| e["initiator_id"] == json!(unit) && e["dcs_id"] == json!(id))
        };
        let after = |unit: u64, first: u32, then: u32| {
            let at = |id: u32| {
                seen.events
                    .iter()
                    .filter(|e| e["initiator_id"] == json!(unit) && e["dcs_id"] == json!(id))
                    .map(|e| e["sequence"].as_u64().unwrap_or(0))
                    .collect::<Vec<_>>()
            };
            let f = at(first);
            f.first().is_some_and(|f| at(then).iter().any(|t| t > f))
        };
        // Heli: a landing and a takeoff after it. Touch: a landing or a
        // runway touch, and a takeoff after it. Crash: a crash or a death.
        let heli = after(units[0], 4, 3);
        let touch = (has(units[1], 4) || has(units[1], 55))
            && (after(units[1], 4, 3) || after(units[1], 55, 54));
        let crash = has(units[2], 5) || has(units[2], 8) || has(units[2], 30);
        (heli, touch, crash)
    };
    let mut ended = (false, false, false);
    while Instant::now() < deadline {
        api.keep();
        run.hold(HOLD_S)?;
        read(api, c, &units, seen)?;
        ended = done(seen);
        if ended == (true, true, true) {
            break;
        }
    }
    // A last stretch so a late read after the last event is seen.
    run.hold(HOLD_S * 2.0)?;
    read(api, c, &units, seen)?;
    v["ai"]["ended"] = json!({ "heli": ended.0, "touch": ended.1, "crash": ended.2 });
    v["ai"]["states"] = json!(
        units
            .iter()
            .map(|u| (
                u.to_string(),
                seen.states.get(u).cloned().unwrap_or_default()
            ))
            .collect::<BTreeMap<_, _>>()
    );
    v["ai"]["dcs"] = run.eval("sse", "piw-watch-read", &watch("read", &[], "", "{}"), 60)?;
    let (_, groups) = world(api, c)?;
    v["ai"]["world"] = json!(
        groups
            .iter()
            .filter(|g| g.managed)
            .map(group_json)
            .collect::<Vec<_>>()
    );
    for m in &made {
        let req = pb::RemoveEntityRequest {
            write: api.write("remove", c),
            entity_id: m.group_id,
        };
        if let Err(e) = api.rt.block_on(api.commands.remove_entity(req)) {
            println!("   remove {}: {e:?}", m.group_id);
        }
    }
    Ok(())
}

/// Wait for the go file `step` when `NP_PIW_GO` names a folder.
fn go(run: &dyn Live, api: &mut Api, step: &str, what: &str) -> Result<(), String> {
    let Some(dir) = std::env::var_os("NP_PIW_GO").map(PathBuf::from) else {
        return Ok(());
    };
    let file = dir.join(step);
    println!("== WAIT {step}: {what} (touch {})", file.display());
    let deadline = Instant::now() + GO_LIMIT;
    while !file.exists() {
        if Instant::now() > deadline {
            return Err(format!("{step}: no go within {GO_LIMIT:?}"));
        }
        api.keep();
        if run.hold(3.0).is_err() {
            std::thread::sleep(Duration::from_secs(3));
        }
    }
    println!("== GO {step}");
    Ok(())
}

/// The player ID of the one client connected, in the hook state.
const CLIENT: &str = "local me = net.get_my_player_id()\nlocal id\nfor _, p in ipairs(net.get_player_list() or {}) do if p ~= me then id = p end end\n";

fn force(run: &dyn Live, step: &str, side: u32, slot: &str) -> Result<Value, String> {
    run.eval(
        "hook",
        &format!("piw-{step}"),
        &format!("{CLIENT}if not id then error('no client connected') end\nlocal ok = net.force_player_slot(id, {side}, {slot:?})\nreturn {{ ok = ok, side = net.get_player_info(id, 'side'), slot = net.get_player_info(id, 'slot') }}\n"),
        60,
    )
}

/// The adopted group whose unit is `label`, once its flight state is known.
fn adopted(run: &dyn Live, api: &mut Api, c: u64, label: &str) -> Result<pb::Group, String> {
    let found = wait(
        run,
        api,
        STEP_LIMIT,
        &format!("{label} adopted with a flight state"),
        |api| {
            let (_, groups) = world(api, c)?;
            Ok(groups.into_iter().find(|g| {
                !g.managed
                    && g.units.iter().any(|u| {
                        u.label == label
                            && u.alive
                            && u.left == 0
                            && u.flight_state != pb::FlightState::Unspecified as i32
                    })
            }))
        },
    );
    found.or_else(|e| {
        // What the World service and the Players service hold, for the
        // failure's record.
        let (_, groups) = world(api, c)?;
        let unmanaged: Vec<Value> = groups
            .iter()
            .filter(|g| !g.managed)
            .map(group_json)
            .collect();
        let players = api
            .rt
            .block_on(api.players.list_players(pb::ListPlayersRequest {
                include_offline: false,
            }))
            .map(|r| {
                r.into_inner()
                    .players
                    .iter()
                    .map(|p| json!({ "connected": p.connected, "unit_id": p.unit_id, "coalition": p.coalition }))
                    .collect::<Vec<_>>()
            })
            .map_err(|s| format!("{s:?}"));
        let mut seen = Seen::default();
        let events = read(api, c, &[], &mut seen).map(|()| {
            seen.events
                .iter()
                .map(|e| json!([e["dcs_id"], e["initiator_id"], e["initiator_type"]]))
                .collect::<Vec<_>>()
        });
        let dcs = run.eval("sse", "piw-watch-fail", &watch("read", &[], "", "{}"), 60);
        Err(format!(
            "{e}; unmanaged groups {}; players {players:?}; events {events:?}; dcs {dcs:?}",
            json!(unmanaged)
        ))
    })
}

/// The world changes after `since`, read for a few seconds.
fn changes_since(api: &mut Api, c: u64, since: u64) -> Result<Vec<Value>, String> {
    let mut world = api.world.clone();
    api.rt.block_on(async move {
        let mut s = world
            .watch_world(pb::WatchWorldRequest {
                filter: Some(pb::WorldFilter {
                    campaign_id: c,
                    kinds: vec![pb::EntityKind::Group as i32],
                    ..pb::WorldFilter::default()
                }),
                since_revision: since,
                ..pb::WatchWorldRequest::default()
            })
            .await
            .map_err(status_text("WatchWorld"))?
            .into_inner();
        let mut out = Vec::new();
        let end = tokio::time::Instant::now() + Duration::from_secs(5);
        while let Ok(m) = tokio::time::timeout_at(end, s.message()).await {
            let Some(m) = m.map_err(status_text("WatchWorld"))? else {
                break;
            };
            for ch in m.changes {
                let entry = match ch.change {
                    Some(pb::world_change::Change::Upsert(pb::Entity { kind: Some(entity::Kind::Group(g)) })) => {
                        json!({ "revision": m.revision, "upsert": group_json(&g) })
                    }
                    Some(pb::world_change::Change::Removal(r)) => json!({
                        "revision": m.revision,
                        "removal": r.id,
                        "cause": pb::RemovalCause::try_from(r.cause).map_or_else(|_| r.cause.to_string(), |c| c.as_str_name().into()),
                    }),
                    Some(pb::world_change::Change::RemovedId(id)) => json!({ "revision": m.revision, "removed_id": id }),
                    _ => continue,
                };
                out.push(entry);
            }
        }
        Ok(out)
    })
}

/// One leave: move the client out of its slot and record what follows.
fn leave(
    run: &dyn Live,
    api: &mut Api,
    c: u64,
    step: &str,
    group: &pb::Group,
    seen: &mut Seen,
) -> Result<Value, String> {
    let unit = group
        .units
        .iter()
        .find(|u| u.alive)
        .map(|u| u.id)
        .unwrap_or_default();
    let (since, _) = world(api, c)?;
    let moved = force(run, step, 0, "")?;
    run.hold(HOLD_S)?;
    read(api, c, &[unit], seen)?;
    let event = seen
        .events
        .iter()
        .rev()
        .find(|e| e["dcs_id"] == json!(21) && e["initiator_id"] == json!(unit))
        .cloned();
    let changes = changes_since(api, c, since)?;
    let removal = changes
        .iter()
        .find(|ch| ch["removal"] == json!(group.id))
        .map(|ch| ch["cause"].clone());
    Ok(
        json!({ "unit": unit, "moved": moved, "leave_event": event, "changes": changes, "removal_cause": removal }),
    )
}

#[allow(clippy::too_many_arguments)]
fn players(
    run: &dyn Live,
    api: &mut Api,
    endpoint: &str,
    token: &str,
    c: u64,
    air_slot: &str,
    ground_slot: &str,
    restart_sidecar: &dyn Fn() -> Result<(), String>,
    seen: &mut Seen,
    v: &mut Value,
) -> Result<(), String> {
    println!("== players-in-world: players");
    go(
        run,
        api,
        "join",
        "connect one client to the server, in no slot",
    )?;
    let present = wait(run, api, GO_LIMIT, "a client connected", |api| {
        let r = api
            .rt
            .block_on(api.players.list_players(pb::ListPlayersRequest {
                include_offline: false,
            }))
            .map_err(status_text("ListPlayers"))?
            .into_inner();
        Ok(r.players
            .iter()
            .any(|p| p.connected)
            .then_some(r.players.len()))
    })?;
    v["players"] = json!({ "connected": present });

    go(
        run,
        api,
        "air",
        "the client is moved into the air-start slot",
    )?;
    let moved = force(run, "air", 2, air_slot)?;
    let air = adopted(run, api, c, &format!("{AIR}-1"))?;
    read(api, c, &[], seen)?;
    v["players"]["air"] = json!({ "moved": moved, "group": group_json(&air) });

    go(
        run,
        api,
        "leave-air",
        "the client leaves the air-start aircraft in flight",
    )?;
    v["players"]["leave_air"] = leave(run, api, c, "leave-air", &air, seen)?;

    go(
        run,
        api,
        "ground",
        "the client is moved into the ground slot",
    )?;
    let moved = force(run, "ground", 2, ground_slot)?;
    let ground = adopted(run, api, c, &format!("{GROUND}-1"))?;
    v["players"]["ground"] = json!({ "moved": moved, "group": group_json(&ground) });

    println!("== players-in-world: sidecar restart with the client in the ground slot");
    let (before, _) = world(api, c)?;
    restart_sidecar()?;
    *api = wait_connect(endpoint, token)?;
    let back = adopted(run, api, c, &format!("{GROUND}-1"))?;
    let resumed = changes_since(api, c, before);
    v["players"]["restart"] = json!({
        "revision_before": before,
        "group_before": group_json(&ground),
        "group_after": group_json(&back),
        "same_group": back.id == ground.id,
        "same_unit": back.units.iter().map(|u| u.id).collect::<Vec<_>>() == ground.units.iter().map(|u| u.id).collect::<Vec<_>>(),
        "resume": resumed.map_or_else(|e| json!({ "error": e }), |r| json!(r)),
    });

    go(
        run,
        api,
        "leave-ground",
        "the client leaves the parked aircraft",
    )?;
    v["players"]["leave_ground"] = leave(run, api, c, "leave-ground", &back, seen)?;
    v["players"]["dcs"] = run.eval("sse", "piw-watch-read2", &watch("read", &[], "", "{}"), 60)?;
    Ok(())
}

/// Connect again after the sidecar's restart, for up to a minute.
fn wait_connect(endpoint: &str, token: &str) -> Result<Api, String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match Api::connect(endpoint, token) {
            Ok(api) => return Ok(api),
            Err(e) if Instant::now() > deadline => return Err(format!("after the restart: {e}")),
            Err(_) => std::thread::sleep(Duration::from_secs(2)),
        }
    }
}

/// The run's verdict on the platform's ruled behavior. The DCS facts the
/// run is for (which events, which `OBJECT_GONE` reason, the unit at the
/// first pump) are recorded, not judged.
fn verdict(v: &Value) -> bool {
    verdict_of(
        v,
        std::env::var_os("NP_PIW_SKIP_AI").is_some(),
        std::env::var_os("NP_PIW_SKIP_PLAYERS").is_some(),
    )
}

/// The judging logic of [`verdict`], with the two skip flags as arguments.
fn verdict_of(v: &Value, skip_ai: bool, skip_players: bool) -> bool {
    let p = &v["players"];
    // The leave names the unit and carries its last state, the watch reads
    // the unit as it left (UNIT_LEFT_MISSING, the reason DCS gives: LIVE,
    // docs/results/2026-12-01-players-in-the-world.md) and then the removal.
    let leave_state = |k: &str, want: &str| {
        let unit = &p[k]["unit"];
        let left_missing = p[k]["changes"].as_array().is_some_and(|c| {
            c.iter().any(|ch| {
                ch["upsert"]["units"].as_array().is_some_and(|us| {
                    us.iter()
                        .any(|u| &u["id"] == unit && u["left"] == json!("UNIT_LEFT_MISSING"))
                })
            })
        });
        p[k]["leave_event"]["initiator_id"] == *unit
            && p[k]["leave_event"]["initiator_state"]["flight_state"] == json!(want)
            && p[k]["removal_cause"] == json!("REMOVAL_CAUSE_ADOPTION_ENDED")
            && left_missing
    };
    let adopted = |k: &str, want: &str| {
        p[k]["group"]["managed"] == json!(false)
            && p[k]["group"]["units"][0]["flight_state"] == json!(want)
    };
    let air_known = adopted("air", "FLIGHT_STATE_AIR");
    let ground_known = adopted("ground", "FLIGHT_STATE_GROUND");
    // The helicopter's LAND carries GROUND and its TAKEOFF AIR.
    let heli = v["ai"]["units"][0].clone();
    let heli_state = |id: u32, want: &str| {
        v["events"].as_array().is_some_and(|es| {
            es.iter().any(|e| {
                e["initiator_id"] == heli
                    && e["dcs_id"] == json!(id)
                    && e["initiator_state"]["flight_state"] == json!(want)
            })
        })
    };
    // The aircraft sent into the ground ends with a CRASH or UNIT_LOST that
    // carries its last flight state, and never with a LAND.
    let crash_unit = v["ai"]["units"][2].clone();
    let crash_events = |id: u32| {
        v["events"].as_array().map_or_else(Vec::new, |es| {
            es.iter()
                .filter(|e| e["initiator_id"] == crash_unit && e["dcs_id"] == json!(id))
                .cloned()
                .collect::<Vec<_>>()
        })
    };
    let crash_ok = v["ai"]["ended"]["crash"] == json!(true)
        && !crash_unit.is_null()
        && crash_events(4).is_empty()
        && [5, 30].iter().any(|&id| {
            crash_events(id)
                .iter()
                .any(|e| e["initiator_state"]["flight_state"].is_string())
        });
    let ai = v["ai"]["ended"]["heli"] == json!(true)
        && heli_state(4, "FLIGHT_STATE_GROUND")
        && heli_state(3, "FLIGHT_STATE_AIR")
        && crash_ok;
    let restart = p["restart"]["same_group"] == json!(true)
        && p["restart"]["same_unit"] == json!(true)
        && p["restart"]["group_after"]["units"][0]["flight_state"] == json!("FLIGHT_STATE_GROUND")
        // The changes kept for a resume are in memory: a watch from before
        // the restart is refused with REVISION_EXPIRED (spec/world.md,
        // "Adopted entities").
        && p["restart"]["resume"]["error"]
            .as_str()
            .is_some_and(|e| e.contains("OutOfRange") && e.contains("no longer kept"));
    if skip_players {
        return ai;
    }
    air_known
        && ground_known
        && leave_state("leave_air", "FLIGHT_STATE_AIR")
        && leave_state("leave_ground", "FLIGHT_STATE_GROUND")
        && restart
        && (skip_ai || ai)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit_event(id: u32, unit: u32, state: Option<&str>) -> Value {
        json!({
            "dcs_id": id,
            "initiator_id": unit,
            "initiator_state": state.map_or(Value::Null, |s| json!({ "flight_state": s })),
            "kind": "world",
        })
    }

    fn leave(unit: u32, state: &str) -> Value {
        json!({
            "unit": unit,
            "changes": [
                { "revision": 13, "upsert": { "id": 2, "managed": false, "units": [
                    { "id": unit, "left": "UNIT_LEFT_MISSING", "flight_state": state }
                ] } },
                { "cause": "REMOVAL_CAUSE_ADOPTION_ENDED", "removal": 2, "revision": 13 },
            ],
            "leave_event": {
                "dcs_id": 21,
                "initiator_id": unit,
                "initiator_state": { "flight_state": state },
            },
            "removal_cause": "REMOVAL_CAUSE_ADOPTION_ENDED",
        })
    }

    fn group(state: &str) -> Value {
        json!({ "managed": false, "units": [{ "id": 1, "flight_state": state }] })
    }

    fn passing() -> Value {
        json!({
            "players": {
                "air": { "group": group("FLIGHT_STATE_AIR") },
                "ground": { "group": group("FLIGHT_STATE_GROUND") },
                "leave_air": leave(1, "FLIGHT_STATE_AIR"),
                "leave_ground": leave(3, "FLIGHT_STATE_GROUND"),
                "restart": {
                    "same_group": true,
                    "same_unit": true,
                    "group_after": group("FLIGHT_STATE_GROUND"),
                    "resume": { "error": "WatchWorld: OutOfRange changes before revision 25 are no longer kept; list again" },
                },
            },
            "ai": {
                "units": [2, 4, 6],
                "ended": { "crash": true, "heli": true, "touch": false },
            },
            "events": [
                unit_event(30, 6, Some("FLIGHT_STATE_AIR")),
                unit_event(5, 6, Some("FLIGHT_STATE_AIR")),
                unit_event(4, 2, Some("FLIGHT_STATE_GROUND")),
                unit_event(3, 2, Some("FLIGHT_STATE_AIR")),
                unit_event(4, 4, Some("FLIGHT_STATE_GROUND")),
            ],
        })
    }

    #[test]
    fn full_run_passes() {
        assert!(verdict_of(&passing(), false, false));
    }

    #[test]
    fn single_faults_fail() {
        type Fault = (&'static str, fn(&mut Value));
        let faults: [Fault; 5] = [
            ("left unspecified", |v| {
                v["players"]["leave_air"]["changes"][0]["upsert"]["units"][0]["left"] =
                    json!("UNIT_LEFT_UNSPECIFIED");
            }),
            ("managed air group", |v| {
                v["players"]["air"]["group"]["managed"] = json!(true);
            }),
            ("heli LAND in the air", |v| {
                v["events"][2]["initiator_state"]["flight_state"] = json!("FLIGHT_STATE_AIR");
            }),
            ("resume error", |v| {
                v["players"]["restart"]["resume"]["error"] = json!("WatchWorld: OutOfRange");
            }),
            ("crash unit landed", |v| {
                v["events"].as_array_mut().unwrap().push(unit_event(
                    4,
                    6,
                    Some("FLIGHT_STATE_GROUND"),
                ));
            }),
        ];
        for (name, apply) in faults {
            let mut v = passing();
            apply(&mut v);
            assert!(!verdict_of(&v, false, false), "{name} must fail");
        }
    }

    #[test]
    fn crash_needs_a_state_and_the_flag() {
        let mut v = passing();
        v["events"][0]["initiator_state"] = Value::Null;
        v["events"][1]["initiator_state"] = Value::Null;
        assert!(!verdict_of(&v, false, false));
        let mut v = passing();
        v["ai"]["ended"]["crash"] = json!(false);
        assert!(!verdict_of(&v, false, false));
    }

    #[test]
    fn ai_only_data_passes_with_players_skipped() {
        let mut v = passing();
        v["players"] = Value::Null;
        assert!(verdict_of(&v, false, true));
        assert!(!verdict_of(&v, false, false));
    }
}
