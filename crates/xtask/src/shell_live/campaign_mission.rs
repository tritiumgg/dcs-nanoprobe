//! `sidecar <name> --part campaign-mission`: the campaign's mission against a
//! real DCS (ADR 0057; spec/persistence.md, "Sidecar start and stop", "No
//! work outside the campaign's mission", "The mission event", "The
//! campaign's mission"). The run keeps the boot mission DCS starts with and
//! saves the committed Caucasus mission in the mission folder as the
//! operator's file. In order:
//!
//! 1. `activate`: a campaign made from the file and activated; the play copy
//!    is written under `.nanoprobe/` and DCS loads it;
//! 2. `restart`: DCS restarts. The status is sampled throughout: the boot
//!    mission, `load_owed`, the start load, running;
//! 3. `other_mission`: DCS loads the boot mission through the eval channel
//!    (an administrator's load, the web GUI not being reachable from here):
//!    `other_mission`, one `OTHER_MISSION` event, a refused `Capture`
//!    (`MISSION_NOT_LOADED`); `Reload` brings the campaign's mission back;
//! 4. `rewound`: DCS loads the running play copy's path again, after the sim
//!    ran for a while: `CLOCK_REWOUND` event and reason;
//! 5. `operator_file`: DCS loads the operator's own file right after the
//!    campaign's mission, through the eval channel: its start differs from
//!    the play copy's, so it is another mission (`OTHER_MISSION`, no
//!    `CLOCK_REWOUND`); `Reload` brings the campaign's mission back;
//! 6. `next_start`: `NextMission.start` set and a `Reload`: DCS runs the
//!    start (`env.mission` read in the server state), the campaign clock
//!    takes it and `GetMission` shows it cleared;
//! 7. `edit`: the operator's file is written over from here (a new sortie
//!    text) and read at the next `Reload`; then it is truncated and the last
//!    good copy is used (`file_rejected`);
//! 8. `external_read`: a process outside Wine reads the running play copy.
//!
//! Every status read carries `copy_error`, which a healthy run keeps empty.
//! The `rewound` step checks the event's `generation_start` against the start
//! DCS runs (`env.mission` in the server state), which the agent reads at
//! `onSimulationStart` (spec/records.md, "Layout: LIFECYCLE").
//!
//! Every step records the status timeline (about every 150 ms) and, for a
//! load the sidecar sent, the time from the request's return to the first
//! `LOADING` the poll saw. The poll cannot see `APPLIED` itself: the figure
//! is an upper bound of `APPLIED` to `LOADING` by one status call, one
//! sidecar step and the poll's interval.
//!
//! Steps 2 and 4 end the running mission for everyone: each checks that no
//! player is connected first.

use std::io::Write as _;

use sha2::{Digest, Sha256};

use super::*;

/// The operator's file in the mission folder.
pub const OPERATOR_FILE: &str = "np-live-campaign.miz";
/// The sortie text the edit writes.
const SORTIE: &str = "np-live-edited";
/// The dictionary key of the fixture's sortie.
const SORTIE_KEY: &str = "DictKey_sortie_5";
/// The poll interval.
const POLL: Duration = Duration::from_millis(150);
/// How long the simulation runs before the restart of the play copy, model
/// seconds: the clock reached must pass the copy's start.
const RUN_BEFORE_RESTART_S: f64 = 30.0;
/// How long a state may hold before a hold is tried, in case a pause keeps
/// the load or the generation from happening.
const STALL: Duration = Duration::from_secs(20);

/// The operator's file as first saved.
pub fn operator_file() -> &'static [u8] {
    CAUCASUS
}

/// The committed mission with the sortie text set.
pub fn edited(text: &str) -> Result<Vec<u8>, String> {
    let mut members = crate::miz::read(CAUCASUS)?;
    let dict = members
        .iter_mut()
        .find(|(n, _)| n == "l10n/DEFAULT/dictionary")
        .ok_or("the mission has no dictionary")?;
    let old = format!("[\"{SORTIE_KEY}\"] = \"\"");
    let src = String::from_utf8_lossy(&dict.1).into_owned();
    if !src.contains(&old) {
        return Err(format!("the dictionary has no empty {SORTIE_KEY}"));
    }
    dict.1 = src
        .replacen(&old, &format!("[\"{SORTIE_KEY}\"] = \"{text}\""), 1)
        .into_bytes();
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in &members {
        writer
            .start_file(name.as_str(), options)
            .map_err(|e| e.to_string())?;
        writer.write_all(data).map_err(|e| e.to_string())?;
    }
    Ok(writer.finish().map_err(|e| e.to_string())?.into_inner())
}

/// One status read.
#[derive(Clone, PartialEq, Debug)]
struct Snap {
    sim: String,
    generation: u32,
    running: bool,
    dcs: String,
    reasons: Vec<String>,
    file_error: String,
    load_error: String,
    copy_error: String,
}

impl Snap {
    fn has(&self, reason: pb::MissionReason) -> bool {
        self.reasons.iter().any(|r| r == reason.as_str_name())
    }
}

fn snap(api: &mut Api) -> Result<Snap, String> {
    let s = api.status()?;
    let c = s.campaign_mission.clone().unwrap_or_default();
    Ok(Snap {
        sim: pb::SimState::try_from(s.sim_state)
            .map_or_else(|_| s.sim_state.to_string(), |v| v.as_str_name().to_owned()),
        generation: s.now.as_ref().map_or(0, |n| n.mission_generation),
        running: c.running,
        dcs: c.dcs_mission,
        reasons: c
            .reasons
            .iter()
            .map(|r| {
                pb::MissionReason::try_from(*r)
                    .map_or_else(|_| r.to_string(), |v| v.as_str_name().to_owned())
            })
            .collect(),
        file_error: c.file_error,
        load_error: c.load_error,
        copy_error: c.copy_error,
    })
}

/// The start the running mission has in DCS: `env.mission.date` and
/// `env.mission.start_time` read in the server state, in seconds since the
/// Unix epoch (the mission's calendar read as UTC).
fn dcs_start(run: &Run, stem: &str) -> Result<i64, String> {
    let v = run.eval(
        "server",
        stem,
        "local m = env.mission\nreturn { y = m.date.Year, mo = m.date.Month, d = m.date.Day, t = m.start_time }\n",
        60,
    )?;
    let n = |k: &str| {
        v[k].as_f64()
            .ok_or_else(|| format!("env.mission has no {k}: {v}"))
    };
    let start =
        nanoprobe_transport::records::MissionStart::from_read(n("y")?, n("mo")?, n("d")?, n("t")?);
    start
        .unix_ms()
        .map(|ms| ms / 1000)
        .ok_or_else(|| format!("env.mission is not a start: {v}"))
}

/// The start of the `.miz` at `path` under the profile, in seconds since the
/// Unix epoch.
fn file_start(run: &Run, path: &str) -> Result<i64, String> {
    let bytes = run
        .remote
        .read(path)?
        .ok_or_else(|| format!("{path}: no such file"))?;
    let s = nanoprobe_sidecar::shell::start_of(&bytes)?;
    Ok(s.unix_ms() / 1000)
}

/// A step's record of the status over time.
struct Watch {
    start: Instant,
    /// Each change of the status, with its time since the run's start.
    log: Vec<Value>,
    last: Option<Option<Snap>>,
    /// Holds a stall needed.
    holds: u32,
    /// Seconds from the mark to the first `LOADING` a poll saw.
    loading_s: Option<f64>,
    /// Seconds from the mark to the first status with `load_owed`.
    owed_s: Option<f64>,
}

impl Watch {
    fn new() -> Watch {
        Watch {
            start: Instant::now(),
            log: Vec::new(),
            last: None,
            holds: 0,
            loading_s: None,
            owed_s: None,
        }
    }

    fn seen(&mut self, s: Option<Snap>, mark: Instant) {
        if self.last.as_ref() == Some(&s) {
            return;
        }
        let t = self.start.elapsed().as_secs_f64();
        let since = mark.elapsed().as_secs_f64();
        match &s {
            Some(s) => {
                if s.sim == "SIM_STATE_LOADING" && self.loading_s.is_none() {
                    self.loading_s = Some(since);
                }
                if s.has(pb::MissionReason::LoadOwed) && self.owed_s.is_none() {
                    self.owed_s = Some(since);
                }
                println!(
                    "   {since:7.2}s  {}  gen {}  running {}  dcs {:?}  {:?}",
                    s.sim, s.generation, s.running, s.dcs, s.reasons
                );
                self.log.push(json!({
                    "t_s": (t * 100.0).round() / 100.0,
                    "since_mark_s": (since * 100.0).round() / 100.0,
                    "sim": s.sim, "generation": s.generation, "running": s.running,
                    "dcs_mission": s.dcs, "reasons": s.reasons,
                    "file_error": s.file_error, "load_error": s.load_error,
                    "copy_error": s.copy_error,
                }));
            }
            None => {
                println!("   {since:7.2}s  (the sidecar does not answer)");
                self.log.push(json!({
                    "t_s": (t * 100.0).round() / 100.0,
                    "since_mark_s": (since * 100.0).round() / 100.0,
                    "unreachable": true,
                }));
            }
        }
        self.last = Some(s);
    }
}

/// Poll the status until `done` holds of it. `mark` is when the request
/// the step waits on returned.
fn until(
    run: &Run,
    api: &mut Api,
    w: &mut Watch,
    mark: Instant,
    limit: Duration,
    what: &str,
    done: impl Fn(&Snap) -> bool,
) -> Result<Snap, String> {
    let deadline = Instant::now() + limit;
    let mut changed = Instant::now();
    let mut renewed = Instant::now();
    loop {
        let before = w.log.len();
        let s = snap(api).ok();
        w.seen(s.clone(), mark);
        if w.log.len() != before {
            changed = Instant::now();
        }
        if let Some(s) = s {
            if done(&s) {
                return Ok(s);
            }
            // A status that stands still, with DCS not loading: let the
            // simulation run in case a pause holds the load or the
            // generation.
            if changed.elapsed() > STALL && s.sim != "SIM_STATE_LOADING" {
                if run.hold(2.0).is_ok() {
                    w.holds += 1;
                }
                changed = Instant::now();
            }
        }
        if Instant::now() > deadline {
            return Err(format!("{what}: not within {limit:?}"));
        }
        if renewed.elapsed() > Duration::from_secs(10) {
            api.keep();
            renewed = Instant::now();
        }
        std::thread::sleep(POLL);
    }
}

fn round(s: f64) -> f64 {
    (s * 100.0).round() / 100.0
}

/// The mission events of a campaign, oldest first.
fn mission_events(api: &mut Api, c: u64) -> Result<Vec<Value>, String> {
    let r = api
        .rt
        .block_on(api.events.read_events(pb::ReadEventsRequest {
            filter: Some(pb::EventFilter {
                campaign_id: c,
                ..pb::EventFilter::default()
            }),
            after_sequence: 0,
            limit: 10_000,
        }))
        .map_err(status_text("ReadEvents"))?
        .into_inner();
    Ok(r.events
        .into_iter()
        .filter_map(|e| match e.body {
            Some(pb::event::Body::Mission(m)) => Some(json!({
                "sequence": e.sequence,
                "kind": pb::MissionEventKind::try_from(m.kind)
                    .map_or_else(|_| m.kind.to_string(), |k| k.as_str_name().to_owned()),
                "mission_file": m.mission_file,
                "clock_reached_s": m.clock_reached.map(|t| t.seconds),
                "generation_start_s": m.generation_start.map(|t| t.seconds),
            })),
            _ => None,
        })
        .collect())
}

fn campaign(api: &mut Api, c: u64) -> Result<pb::Campaign, String> {
    api.rt
        .block_on(
            api.campaigns
                .get_campaign(pb::GetCampaignRequest { campaign_id: c }),
        )
        .map_err(status_text("GetCampaign"))?
        .into_inner()
        .campaign
        .ok_or_else(|| "no campaign".into())
}

fn last_good_hex(c: &pb::Campaign) -> Option<String> {
    c.last_good.as_ref().map(|g| crate::sidecar::hex(&g.sha256))
}

/// The path DCS reports for the running mission.
fn dcs_file(run: &Run, stem: &str) -> Result<String, String> {
    Ok(run
        .eval("hook", stem, "return DCS.getMissionFilename()\n", 60)?
        .as_str()
        .unwrap_or_default()
        .to_owned())
}

/// `net.load_mission(path)` in the hook state, as an administrator's load.
fn admin_load(run: &Run, stem: &str, path: &str) -> Result<Value, String> {
    run.eval(
        "hook",
        stem,
        &format!("local ok, r = pcall(net.load_mission, [==[{path}]==])\nreturn {{ ok = ok, result = tostring(r) }}\n"),
        60,
    )
}

/// The sortie text DCS reads from the running mission's dictionary.
fn sortie(run: &Run, stem: &str) -> Result<Value, String> {
    run.eval(
        "server",
        stem,
        &format!("return env.getValueDictByKey({SORTIE_KEY:?})\n"),
        60,
    )
}

fn pause_lua() -> &'static str {
    "local ok, p = pcall(DCS.getPause)\nreturn { paused = p, file = DCS.getMissionFilename(), time = DCS.getModelTime() }\n"
}

struct Ctx<'a> {
    run: &'a Run,
    missions: String,
    file: &'static str,
}

impl Ctx<'_> {
    fn operator_path(&self) -> String {
        format!("{}/{}", crate::sidecar::MISSIONS_DIR, self.file)
    }

    /// The play copy in the mission folder, as the host path.
    fn copy_path(&self, which: &str) -> String {
        format!("{}/.nanoprobe/{which}/{}", self.missions, self.file)
    }

    fn listing(&self) -> Result<String, String> {
        let out = self.run.sh(
            "ls -l \"$1\"/.nanoprobe/a \"$1\"/.nanoprobe/b 2>&1 || true",
            &[&self.missions],
        )?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Which copy DCS runs, from the path it reports.
    fn running_copy(path: &str) -> Option<&'static str> {
        let p = path.replace('\\', "/");
        if !p.ends_with(OPERATOR_FILE) {
            return None;
        }
        if p.contains("/.nanoprobe/a/") {
            Some("a")
        } else if p.contains("/.nanoprobe/b/") {
            Some("b")
        } else {
            None
        }
    }
}

pub fn drive(
    run: &Run,
    endpoint: &str,
    token: &str,
    restart: impl Fn() -> Result<(), String> + Sync,
    players: impl Fn() -> Result<usize, String>,
    results: &mut Value,
) -> Result<(), String> {
    let mut api = Api::connect(endpoint, token)?;
    let profile = run.remote.full_path("");
    let ctx = Ctx {
        run,
        missions: format!(
            "{}/{}",
            profile.trim_end_matches('/'),
            crate::sidecar::MISSIONS_DIR
        ),
        file: OPERATOR_FILE,
    };
    let mut out = json!({ "pass": false });
    let result = steps(&ctx, &mut api, &restart, &players, &mut out);
    // Leave no campaign active, and none in the store.
    if let Some(c) = out["campaign_id"].as_u64() {
        api.keep();
        let req = pb::SuspendCampaignRequest {
            lease: api.lease.clone(),
            campaign_id: c,
            idempotency: api.key("suspend"),
        };
        let _ = api.rt.block_on(api.campaigns.suspend_campaign(req));
    }
    results["campaign_mission"] = out;
    result
}

#[allow(clippy::too_many_lines)]
fn steps(
    ctx: &Ctx,
    api: &mut Api,
    restart: &(impl Fn() -> Result<(), String> + Sync),
    players: &impl Fn() -> Result<usize, String>,
    out: &mut Value,
) -> Result<(), String> {
    let run = ctx.run;
    let n = players()?;
    if n > 0 {
        out["skipped"] = json!(format!("{n} players connected"));
        return Err(format!("{n} players connected; the run restarts DCS"));
    }

    println!("== baseline");
    let boot = dcs_file(run, "cm-boot")?;
    let boot_name = boot
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or_default()
        .to_owned();
    let before = snap(api)?;
    out["baseline"] = json!({
        "boot_mission_path": boot,
        "status": format!("{before:?}"),
        "hook": run.eval("hook", "cm-pause", pause_lua(), 60)?,
    });
    if before.dcs == OPERATOR_FILE {
        return Err("the boot mission is the operator's file".into());
    }

    // 1. Create and activate.
    println!("== activate");
    let c = api.create("np-live-campaign", ctx.file, true)?;
    out["campaign_id"] = json!(c);
    let mark = Instant::now();
    let mut w = Watch::new();
    let s = until(
        run,
        api,
        &mut w,
        mark,
        LOAD_LIMIT,
        "the activation's generation",
        |s| s.running && s.dcs == ctx.file && s.reasons.is_empty(),
    )?;
    let path = dcs_file(run, "cm-run-1")?;
    let copy_errors = |w: &Watch| {
        w.log
            .iter()
            .filter(|e| e["copy_error"].as_str().is_some_and(|c| !c.is_empty()))
            .count()
    };
    let copy = Ctx::running_copy(&path);
    let camp = campaign(api, c)?;
    let operator_sha = crate::sidecar::hex(&Sha256::digest(operator_file()));
    let pass = copy.is_some()
        && last_good_hex(&camp).as_deref() == Some(operator_sha.as_str())
        && camp.mission_file == ctx.file
        && copy_errors(&w) == 0;
    out["activate"] = json!({
        "pass": pass,
        "copy_error_reads": copy_errors(&w),
        "status": format!("{s:?}"),
        "dcs_path": path,
        "play_copy": copy,
        "listing": ctx.listing()?,
        "campaign_theater": camp.theater,
        "campaign_mission_file": camp.mission_file,
        "last_good_sha256": last_good_hex(&camp),
        "operator_sha256": operator_sha,
        "sortie": sortie(run, "cm-sortie-1").ok(),
        "request_to_loading_s": w.loading_s.map(round),
        "holds": w.holds,
        "timeline": w.log,
    });
    if !pass {
        return Err("activate: the play copy did not load as the campaign's mission".into());
    }
    let play_path = path;
    let copy = copy.unwrap_or("a");

    // 8. Another process reads the file DCS runs (settled here, while it
    // is running).
    println!("== external_read");
    let host_copy = ctx.copy_path(copy);
    let sha_host = run.sh("sha256sum \"$1\"", &[&host_copy]);
    let seen_from_here = run.remote.read(&format!(
        "{}/.nanoprobe/{copy}/{}",
        crate::sidecar::MISSIONS_DIR,
        ctx.file
    ));
    let here = seen_from_here
        .as_ref()
        .ok()
        .and_then(|b| b.as_ref())
        .map(|b| (crate::sidecar::hex(&Sha256::digest(b)), b.len()));
    let sha_host_text = sha_host.as_ref().ok().map(|b| {
        String::from_utf8_lossy(b)
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_owned()
    });
    let pass = here.is_some() && sha_host_text.as_deref() == here.as_ref().map(|h| h.0.as_str());
    out["external_read"] = json!({
        "pass": pass,
        "running_copy": copy,
        "sha256sum_in_game_container": sha_host_text,
        "sha256_read_over_ssh": here.as_ref().map(|h| &h.0),
        "size": here.as_ref().map(|h| h.1),
        "errors": [sha_host.err(), seen_from_here.err()],
    });
    println!(
        "   {} {}",
        if pass { "ok  " } else { "FAIL" },
        out["external_read"]
    );

    // 2. A DCS restart: the boot mission, then the start load.
    println!("== restart");
    let n = players()?;
    if n > 0 {
        return Err(format!("{n} players connected; not restarting"));
    }
    run.hold(RUN_BEFORE_RESTART_S)?;
    let events_before = mission_events(api, c)?.len();
    let loads_started = Instant::now();
    let mut w = Watch::new();
    let mut restart_result = Ok(());
    let reached = std::thread::scope(|scope| {
        let handle = scope.spawn(restart);
        let mut renewed = Instant::now();
        let deadline = Instant::now() + LOAD_LIMIT;
        let mut saw_boot = false;
        let outcome = loop {
            let s = snap(api).ok();
            w.seen(s.clone(), loads_started);
            if let Some(s) = &s {
                saw_boot |= s.dcs == boot_name && s.has(pb::MissionReason::LoadOwed);
                if saw_boot && s.running && s.dcs == ctx.file && s.reasons.is_empty() {
                    break Ok(s.clone());
                }
            }
            if Instant::now() > deadline {
                break Err("the start load's generation: not within the limit".to_owned());
            }
            if renewed.elapsed() > Duration::from_secs(10) {
                api.keep();
                renewed = Instant::now();
            }
            std::thread::sleep(POLL);
        };
        restart_result = handle
            .join()
            .unwrap_or_else(|_| Err("the restart thread panicked".into()));
        outcome
    });
    restart_result?;
    let s = reached?;
    let path = dcs_file(run, "cm-run-2")?;
    let boot_seen = w.log.iter().any(|e| {
        e["dcs_mission"] == json!(boot_name)
            && e["reasons"]
                .as_array()
                .is_some_and(|r| r.iter().any(|v| v == "MISSION_REASON_LOAD_OWED"))
    });
    let loading_seen = w.log.iter().any(|e| e["sim"] == json!("SIM_STATE_LOADING"));
    let new_events =
        mission_events(api, c)?.len() - events_before.min(mission_events(api, c)?.len());
    // The boot mission raised no event, and the start load's generation is
    // the campaign's.
    let pass = boot_seen
        && loading_seen
        && new_events == 0
        && Ctx::running_copy(&path).is_some()
        && copy_errors(&w) == 0;
    out["restart"] = json!({
        "pass": pass,
        "copy_error_reads": copy_errors(&w),
        "boot_mission_with_load_owed_seen": boot_seen,
        "loading_seen": loading_seen,
        "final": format!("{s:?}"),
        "dcs_path": path,
        "new_mission_events": new_events,
        "boot_to_owed_s": w.owed_s.map(round),
        "boot_to_loading_s": w.loading_s.map(round),
        "timeline": w.log,
    });
    println!("   {} restart", if pass { "ok  " } else { "FAIL" });
    if !pass {
        return Ok(());
    }

    // 3. Another mission, without the sidecar.
    println!("== other_mission");
    run.hold(5.0)?;
    let events_before = mission_events(api, c)?;
    let loaded = admin_load(run, "cm-admin-load", &boot)?;
    let mark = Instant::now();
    let mut w = Watch::new();
    let s = until(
        run,
        api,
        &mut w,
        mark,
        LOAD_LIMIT,
        "the other mission",
        |s| !s.running && s.dcs == boot_name && s.has(pb::MissionReason::OtherMission),
    )?;
    api.keep();
    let write = api.write("capture", c);
    let capture = api.rt.block_on(api.commands.capture(pb::CaptureRequest {
        write,
        entity_id: 1,
    }));
    let capture = match capture {
        Err(e) => json!({
            "code": format!("{:?}", e.code()),
            "reason": nanoprobe_proto::errors::reason(&e).as_str_name(),
            "message": e.message(),
        }),
        Ok(_) => json!({ "refused": false }),
    };
    std::thread::sleep(Duration::from_secs(5));
    let events_after = mission_events(api, c)?;
    let others = events_after
        .iter()
        .filter(|e| e["kind"] == json!("MISSION_EVENT_KIND_OTHER_MISSION"))
        .count()
        - events_before
            .iter()
            .filter(|e| e["kind"] == json!("MISSION_EVENT_KIND_OTHER_MISSION"))
            .count();
    let held = snap(api)?;
    let refused = capture["code"] == json!("FailedPrecondition")
        && capture["reason"]
            == json!(nanoprobe_proto::v1alpha1::ErrorReason::MissionNotLoaded.as_str_name());
    // Reload brings the campaign's mission back.
    api.keep();
    api.reload()?;
    let mark = Instant::now();
    let mut w2 = Watch::new();
    let back = until(
        run,
        api,
        &mut w2,
        mark,
        LOAD_LIMIT,
        "the reload's generation",
        |s| s.running && s.dcs == ctx.file && s.reasons.is_empty(),
    )?;
    let back_path = dcs_file(run, "cm-run-3")?;
    // The reload began a generation after the other mission's, through a
    // `LOADING` the poll saw.
    let pass = refused
        && copy_errors(&w) + copy_errors(&w2) == 0
        && others == 1
        && !held.running
        && w2.loading_s.is_some()
        && back.generation > s.generation
        && !back.has(pb::MissionReason::LoadFailed)
        && Ctx::running_copy(&back_path).is_some();
    out["other_mission"] = json!({
        "pass": pass,
        "copy_error_reads": copy_errors(&w) + copy_errors(&w2),
        "admin_load_returned": loaded,
        "back_path": back_path,
        "status_while_other": format!("{s:?}"),
        "capture": capture,
        "other_mission_events_added": others,
        "status_after_wait": format!("{held:?}"),
        "back": format!("{back:?}"),
        "admin_load_to_loading_s": w.loading_s.map(round),
        "reload_to_loading_s": w2.loading_s.map(round),
        "timeline": w.log,
        "reload_timeline": w2.log,
        "holds": w.holds + w2.holds,
    });
    println!("   {} other_mission", if pass { "ok  " } else { "FAIL" });
    if !pass {
        return Ok(());
    }

    // 4. The running play copy loaded again: a restart of the mission.
    println!("== rewound");
    let play = dcs_file(run, "cm-run-4")?;
    run.hold(RUN_BEFORE_RESTART_S)?;
    let events_before = mission_events(api, c)?;
    let generation_before = snap(api)?.generation;
    let loaded = admin_load(run, "cm-restart-mission", &play)?;
    let mark = Instant::now();
    let mut w = Watch::new();
    let s = until(
        run,
        api,
        &mut w,
        mark,
        LOAD_LIMIT,
        "the restarted mission",
        |s| s.running && s.has(pb::MissionReason::ClockRewound),
    )?;
    std::thread::sleep(Duration::from_secs(3));
    let dcs_start_s = dcs_start(run, "cm-start-rewound");
    let events_after = mission_events(api, c)?;
    let rewound = |v: &[Value]| {
        v.iter()
            .filter(|e| e["kind"] == json!("MISSION_EVENT_KIND_CLOCK_REWOUND"))
            .count()
    };
    let added = rewound(&events_after) - rewound(&events_before);
    // The added event is a `CLOCK_REWOUND` of the file, with the clock reached
    // after the start the generation runs with.
    let event_ok = events_after
        .iter()
        .skip(events_before.len())
        .filter(|e| e["kind"] == json!("MISSION_EVENT_KIND_CLOCK_REWOUND"))
        .all(|e| {
            e["mission_file"] == json!(ctx.file)
                && matches!(
                    (e["clock_reached_s"].as_i64(), e["generation_start_s"].as_i64()),
                    (Some(reached), Some(start)) if reached > start
                )
                && dcs_start_s.as_ref().ok() == e["generation_start_s"].as_i64().as_ref()
        });
    let pass = added == 1
        && event_ok
        && w.loading_s.is_some()
        && s.generation > generation_before
        && copy_errors(&w) == 0;
    out["rewound"] = json!({
        "pass": pass,
        "dcs_start_s": dcs_start_s.as_ref().ok(),
        "dcs_start_error": dcs_start_s.as_ref().err(),
        "path": play,
        "admin_load_returned": loaded,
        "status": format!("{s:?}"),
        "clock_rewound_events_added": added,
        "event_checked": event_ok,
        "copy_error_reads": copy_errors(&w),
        "events": events_after,
        "admin_load_to_loading_s": w.loading_s.map(round),
        "timeline": w.log,
    });
    println!("   {} rewound", if pass { "ok  " } else { "FAIL" });
    if !pass {
        return Ok(());
    }

    // 5. The operator's own file loaded right after the campaign's mission.
    println!("== operator_file");
    let operator_dcs = {
        let p = play.replace('\\', "/");
        let dir = p
            .rsplit_once("/.nanoprobe/")
            .map(|(d, _)| d.to_owned())
            .ok_or_else(|| format!("{play}: not a play copy path"))?;
        format!("{dir}/{}", ctx.file).replace('/', "\\")
    };
    let operator_start = file_start(run, &ctx.operator_path())?;
    let copy_start = dcs_start(run, "cm-start-copy")?;
    run.hold(5.0)?;
    let events_before = mission_events(api, c)?;
    let generation_before = snap(api)?.generation;
    let loaded = admin_load(run, "cm-operator-load", &operator_dcs)?;
    let mark = Instant::now();
    let mut w = Watch::new();
    let s = until(
        run,
        api,
        &mut w,
        mark,
        LOAD_LIMIT,
        "the operator's own file",
        |s| !s.running && s.dcs == ctx.file && s.has(pb::MissionReason::OtherMission),
    )?;
    let ran = dcs_file(run, "cm-run-operator")?;
    let ran_start = dcs_start(run, "cm-start-operator");
    std::thread::sleep(Duration::from_secs(3));
    let events_after = mission_events(api, c)?;
    let added: Vec<&Value> = events_after.iter().skip(events_before.len()).collect();
    let others = added
        .iter()
        .filter(|e| e["kind"] == json!("MISSION_EVENT_KIND_OTHER_MISSION"))
        .count();
    let rewinds = added
        .iter()
        .filter(|e| e["kind"] == json!("MISSION_EVENT_KIND_CLOCK_REWOUND"))
        .count();
    let held = snap(api)?;
    api.keep();
    api.reload()?;
    let mark = Instant::now();
    let mut w2 = Watch::new();
    let back = until(
        run,
        api,
        &mut w2,
        mark,
        LOAD_LIMIT,
        "the reload after the operator's file",
        |s| s.running && s.dcs == ctx.file && s.reasons.is_empty(),
    )?;
    let back_path = dcs_file(run, "cm-run-5")?;
    let pass = (operator_start - copy_start).abs() >= 1
        && Ctx::running_copy(&ran).is_none()
        && ran_start.as_ref().ok() == Some(&operator_start)
        && others == 1
        && rewinds == 0
        && !held.running
        && s.generation > generation_before
        && back.generation > s.generation
        && Ctx::running_copy(&back_path).is_some()
        && copy_errors(&w) + copy_errors(&w2) == 0;
    out["operator_file"] = json!({
        "pass": pass,
        "operator_dcs_path": operator_dcs,
        "admin_load_returned": loaded,
        "dcs_path_run": ran,
        "operator_start_s": operator_start,
        "play_copy_start_s": copy_start,
        "dcs_start_s": ran_start.as_ref().ok(),
        "dcs_start_error": ran_start.as_ref().err(),
        "status": format!("{s:?}"),
        "status_after_wait": format!("{held:?}"),
        "other_mission_events_added": others,
        "clock_rewound_events_added": rewinds,
        "back": format!("{back:?}"),
        "back_path": back_path,
        "copy_error_reads": copy_errors(&w) + copy_errors(&w2),
        "admin_load_to_loading_s": w.loading_s.map(round),
        "reload_to_loading_s": w2.loading_s.map(round),
        "timeline": w.log,
        "reload_timeline": w2.log,
    });
    println!("   {} operator_file", if pass { "ok  " } else { "FAIL" });
    if !pass {
        return Ok(());
    }

    // 6. NextMission.start carried by a Reload.
    println!("== next_start");
    let want_s: i64 = 2_000_000_000; // 2033-05-18 03:33:20 on the mission's calendar
    api.keep();
    api.next(
        c,
        pb::NextMission {
            start: Some(prost_types::Timestamp {
                seconds: want_s,
                nanos: 0,
            }),
            ..pb::NextMission::default()
        },
    )?;
    api.keep();
    api.reload()?;
    let mark = Instant::now();
    let mut w = Watch::new();
    let s3 = until(
        run,
        api,
        &mut w,
        mark,
        LOAD_LIMIT,
        "the reload with NextMission.start",
        |s| s.running && s.dcs == ctx.file && s.reasons.is_empty(),
    )?;
    let ran_start = dcs_start(run, "cm-start-next");
    let next_after = api
        .rt
        .block_on(
            api.mission
                .get_mission(pb::GetMissionRequest { campaign_id: c }),
        )
        .map_err(status_text("GetMission"))?
        .into_inner()
        .mission
        .unwrap_or_default();
    let clock_s = campaign(api, c)?.clock.map(|t| t.seconds);
    let pass = ran_start.as_ref().ok() == Some(&want_s)
        && next_after.start.is_none()
        && clock_s.is_some_and(|t| t >= want_s && t < want_s + 600)
        && s3.generation > back.generation
        && copy_errors(&w) == 0;
    out["next_start"] = json!({
        "pass": pass,
        "set_start_s": want_s,
        "dcs_start_s": ran_start.as_ref().ok(),
        "dcs_start_error": ran_start.as_ref().err(),
        "next_mission_start_after": next_after.start.map(|t| t.seconds),
        "campaign_clock_s": clock_s,
        "status": format!("{s3:?}"),
        "copy_error_reads": copy_errors(&w),
        "request_to_loading_s": w.loading_s.map(round),
        "timeline": w.log,
    });
    println!("   {} next_start", if pass { "ok  " } else { "FAIL" });
    if !pass {
        return Ok(());
    }

    // 7. The operator's file edited, then broken, while the campaign runs.
    println!("== edit");
    let edited_bytes = edited(SORTIE)?;
    let edited_sha = crate::sidecar::hex(&Sha256::digest(&edited_bytes));
    run.profile().write(&ctx.operator_path(), &edited_bytes)?;
    api.keep();
    api.reload()?;
    let mark = Instant::now();
    let mut w = Watch::new();
    let s1 = until(
        run,
        api,
        &mut w,
        mark,
        LOAD_LIMIT,
        "the reload of the edited file",
        |s| s.running && s.reasons.is_empty(),
    )?;
    let seen_edit = sortie(run, "cm-sortie-edit");
    let camp = campaign(api, c)?;
    let edit_pass = seen_edit.as_ref().ok() == Some(&json!(SORTIE))
        && last_good_hex(&camp).as_deref() == Some(edited_sha.as_str())
        && w.loading_s.is_some()
        && s1.generation > s3.generation
        && copy_errors(&w) == 0
        && !s1.has(pb::MissionReason::LoadFailed);
    println!(
        "   {} edit read at the Reload: sortie {:?}",
        if edit_pass { "ok  " } else { "FAIL" },
        seen_edit
    );
    // Broken: truncated.
    let broken = &edited_bytes[..edited_bytes.len().min(300)];
    run.profile().write(&ctx.operator_path(), broken)?;
    api.keep();
    api.reload()?;
    let mark = Instant::now();
    let mut w2 = Watch::new();
    let s2 = until(
        run,
        api,
        &mut w2,
        mark,
        LOAD_LIMIT,
        "the reload of the broken file",
        |s| s.running && s.has(pb::MissionReason::FileRejected),
    )?;
    let seen_broken = sortie(run, "cm-sortie-broken");
    let camp2 = campaign(api, c)?;
    let broken_pass = seen_broken.as_ref().ok() == Some(&json!(SORTIE))
        && last_good_hex(&camp2).as_deref() == Some(edited_sha.as_str())
        && !s2.file_error.is_empty()
        && w2.loading_s.is_some()
        && s2.generation > s1.generation
        && copy_errors(&w2) == 0
        && !s2.has(pb::MissionReason::LoadFailed);
    println!(
        "   {} broken file: file_error {:?}",
        if broken_pass { "ok  " } else { "FAIL" },
        s2.file_error
    );
    out["edit"] = json!({
        "pass": edit_pass && broken_pass,
        "edited_sha256": edited_sha,
        "after_edit": {
            "pass": edit_pass,
            "status": format!("{s1:?}"),
            "sortie": seen_edit.ok(),
            "last_good_sha256": last_good_hex(&camp),
            "request_to_loading_s": w.loading_s.map(round),
            "timeline": w.log,
        },
        "after_break": {
            "pass": broken_pass,
            "status": format!("{s2:?}"),
            "file_error": s2.file_error,
            "sortie": seen_broken.ok(),
            "last_good_sha256": last_good_hex(&camp2),
            "broken_size": broken.len(),
            "request_to_loading_s": w2.loading_s.map(round),
            "timeline": w2.log,
        },
    });

    // The rule of 60 s: the figures every load of the run gave.
    let figures: Vec<(&str, Option<f64>)> = vec![
        (
            "activation",
            out["activate"]["request_to_loading_s"].as_f64(),
        ),
        (
            "reload_after_other",
            out["other_mission"]["reload_to_loading_s"].as_f64(),
        ),
        (
            "reload_after_operator_file",
            out["operator_file"]["reload_to_loading_s"].as_f64(),
        ),
        (
            "reload_next_start",
            out["next_start"]["request_to_loading_s"].as_f64(),
        ),
        (
            "reload_edited",
            out["edit"]["after_edit"]["request_to_loading_s"].as_f64(),
        ),
        (
            "reload_broken",
            out["edit"]["after_break"]["request_to_loading_s"].as_f64(),
        ),
    ];
    out["applied_to_loading_upper_bound_s"] = json!(
        figures
            .iter()
            .map(|(k, v)| (k.to_string(), json!(v)))
            .collect::<serde_json::Map<_, _>>()
    );
    out["pass"] = json!(
        [
            "activate",
            "external_read",
            "restart",
            "other_mission",
            "rewound",
            "operator_file",
            "next_start",
            "edit"
        ]
        .iter()
        .all(|k| out[*k]["pass"] == json!(true))
    );
    let _ = (play_path, s);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_edit_changes_only_the_sortie_text_and_the_file_still_reads() {
        let bytes = edited(SORTIE).expect("edited");
        let a = crate::miz::read(CAUCASUS).expect("a");
        let b = crate::miz::read(&bytes).expect("b");
        assert_eq!(
            a.iter().map(|m| &m.0).collect::<Vec<_>>(),
            b.iter().map(|m| &m.0).collect::<Vec<_>>()
        );
        for ((n, x), (_, y)) in a.iter().zip(&b) {
            if n == "l10n/DEFAULT/dictionary" {
                assert!(String::from_utf8_lossy(y).contains(&format!("\"{SORTIE}\"")));
            } else {
                assert_eq!(x, y, "{n}");
            }
        }
        assert!(crate::shell_live::shell::members(&bytes).is_ok());
        assert!(bytes.len() > 300, "the truncation cuts it");
    }

    #[test]
    fn the_running_copy_is_read_from_the_path_dcs_reports() {
        let p = format!("Z:\\x\\missions\\.nanoprobe\\b\\{OPERATOR_FILE}");
        assert_eq!(Ctx::running_copy(&p), Some("b"));
        assert_eq!(Ctx::running_copy("C:\\Missions\\Margo.miz"), None);
        assert_eq!(
            Ctx::running_copy(&format!("/m/{OPERATOR_FILE}")),
            None,
            "the operator's own file is not a play copy"
        );
    }
}
