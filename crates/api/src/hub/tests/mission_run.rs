//! The campaign's mission against the mission DCS runs: the load at every
//! DCS start, generation accounting, no work outside the campaign's mission,
//! the status reasons, the mission events and the clock (spec/persistence.md,
//! "Sidecar start and stop", "No work outside the campaign's mission", "The
//! mission event", "The campaign clock is DCS's"; spec/errors.md, "The
//! campaign's mission").

use nanoprobe_proto::v1alpha1::MissionReason;
use nanoprobe_sidecar::store::LoadOutcome;
use nanoprobe_sim_fake::FakeSim;

use super::play::Refuse;
use super::*;

fn fake(g: &mut Inner) -> &mut FakeSim {
    g.backend
        .as_any()
        .expect("fake")
        .downcast_mut::<FakeSim>()
        .expect("fake")
}

fn sim_config(delay: u32) -> nanoprobe_sim_fake::Config {
    nanoprobe_sim_fake::Config {
        load_delay_frames: delay,
        ..nanoprobe_sim_fake::Config::default()
    }
}

/// A hub over a DCS process, with the campaign store and mission folder.
fn hub_over(cfg: &Config, missions: &crate::real::Missions, sim: FakeSim) -> Arc<Hub> {
    Hub::new(cfg.clone(), Box::new(Folder(sim, missions.clone())))
}

/// Stop the sidecar and keep DCS: the store is closed, and the DCS process
/// is returned for the next sidecar to attach to.
fn take_sim(hub: &Hub) -> FakeSim {
    let mut g = hub.lock();
    g.close_all().expect("close");
    std::mem::replace(fake(&mut g), FakeSim::new(sim_config(0)))
}

/// Step until `f` holds of the hub, at most `n` steps.
fn until(hub: &Hub, n: usize, what: &str, f: impl Fn(&Inner) -> bool) {
    for _ in 0..n {
        if f(&hub.lock()) {
            return;
        }
        hub.step().expect("step");
    }
    let g = hub.lock();
    panic!(
        "{what}: never held; status {:?}, loads {:?}",
        g.campaign_mission(),
        g.campaigns[&1].store.loads()
    );
}

fn reasons(g: &Inner) -> Vec<MissionReason> {
    g.campaign_mission()
        .expect("status")
        .reasons
        .iter()
        .map(|r| MissionReason::try_from(*r).expect("reason"))
        .collect()
}

fn running(g: &Inner) -> bool {
    g.campaign_mission().expect("status").running
}

fn mission_events(g: &Inner) -> Vec<pb::MissionEvent> {
    g.campaigns[&1]
        .events
        .after(0, 10_000)
        .into_iter()
        .filter_map(|e| match e.body {
            Some(event::Body::Mission(m)) => Some(m),
            _ => None,
        })
        .collect()
}

fn applied(g: &Inner) -> bool {
    g.campaigns[&1]
        .store
        .loads()
        .last()
        .is_some_and(|l| l.outcome == Some(LoadOutcome::Applied))
}

/// Campaign 1 active on a DCS process whose loads begin `delay` frames after
/// they are answered, with its first load run to its generation.
fn running_campaign(delay: u32) -> (tempfile::TempDir, crate::real::Missions, Config, Arc<Hub>) {
    let (dir, missions, cfg) = owed_setup();
    let hub = hub_over(&cfg, &missions, FakeSim::new(sim_config(delay)));
    add_and_activate(&hub, &cfg, true);
    until(&hub, 600, "the activation's generation", running);
    (dir, missions, cfg, hub)
}

#[test]
fn a_new_boot_owes_a_start_load_and_a_sidecar_restart_in_one_boot_owes_none() {
    let (_dir, missions, cfg) = owed_setup();
    let hub = hub_over(&cfg, &missions, FakeSim::new(sim_config(30)));
    add_and_activate(&hub, &cfg, true);
    // Applied, with its generation not begun: `load_owed` holds and the
    // mission does not run; the boot mission raises no `other_mission`.
    until(&hub, 600, "the load applied", applied);
    {
        let g = hub.lock();
        assert_eq!(reasons(&g), [MissionReason::LoadOwed]);
        assert!(!running(&g));
    }
    until(&hub, 600, "the generation", running);
    assert_eq!(reasons(&hub.lock()), []);
    assert_eq!(mission_loads(&mut hub.lock()).len(), 1);
    assert!(mission_events(&hub.lock()).is_empty());

    // The sidecar restarts inside the one DCS process: no load is owed.
    let sim = take_sim(&hub);
    drop(hub);
    let hub = hub_over(&cfg, &missions, sim);
    hub.start();
    steps(&hub, 80);
    {
        let mut g = hub.lock();
        assert_eq!(mission_loads(&mut g).len(), 1, "no second load");
        assert_eq!(g.campaigns[&1].store.loads().len(), 1);
        assert!(running(&g), "{:?}", g.campaign_mission());
        assert_eq!(reasons(&g), []);
    }

    // DCS starts again: the first attach to the new boot owes a load.
    let mut sim = take_sim(&hub);
    drop(hub);
    sim.restart_dcs();
    let hub = hub_over(&cfg, &missions, sim);
    hub.start();
    until(&hub, 600, "the start load's generation", |g| {
        running(g) && g.campaigns[&1].store.loads().len() == 2
    });
    let mut g = hub.lock();
    assert_eq!(mission_loads(&mut g).len(), 2);
    let loads = g.campaigns[&1].store.loads().to_vec();
    assert_ne!(loads[0].agent_boot, loads[1].agent_boot);
    assert_eq!(loads[1].outcome, Some(LoadOutcome::Applied));
    assert_eq!(loads[1].sent_gen, Some(1), "sent in the boot mission");
    assert_eq!(loads[1].began_gen, Some(2));
    assert!(
        mission_events(&g).is_empty(),
        "the boot mission made no event"
    );
}

/// DCS restarts while the sidecar stays attached: one step reads the new
/// boot's HELLO and LIFECYCLE together, so the clock the crashed generation
/// reached must be in the record before the start load is built.
#[test]
fn the_start_load_after_a_dcs_restart_carries_the_clock_reached() {
    let (_dir, _missions, _cfg, hub) = running_campaign(0);
    steps(&hub, 200);
    // No checkpoint has run: the record holds no clock or an older one.
    let reached = hub.lock().clock_ms(1).expect("clock");
    assert!(reached > 0);
    // The sidecar attaches to the new boot without a clean stop in between.
    {
        let mut g = hub.lock();
        fake(&mut g).restart_dcs();
        fake(&mut g).drop_queued_records();
    }
    hub.start();
    until(&hub, 600, "the start load's generation", |g| {
        running(g) && g.campaigns[&1].store.loads().len() == 2
    });
    let g = hub.lock();
    let start = g.campaigns[&1].store.mission_start_ms().expect("start");
    assert!(
        (start - reached).abs() < 3_000,
        "the start load carries {start}, the clock reached {reached}"
    );
}

#[test]
fn the_boot_mission_is_never_the_campaigns_even_with_its_name() {
    let (_dir, missions, cfg) = owed_setup();
    let boot = nanoprobe_sim_fake::Config {
        boot_mission: "Caucasus.miz".into(),
        ..sim_config(30)
    };
    let hub = hub_over(&cfg, &missions, FakeSim::new(boot.clone()));
    add_and_activate(&hub, &cfg, true);
    until(&hub, 600, "the load applied", applied);
    {
        let g = hub.lock();
        let l = g.campaigns[&1].store.loaded().expect("loaded").clone();
        assert_eq!((l.mission.as_str(), l.mission_gen), ("Caucasus.miz", 1));
        assert!(
            !g.campaigns[&1]
                .store
                .is_campaign_generation(l.agent_boot, 1)
        );
        assert!(
            !running(&g),
            "a matching name does not make the boot mission it"
        );
    }
    until(&hub, 600, "the generation", running);
    {
        let g = hub.lock();
        let s = &g.campaigns[&1].store;
        let l = s.loaded().expect("loaded");
        assert_eq!(l.mission_gen, 2);
        assert!(l.by_load && s.is_campaign_generation(l.agent_boot, 2));
        assert!(!s.is_campaign_generation(l.agent_boot, 1));
    }
    // A new DCS process starts the campaign's file name as its own boot
    // mission: the start load is owed all the same.
    let mut sim = take_sim(&hub);
    drop(hub);
    sim.restart_dcs();
    let hub = hub_over(&cfg, &missions, sim);
    hub.start();
    until(&hub, 600, "the start load's load owed", |g| {
        g.campaigns[&1]
            .store
            .loaded()
            .is_some_and(|l| l.mission == "Caucasus.miz")
            && g.campaigns[&1].store.loads().len() == 2
    });
    assert!(!running(&hub.lock()));
    assert_eq!(reasons(&hub.lock()), [MissionReason::LoadOwed]);
    until(&hub, 600, "the start load's generation", running);
    assert_eq!(mission_loads(&mut hub.lock()).len(), 2);
}

#[test]
fn a_restart_counts_only_directly_after_a_recorded_generation() {
    let (_dir, missions, cfg, hub) = running_campaign(0);
    // An administrator restarts the running play copy: the generation is
    // the next after a recorded one of the campaign's mission.
    let boot = {
        let mut g = hub.lock();
        fake(&mut g).load_mission_named("Caucasus.miz");
        g.campaigns[&1].store.loaded().expect("loaded").agent_boot
    };
    until(&hub, 200, "the restart", |g| {
        g.campaigns[&1].store.is_campaign_generation(boot, 3) && running(g)
    });
    assert!(
        mission_events(&hub.lock())
            .iter()
            .all(|e| { e.kind != pb::MissionEventKind::OtherMission as i32 })
    );
    // The restart began within a second of the model time the clock reached:
    // no `CLOCK_REWOUND` (spec/persistence.md, "A clock that went back").
    assert!(mission_events(&hub.lock()).is_empty());
    assert_eq!(reasons(&hub.lock()), []);
    // The sidecar is down while DCS loads another mission and then the
    // operator's file: the predecessor of the last one was not recorded.
    let mut sim = take_sim(&hub);
    drop(hub);
    sim.load_mission_named("Other.miz");
    for _ in 0..10 {
        sim.frame();
    }
    sim.load_mission_named("Caucasus.miz");
    for _ in 0..10 {
        sim.frame();
    }
    let hub = hub_over(&cfg, &missions, sim);
    hub.start();
    steps(&hub, 80);
    let others = |g: &Inner| {
        mission_events(g)
            .into_iter()
            .filter(|e| e.kind == pb::MissionEventKind::OtherMission as i32)
            .collect::<Vec<_>>()
    };
    {
        let g = hub.lock();
        assert!(!g.campaigns[&1].store.is_campaign_generation(boot, 5));
        assert!(!running(&g));
        assert_eq!(reasons(&g), [MissionReason::OtherMission]);
        let e = others(&g);
        assert_eq!(e.len(), 1, "{e:?}");
        assert_eq!(e[0].mission_file, "Caucasus.miz");
        let stamp = g.campaigns[&1]
            .events
            .after(0, 100)
            .into_iter()
            .find(|e| matches!(e.body, Some(event::Body::Mission(_))))
            .and_then(|e| e.stamp)
            .expect("stamp");
        assert_eq!((stamp.agent_boot, stamp.mission_generation), (boot, 5));
    }
    // Another sidecar start in the same boot does not repeat it.
    let sim = take_sim(&hub);
    drop(hub);
    let hub = hub_over(&cfg, &missions, sim);
    hub.start();
    steps(&hub, 80);
    assert_eq!(others(&hub.lock()).len(), 1, "once per boot and generation");
    assert_eq!(reasons(&hub.lock()), [MissionReason::OtherMission]);
    // Only a load of the campaign's mission ends it.
    hub.lock().reload(&cfg, 1).expect("reload");
    until(&hub, 600, "the reload's generation", running);
    assert_eq!(reasons(&hub.lock()), []);
}

#[test]
fn a_load_applied_before_dcs_dies_is_not_failed_by_the_wait_and_the_new_boots_load_ends_it() {
    let (_dir, missions, cfg) = owed_setup();
    let hub = hub_over(&cfg, &missions, FakeSim::new(sim_config(1_000_000)));
    add_and_activate(&hub, &cfg, true);
    until(&hub, 600, "the load applied", applied);
    // DCS dies after the `APPLIED` and stays down past the wait.
    fake(&mut hub.lock()).crash();
    steps(&hub, 3);
    hub.lock().applied_at = Some(Instant::now() - Duration::from_secs(61));
    steps(&hub, 3);
    {
        let g = hub.lock();
        assert_eq!(g.campaigns[&1].store.load_failure(), None);
        assert!(!reasons(&g).contains(&MissionReason::LoadFailed));
        assert!(mission_events(&g).is_empty(), "{:?}", mission_events(&g));
    }
    // The new boot attaches: its start load replaces the old one.
    let mut sim = take_sim(&hub);
    drop(hub);
    sim.restart_dcs();
    let hub = hub_over(&cfg, &missions, sim);
    hub.start();
    steps(&hub, 30);
    let g = hub.lock();
    assert_eq!(reasons(&g), [MissionReason::LoadOwed]);
    assert_eq!(g.campaigns[&1].store.load_failure(), None);
    assert!(mission_events(&g).is_empty(), "{:?}", mission_events(&g));
}

#[test]
fn a_failed_start_load_makes_the_boot_mission_other_with_one_event() {
    let (_dir, missions, cfg, hub) = running_campaign(0);
    let mut sim = take_sim(&hub);
    drop(hub);
    sim.restart_dcs();
    sim.refuse_loads(1);
    let hub = hub_over(&cfg, &missions, sim);
    hub.start();
    until(&hub, 600, "the failure", |g| {
        g.campaigns[&1].store.load_failure().is_some()
    });
    steps(&hub, 30);
    {
        let g = hub.lock();
        assert_eq!(
            reasons(&g),
            [MissionReason::LoadFailed, MissionReason::OtherMission]
        );
        let st = g.campaign_mission().expect("status");
        assert!(
            st.load_error.starts_with("not taken: "),
            "{}",
            st.load_error
        );
        assert_eq!(st.dcs_mission, "shell.miz");
        let e = mission_events(&g);
        assert_eq!(e.len(), 1, "once: {e:?}");
        assert_eq!(e[0].kind, pb::MissionEventKind::OtherMission as i32);
        assert_eq!(e[0].mission_file, "shell.miz");
    }
    // A Reload owes a new load: `load_failed` and `other_mission` end, and
    // the generation of the load ends `load_owed`.
    hub.lock().reload(&cfg, 1).expect("reload");
    assert_eq!(reasons(&hub.lock()), [MissionReason::LoadOwed]);
    until(&hub, 600, "the generation", running);
    assert_eq!(reasons(&hub.lock()), []);
    assert_eq!(mission_events(&hub.lock()).len(), 1);
}

#[test]
fn no_loading_within_the_wait_fails_the_load_and_the_wait_restarts_at_attach() {
    let (_dir, missions, cfg) = owed_setup();
    // DCS answers the load and never starts it.
    let hub = hub_over(&cfg, &missions, FakeSim::new(sim_config(1_000_000)));
    add_and_activate(&hub, &cfg, true);
    until(&hub, 600, "the load applied", applied);
    {
        let g = hub.lock();
        assert!(g.applied_at.is_some(), "the wait began");
        assert_eq!(reasons(&g), [MissionReason::LoadOwed]);
    }
    // The sidecar restarts: the wait begins again at its attach.
    let sim = take_sim(&hub);
    drop(hub);
    let hub = hub_over(&cfg, &missions, sim);
    {
        let g = hub.lock();
        assert!(g.applied_at.is_none());
        assert!(g.campaigns[&1].store.awaiting_generation());
    }
    hub.start();
    steps(&hub, 5);
    assert!(hub.lock().applied_at.is_some(), "restarted at the attach");
    assert_eq!(reasons(&hub.lock()), [MissionReason::LoadOwed]);
    // No `LOADING` within 60 s of the `APPLIED`.
    {
        let mut g = hub.lock();
        g.applied_at = Some(Instant::now() - Duration::from_secs(61));
    }
    steps(&hub, 2);
    let g = hub.lock();
    let st = g.campaign_mission().expect("status");
    assert_eq!(
        st.reasons,
        [
            MissionReason::LoadFailed as i32,
            MissionReason::OtherMission as i32
        ]
    );
    assert_eq!(st.load_error, "no LOADING within 60 s of its APPLIED");
    // The generation that runs raises its event once.
    assert_eq!(mission_events(&g).len(), 1);
}

#[test]
fn a_generation_begun_by_a_failed_load_clears_load_failed_and_takes_its_start() {
    let (_dir, missions, cfg) = owed_setup();
    let hub = hub_over(&cfg, &missions, FakeSim::new(sim_config(40)));
    add_and_activate(&hub, &cfg, true);
    until(&hub, 600, "the load applied", applied);
    hub.lock().applied_at = Some(Instant::now() - Duration::from_secs(61));
    steps(&hub, 1);
    assert!(reasons(&hub.lock()).contains(&MissionReason::LoadFailed));
    assert_eq!(
        mission_events(&hub.lock()).len(),
        1,
        "the boot mission is other"
    );
    // DCS starts the load's generation after all: it is the campaign's
    // mission, `load_failed` and `other_mission` clear, and the clock takes
    // the load's start.
    until(&hub, 600, "the generation", running);
    let g = hub.lock();
    assert_eq!(reasons(&g), []);
    let s = &g.campaigns[&1].store;
    assert!(s.mission_start_ms().is_some());
    let l = s.loads().last().expect("load");
    assert_eq!(l.began_gen, Some(2));
    assert!(matches!(l.outcome, Some(LoadOutcome::Failed(_))));
    assert_eq!(s.loaded().expect("loaded").mission_gen, 2);
}

#[test]
fn a_start_set_after_the_build_survives_the_generation_of_the_load() {
    let (_dir, missions, cfg) = owed_setup();
    let hub = hub_over(&cfg, &missions, FakeSim::new(sim_config(40)));
    add_and_activate(&hub, &cfg, true);
    let carried = {
        let g = hub.lock();
        g.campaigns[&1]
            .store
            .loads()
            .last()
            .and_then(|l| l.start_ms)
            .expect("the load's start is in its record")
    };
    // `UpdateMission` sets a start after the build, before the generation.
    let later = carried + 3_600_000;
    {
        let mut g = hub.lock();
        let mut next = g.next_of(1);
        next.start_ms = Some(later);
        g.set_next(1, &next).expect("next");
    }
    until(&hub, 600, "the generation", running);
    let g = hub.lock();
    let s = &g.campaigns[&1].store;
    assert_eq!(
        s.mission_start_ms(),
        Some(carried),
        "the clock takes the copy's start"
    );
    assert_eq!(
        g.next_of(1).start_ms,
        Some(later),
        "the later start stays set"
    );
}

#[test]
fn a_reload_is_refused_while_load_owed_and_an_activation_while_a_sent_load_awaits() {
    let (_dir, missions, cfg) = owed_setup();
    let hub = hub_over(&cfg, &missions, FakeSim::new(sim_config(40)));
    // Owed, not sent: the Reload is refused; an activation is not.
    {
        let mut g = hub.lock();
        add_file_campaign(
            &mut g,
            &cfg,
            pb::Campaign {
                id: 1,
                name: "c1".into(),
                ..pb::Campaign::default()
            },
            "Caucasus".into(),
        )
        .expect("add");
        // The agent is detached until the hub starts: the load stays owed.
        g.activate(&cfg, 1).expect("activate");
        let e = g.reload_precheck(1).expect_err("load owed");
        assert_eq!(e.code(), Code::FailedPrecondition);
        assert!(
            g.campaigns[&1]
                .store
                .owed_load()
                .is_some_and(|o| o.cmd.is_none())
        );
        assert!(
            g.load_awaits_check().is_ok(),
            "an owed load does not refuse"
        );
    }
    // In flight: both refuse.
    until(&hub, 600, "the load sent", |g| {
        g.campaigns[&1]
            .store
            .owed_load()
            .is_some_and(|o| o.cmd.is_some())
    });
    assert!(hub.lock().load_awaits_check().is_err(), "in flight");
    assert!(hub.lock().reload_precheck(1).is_err());
    let not_loaded = |g: &Inner| {
        let e = g.mission_loaded_check(1).expect_err("not loaded");
        assert_eq!(e.code(), Code::FailedPrecondition);
        assert_eq!(
            nanoprobe_proto::errors::reason(&e),
            pb::ErrorReason::MissionNotLoaded
        );
        assert!(e.message().contains("a load of it is owed"), "{e}");
    };
    not_loaded(&hub.lock());
    // Applied, generation not begun: both refuse.
    until(&hub, 600, "the load applied", applied);
    let e = hub.lock().load_awaits_check().expect_err("applied");
    assert_eq!(e.code(), Code::FailedPrecondition);
    assert!(hub.lock().reload_precheck(1).is_err());
    not_loaded(&hub.lock());
    // The generation began: both pass.
    until(&hub, 600, "the generation", running);
    assert!(hub.lock().load_awaits_check().is_ok());
    assert!(hub.lock().reload_precheck(1).is_ok());
    assert!(hub.lock().mission_loaded_check(1).is_ok());
}

#[test]
fn samples_outside_the_campaigns_mission_are_not_play_and_nothing_is_sent() {
    let (_dir, _missions, cfg, hub) = running_campaign(0);
    let unit = nanoprobe_sidecar::store::NewUnit::new(
        "M-113",
        nanoprobe_sidecar::store::UnitState::default(),
    );
    let gid = {
        let mut g = hub.lock();
        let s = &mut g.campaigns.get_mut(&1).expect("slot").store;
        s.create_group(nanoprobe_sidecar::store::NewGroup {
            theater: "Caucasus".into(),
            country: 2,
            category: 2,
            coalition: 2,
            units: vec![unit],
            authority: nanoprobe_sidecar::store::Authority::Sim,
            label: String::new(),
            extra: nanoprobe_transport::codec::Lv::Nil,
        })
        .expect("group")
    };
    use nanoprobe_sidecar::lifecycle::State;
    until(&hub, 600, "the group is live", |g| {
        g.campaigns[&1]
            .store
            .group(gid)
            .is_some_and(|x| x.state == State::Live)
    });
    steps(&hub, 20);
    let (played, spawns, ids) = {
        let mut g = hub.lock();
        let played = g.campaigns[&1].store.played_s();
        let spawns = fake(&mut g).ledger().spawns.len();
        // An administrator loads another mission.
        fake(&mut g).load_mission_named("Other.miz");
        (played, spawns, g.campaigns[&1].store.revision())
    };
    let _ = ids;
    until(&hub, 200, "another mission runs", |g| !running(g));
    steps(&hub, 60);
    let mut g = hub.lock();
    assert_eq!(reasons(&g), [MissionReason::OtherMission]);
    assert_eq!(
        g.campaigns[&1].store.group(gid).expect("group").state,
        State::Virtual,
        "a live entity becomes virtual when the new generation is not the campaign's"
    );
    assert_eq!(
        fake(&mut g).ledger().spawns.len(),
        spawns,
        "no spawn was sent"
    );
    let after = g.campaigns[&1].store.played_s();
    assert!(
        (after - played).abs() < 1.0,
        "model time outside the campaign's mission is not play: {played} {after}"
    );
    // The mission does not run: a reload brings it back and the group
    // materializes in its generation only.
    g.reload(&cfg, 1).expect("reload");
    drop(g);
    until(&hub, 600, "running again", running);
    until(&hub, 600, "the group is live again", |g| {
        g.campaigns[&1]
            .store
            .group(gid)
            .is_some_and(|x| x.state == State::Live)
    });
}

#[test]
fn the_clock_stops_outside_the_campaigns_mission_and_carries_over_a_reload() {
    let (_dir, _missions, cfg, hub) = running_campaign(0);
    steps(&hub, 100);
    let running_clock = hub.lock().clock_ms(1).expect("clock");
    // Another mission starts inside the same agent boot.
    fake(&mut hub.lock()).load_mission_named("Other.miz");
    until(&hub, 200, "another mission runs", |g| !running(g));
    let at_change = hub.lock().clock_ms(1).expect("clock");
    assert!(at_change >= running_clock, "{at_change} {running_clock}");
    assert_eq!(
        hub.lock().campaigns[&1]
            .meta
            .clock
            .as_ref()
            .map(super::super::ms_of),
        Some(at_change),
        "the record holds the clock reached"
    );
    steps(&hub, 80);
    assert_eq!(
        hub.lock().clock_ms(1),
        Some(at_change),
        "it does not advance"
    );
    // The next load carries the clock as it is, and counts from the new
    // generation.
    hub.lock().reload(&cfg, 1).expect("reload");
    until(&hub, 600, "running again", running);
    steps(&hub, 20);
    let g = hub.lock();
    let start = g.campaigns[&1].store.mission_start_ms().expect("start");
    assert_eq!(
        start / 1000,
        at_change / 1000,
        "the copy's start is the clock reached"
    );
    let now = g.clock_ms(1).expect("clock");
    assert!(
        now >= at_change && now < at_change + 60_000,
        "{now} from {at_change}"
    );
}

/// A generation with the campaign's file name directly after the campaign's
/// mission is a restart only at the running play copy's start; at another
/// start, earlier or later, it is another mission (the operator's own file),
/// and with a start the agent reports as unknown it reads as a restart
/// (spec/persistence.md, "No work outside the campaign's mission").
#[test]
fn the_campaigns_file_name_is_a_restart_only_at_the_play_copys_start() {
    use nanoprobe_transport::records::MissionStart;
    let (_dir, _missions, cfg, hub) = running_campaign(0);
    steps(&hub, 200);
    let mut cases = vec![
        ("later", 7_200_i64, false),
        ("earlier", -7_200, false),
        ("a second later", 1, false),
        ("a second earlier", -1, false),
        ("same", 0, true),
        ("unknown", 0, true),
    ];
    for (what, shift, restart) in cases.drain(..) {
        let (boot, next_gen, start) = {
            let mut g = hub.lock();
            let l = g.campaigns[&1].store.loaded().expect("loaded").clone();
            let copy = fake(&mut g).mission_start();
            assert!(copy.known(), "{what}: the play copy's start is known");
            let start = if what == "unknown" {
                MissionStart::default()
            } else {
                MissionStart {
                    time: u32::try_from(i64::from(copy.time) + shift).expect("time"),
                    ..copy
                }
            };
            (l.agent_boot, l.mission_gen + 1, start)
        };
        let before = mission_events(&hub.lock()).len();
        fake(&mut hub.lock()).load_mission_named_at("Caucasus.miz", start);
        until(&hub, 200, what, |g| {
            g.campaigns[&1]
                .store
                .loaded()
                .is_some_and(|l| l.mission_gen == next_gen && !l.mission.is_empty())
        });
        steps(&hub, 5);
        let g = hub.lock();
        assert_eq!(
            g.campaigns[&1].store.is_campaign_generation(boot, next_gen),
            restart,
            "{what}"
        );
        assert_eq!(running(&g), restart, "{what}");
        let new: Vec<_> = mission_events(&g).split_off(before);
        if restart {
            assert!(
                new.iter()
                    .all(|e| e.kind != pb::MissionEventKind::OtherMission as i32),
                "{what}: {new:?}"
            );
        } else {
            assert_eq!(reasons(&g), [MissionReason::OtherMission], "{what}");
            assert_eq!(new.len(), 1, "{what}: {new:?}");
            assert_eq!(new[0].kind, pb::MissionEventKind::OtherMission as i32);
            assert_eq!(new[0].mission_file, "Caucasus.miz");
        }
        drop(g);
        if !restart {
            hub.lock().reload(&cfg, 1).expect("reload");
            until(&hub, 600, "the reload's generation", running);
            steps(&hub, 20);
        }
    }
}

#[test]
fn a_restart_that_starts_earlier_than_the_clock_reached_is_an_event_and_a_reason() {
    let (_dir, _missions, cfg, hub) = running_campaign(0);
    steps(&hub, 200);
    let (reached, start) = {
        let g = hub.lock();
        (
            g.clock_ms(1).expect("clock"),
            g.campaigns[&1].store.mission_start_ms().expect("start"),
        )
    };
    assert!(reached - start > 5_000);
    fake(&mut hub.lock()).load_mission_named("Caucasus.miz");
    until(&hub, 200, "the restart", |g| {
        g.campaigns[&1].store.clock_reached_ms().is_some()
    });
    {
        let g = hub.lock();
        let st = g.campaign_mission().expect("status");
        assert!(st.running, "a restart is the campaign's mission");
        assert_eq!(st.reasons, [MissionReason::ClockRewound as i32]);
        let got = st.clock_reached.expect("reached");
        assert!(
            (got.seconds * 1000 - reached).abs() < 2_000,
            "{got:?} {reached}"
        );
        assert_eq!(
            st.generation_start.map(|t| t.seconds * 1000),
            Some(start / 1000 * 1000)
        );
        let e = mission_events(&g);
        assert_eq!(e.len(), 1, "{e:?}");
        assert_eq!(e[0].kind, pb::MissionEventKind::ClockRewound as i32);
        assert_eq!(e[0].mission_file, "Caucasus.miz");
        // The clock counts from the restarted generation.
        let now = g.clock_ms(1).expect("clock");
        assert!(now >= start && now < start + 10_000, "{now} {start}");
    }
    steps(&hub, 20);
    assert_eq!(mission_events(&hub.lock()).len(), 1, "once");
    // The next load carries the clock as it is then: the reason ends when its
    // generation begins.
    hub.lock().reload(&cfg, 1).expect("reload");
    until(&hub, 600, "the reload's generation", |g| {
        running(g) && g.campaigns[&1].store.clock_reached_ms().is_none()
    });
    assert_eq!(reasons(&hub.lock()), []);
}

/// A real restart cannot start later than the clock reached: a later start is
/// another mission (spec/persistence.md, "No work outside the campaign's
/// mission"). With the start unknown the sidecar takes the running play
/// copy's start, `mission_start_ms`; this sets it by hand and checks only that
/// a differing start gives the event and the reason in either direction.
#[test]
fn a_taken_start_that_differs_from_the_clock_reached_in_either_direction_is_an_event() {
    let (_dir, _missions, _cfg, hub) = running_campaign(0);
    let mut g = hub.lock();
    let boot = g.campaigns[&1].store.loaded().expect("loaded").agent_boot;
    let reached = g.clock_ms(1).expect("clock");
    g.campaigns
        .get_mut(&1)
        .expect("slot")
        .store
        .set_mission_start_ms(Some(reached + 3_600_000));
    g.generation_began(
        1,
        nanoprobe_sidecar::reconciler::GenerationNote {
            agent_boot: boot,
            generation: 9,
            mission: "Caucasus.miz".into(),
            campaign: true,
            by_load: false,
            clock_before: Some(reached),
            start_ms: None,
        },
    );
    let e = mission_events(&g);
    assert_eq!(e.len(), 1);
    assert_eq!(e[0].kind, pb::MissionEventKind::ClockRewound as i32);
    assert_eq!(
        e[0].generation_start.as_ref().map(|t| t.seconds * 1000),
        Some((reached + 3_600_000) / 1000 * 1000)
    );
    assert_eq!(reasons(&g), [MissionReason::ClockRewound]);
}

/// A restart's clock counts from the start the agent reports, not the one
/// the store holds: the reported start replaces the stored one, and
/// `CLOCK_REWOUND.generation_start` carries it (spec/persistence.md, "A
/// clock that went back").
#[test]
fn a_restarts_clock_and_event_take_the_start_the_agent_reports() {
    let (_dir, _missions, _cfg, hub) = running_campaign(0);
    let mut g = hub.lock();
    let boot = g.campaigns[&1].store.loaded().expect("loaded").agent_boot;
    let reached = g.clock_ms(1).expect("clock");
    let reported = reached - 3_600_000;
    for (generation, stored) in [(9, Some(reported + 500)), (10, None)] {
        g.campaigns
            .get_mut(&1)
            .expect("slot")
            .store
            .set_mission_start_ms(stored);
        let before = mission_events(&g).len();
        g.generation_began(
            1,
            nanoprobe_sidecar::reconciler::GenerationNote {
                agent_boot: boot,
                generation,
                mission: "Caucasus.miz".into(),
                campaign: true,
                by_load: false,
                clock_before: Some(reached),
                start_ms: Some(reported),
            },
        );
        assert_eq!(
            g.campaigns[&1].store.mission_start_ms(),
            Some(reported),
            "stored {stored:?}"
        );
        let e = mission_events(&g).split_off(before);
        assert_eq!(e.len(), 1, "stored {stored:?}: {e:?}");
        assert_eq!(e[0].kind, pb::MissionEventKind::ClockRewound as i32);
        assert_eq!(
            e[0].generation_start
                .as_ref()
                .map(|t| t.seconds * 1000 + i64::from(t.nanos) / 1_000_000),
            Some(reported),
            "stored {stored:?}"
        );
    }
}

#[test]
fn a_start_load_with_an_empty_key_does_not_build_and_names_the_key() {
    let (_dir, missions, cfg, hub) = running_campaign(0);
    let mut sim = take_sim(&hub);
    drop(hub);
    sim.restart_dcs();
    let empty = crate::real::Missions {
        dcs_dir: String::new(),
        ..missions
    };
    let hub = hub_over(&cfg, &empty, sim);
    hub.start();
    until(&hub, 300, "the failed start load", |g| {
        g.campaigns[&1].store.load_failure().is_some()
    });
    let mut g = hub.lock();
    let st = g.campaign_mission().expect("status");
    assert!(st.load_error.contains("dcs_dir"), "{}", st.load_error);
    assert!(st.reasons.contains(&(MissionReason::LoadFailed as i32)));
    assert_eq!(mission_loads(&mut g).len(), 1, "the new boot sent nothing");
}

#[test]
fn a_create_check_with_an_empty_key_names_the_key_as_the_mission_file_field() {
    let (_dir, missions, cfg) = owed_setup();
    for (key, empty) in [
        (
            "[missions] dir is empty",
            crate::real::Missions {
                dir: None,
                ..missions.clone()
            },
        ),
        (
            "[missions] dcs_dir is empty",
            crate::real::Missions {
                dcs_dir: String::new(),
                ..missions.clone()
            },
        ),
    ] {
        let hub = hub_over(&cfg, &empty, FakeSim::new(sim_config(0)));
        let e = hub
            .lock()
            .create_check("Caucasus.miz")
            .map(|_| ())
            .expect_err(key);
        drop(hub);
        assert_eq!(e.code(), tonic::Code::InvalidArgument, "{key}: {e}");
        assert_eq!(
            nanoprobe_proto::errors::reason(&e),
            ErrorReason::InvalidField,
            "{key}: {e}"
        );
        assert_eq!(
            nanoprobe_proto::errors::detail(&e).expect("detail").field,
            "mission_file",
            "{key}"
        );
        assert!(e.message().contains(key), "{key}: {}", e.message());
    }
}

/// Activate campaign 1 with both renames refused, then restart the sidecar
/// over the same DCS process: the build's bytes are gone and the load is
/// still owed under `copy_held`.
fn restarted_under_copy_held(
    spoil: impl FnOnce(&mut Inner, &std::path::Path),
) -> (tempfile::TempDir, crate::real::Missions, Arc<Hub>) {
    let (dir, missions, cfg) = owed_setup();
    let hub = hub_over(&cfg, &missions, FakeSim::new(sim_config(0)));
    hub.lock().copy_fs = Box::new(Refuse {
        rename: true,
        remove: false,
    });
    add_and_activate(&hub, &cfg, true);
    {
        let mut g = hub.lock();
        assert!(g.copy_held().is_some());
        spoil(&mut g, missions.dir.as_deref().expect("dir"));
    }
    let sim = take_sim(&hub);
    drop(hub);
    let hub = hub_over(&cfg, &missions, sim);
    hub.lock().copy_fs = Box::new(Refuse {
        rename: true,
        remove: false,
    });
    hub.start();
    steps(&hub, 20);
    (dir, missions, hub)
}

#[test]
fn an_owed_load_waiting_under_copy_held_is_built_again_after_a_restart_and_sent_once() {
    // A later `UpdateMission` start must not replace the start the owed load
    // carries.
    let before = std::cell::Cell::new(None);
    let (_dir, _missions, hub) = restarted_under_copy_held(|g, _| {
        let start = g.campaigns[&1]
            .store
            .owed_load()
            .and_then(|o| o.start_ms)
            .expect("owed start");
        before.set(Some(start));
        let mut next = g.next_of(1);
        next.start_ms = Some(start + 3_600_000);
        g.set_next(1, &next).expect("next");
    });
    {
        let mut g = hub.lock();
        assert!(g.copy_held().is_some(), "still waiting");
        let owed = g.campaigns[&1].store.owed_load().cloned().expect("owed");
        assert!(owed.cmd.is_none());
        assert_eq!(owed.start_ms, before.get(), "the build's start is kept");
        let st = g.campaign_mission().expect("status");
        for reason in [MissionReason::CopyHeld, MissionReason::LoadOwed] {
            assert!(st.reasons.contains(&(reason as i32)), "{reason:?}: {st:?}");
        }
        assert!(mission_loads(&mut g).is_empty(), "nothing sent while held");
        g.copy_fs = Box::new(nanoprobe_sidecar::shell::copy::Os);
        g.copy_wait.as_mut().expect("wait").tried = Instant::now() - Duration::from_secs(5);
    }
    until(&hub, 600, "the load's generation", running);
    let mut g = hub.lock();
    assert!(g.copy_held().is_none());
    assert_eq!(mission_loads(&mut g).len(), 1, "sent once");
    assert_eq!(reasons(&g), []);
}

#[test]
fn an_owed_load_whose_copy_landed_is_sent_as_stored_after_a_restart_and_a_stale_copy_is_replaced() {
    use nanoprobe_sidecar::shell::copy;
    let (_dir, missions, cfg) = owed_setup();
    let hub = hub_over(&cfg, &missions, FakeSim::new(sim_config(0)));
    add_and_activate(&hub, &cfg, true);
    let (path, bytes, mtime, start) = {
        let g = hub.lock();
        let owed = g.campaigns[&1].store.owed_load().cloned().expect("owed");
        assert!(owed.cmd.is_none() && g.copy_held().is_none());
        let path = copy::path(
            missions.dir.as_deref().expect("dir"),
            owed.copy,
            "Caucasus.miz",
        );
        let bytes = std::fs::read(&path).expect("the copy landed");
        let mtime = std::fs::metadata(&path)
            .expect("meta")
            .modified()
            .expect("mtime");
        (path, bytes, mtime, owed.start_ms)
    };
    // Same start, other content: the older build of a held write.
    let stale = |path: &std::path::Path, mut b: Vec<u8>| {
        let n = b.len();
        b[n - 1] ^= 0xff;
        std::fs::write(path, b).expect("write");
    };
    let restart = |hub: Arc<Hub>| {
        let sim = take_sim(&hub);
        drop(hub);
        let hub = hub_over(&cfg, &missions, sim);
        hub.start();
        steps(&hub, 20);
        hub
    };
    // The copy that landed stays as it is.
    std::thread::sleep(Duration::from_millis(20));
    let hub = restart(hub);
    until(&hub, 600, "the load's generation", running);
    {
        let mut g = hub.lock();
        assert!(g.copy_held().is_none());
        assert_eq!(mission_loads(&mut g).len(), 1, "sent once");
        assert_eq!(std::fs::read(&path).expect("read"), bytes);
        assert_eq!(
            std::fs::metadata(&path)
                .expect("meta")
                .modified()
                .expect("mtime"),
            mtime,
            "not written again"
        );
    }
    // A copy with the owed start and other bytes is not the build.
    let (_dir, missions, cfg) = owed_setup();
    let hub = hub_over(&cfg, &missions, FakeSim::new(sim_config(0)));
    add_and_activate(&hub, &cfg, true);
    let path = {
        let g = hub.lock();
        let owed = g.campaigns[&1].store.owed_load().cloned().expect("owed");
        assert_eq!(owed.start_ms, start);
        copy::path(
            missions.dir.as_deref().expect("dir"),
            owed.copy,
            "Caucasus.miz",
        )
    };
    stale(&path, bytes.clone());
    let sim = take_sim(&hub);
    drop(hub);
    let hub = hub_over(&cfg, &missions, sim);
    hub.start();
    steps(&hub, 20);
    assert_eq!(std::fs::read(&path).expect("read"), bytes, "built again");
}

#[test]
fn an_owed_load_that_cannot_be_built_again_after_a_restart_fails_with_its_cause() {
    let (_dir, _missions, hub) = restarted_under_copy_held(|g, dir| {
        // Nothing to build from after the restart: no file, no last good copy.
        std::fs::remove_file(dir.join("Caucasus.miz")).expect("remove the file");
        g.campaigns
            .get_mut(&1)
            .expect("slot")
            .store
            .set_last_good(None);
    });
    let mut g = hub.lock();
    assert!(
        g.campaigns[&1].store.owed_load().is_none(),
        "no longer owed"
    );
    let st = g.campaign_mission().expect("status");
    assert!(st.reasons.contains(&(MissionReason::LoadFailed as i32)));
    assert!(
        st.load_error.contains("last good copy"),
        "{}",
        st.load_error
    );
    assert!(mission_loads(&mut g).is_empty());
}

#[test]
fn an_active_campaign_naming_no_mission_file_owes_no_load_and_reports_it() {
    let (_dir, missions, cfg, hub) = running_campaign(0);
    {
        let mut g = hub.lock();
        g.campaigns
            .get_mut(&1)
            .expect("slot")
            .meta
            .mission_file
            .clear();
    }
    let mut sim = take_sim(&hub);
    drop(hub);
    sim.restart_dcs();
    let hub = hub_over(&cfg, &missions, sim);
    // The store names its file: clear it as a schema-4 campaign had none.
    hub.lock()
        .campaigns
        .get_mut(&1)
        .expect("slot")
        .meta
        .mission_file
        .clear();
    hub.start();
    steps(&hub, 80);
    let mut g = hub.lock();
    let st = g.campaign_mission().expect("status");
    assert!(st.reasons.contains(&(MissionReason::FileRejected as i32)));
    assert_eq!(st.file_error, "names no mission file");
    assert_eq!(mission_loads(&mut g).len(), 1, "only the first boot's load");
}

#[test]
fn file_rejected_is_set_and_cleared_and_a_file_without_room_is_not_kept() {
    let (dir, _missions, cfg, hub) = running_campaign(0);
    let file = dir.path().join("missions").join("Caucasus.miz");
    std::fs::write(&file, b"not a zip").expect("break the file");
    hub.lock()
        .reload(&cfg, 1)
        .expect("reload uses the last good copy");
    {
        let g = hub.lock();
        let st = g.campaign_mission().expect("status");
        assert!(
            st.reasons.contains(&(MissionReason::FileRejected as i32)),
            "{st:?}"
        );
        assert!(st.file_error.contains("Caucasus.miz"), "{}", st.file_error);
    }
    until(&hub, 600, "the load's generation", running);
    assert!(reasons(&hub.lock()).contains(&MissionReason::FileRejected));
    // A build that uses the file clears it.
    std::fs::write(&file, TEMPLATE).expect("fix the file");
    hub.lock().reload(&cfg, 1).expect("reload");
    assert_eq!(reasons(&hub.lock()), [MissionReason::LoadOwed]);
    until(&hub, 600, "running", running);
    assert_eq!(reasons(&hub.lock()), []);
    // A file the store has no room for is not kept: the build uses the last
    // good copy and names the cause. A create is refused with SPACE_LOW.
    let kept = hub.lock().last_good_of(1).expect("last good").body;
    std::fs::write(&file, [TEMPLATE, b"x"].concat()).expect("change the file");
    let release = |g: &mut Inner| g.space_extra = 0;
    let mut g = hub.lock();
    g.space_extra = u64::MAX / 2;
    let built = g
        .build_play_copy(1, &g.next_of(1))
        .expect("build")
        .expect("build");
    assert!(built.accepted.is_none());
    let why = built.rejected.expect("rejected");
    assert!(why.contains("would not fit in the store"), "{why}");
    assert_eq!(g.last_good_of(1).expect("last good").body, kept);
    let e = g.space_check(0, 1).expect_err("space low");
    assert_eq!(e.code(), tonic::Code::ResourceExhausted);
    release(&mut g);
    let built = g
        .build_play_copy(1, &g.next_of(1))
        .expect("build")
        .expect("build");
    assert!(built.accepted.is_some() && built.rejected.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_campaign_is_refused_when_the_store_has_no_room_for_the_file() {
    use nanoprobe_proto::v1alpha1::campaign_service_client::CampaignServiceClient;
    let s = served_folder().await;
    let lease = lease_of(&s.channel).await;
    let mut campaigns = CampaignServiceClient::new(s.channel.clone());
    let size = std::fs::metadata(s._dirs.path().join("missions").join("Caucasus.miz"))
        .expect("file")
        .len();
    {
        // Free space one byte short of the file's size, over nothing.
        s.hub.lock().space_free = Some(size - 1);
    }
    let e = campaigns
        .create_campaign(create(&lease, "a", "Caucasus", false))
        .await
        .expect_err("space low");
    assert_eq!(e.code(), Code::ResourceExhausted, "{e:?}");
    assert_eq!(
        nanoprobe_proto::errors::reason(&e),
        ErrorReason::SpaceLow,
        "{e:?}"
    );
    assert!(s.hub.lock().campaigns.is_empty(), "no campaign was made");
    // Free space equal to the file's size is enough.
    s.hub.lock().space_free = Some(size);
    campaigns
        .create_campaign(create(&lease, "a", "Caucasus", false))
        .await
        .expect("the same call succeeds with room");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn five_calls_are_refused_while_another_mission_runs() {
    use nanoprobe_proto::v1alpha1::campaign_service_client::CampaignServiceClient;
    use nanoprobe_proto::v1alpha1::commands_service_client::CommandsServiceClient;
    use nanoprobe_proto::v1alpha1::extension_service_client::ExtensionServiceClient;
    use nanoprobe_proto::v1alpha1::mission_service_client::MissionServiceClient;
    let s = served_folder().await;
    let lease = lease_of(&s.channel).await;
    let mut campaigns = CampaignServiceClient::new(s.channel.clone());
    let id = campaigns
        .create_campaign(create(&lease, "a", "Caucasus", true))
        .await
        .expect("create")
        .into_inner()
        .campaign
        .expect("campaign")
        .id;
    let mission = MissionServiceClient::new(s.channel.clone());
    let status = |mut m: MissionServiceClient<tonic::transport::Channel>| async move {
        m.get_server_status(pb::GetServerStatusRequest {})
            .await
            .expect("status")
            .into_inner()
            .status
            .expect("status")
            .campaign_mission
    };
    for _ in 0..200 {
        if status(mission.clone()).await.is_some_and(|m| m.running) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(status(mission.clone()).await.expect("status").running);
    {
        let mut g = s.hub.lock();
        fake(&mut g).load_mission_named("Other.miz");
    }
    let mut st = status(mission.clone()).await.expect("status");
    for _ in 0..200 {
        // The generation is named at its RUNNING, after its LOADING.
        if !st.running && st.dcs_mission == "Other.miz" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        st = status(mission.clone()).await.expect("status");
    }
    assert!(!st.running);
    assert_eq!(st.dcs_mission, "Other.miz");
    assert_eq!(st.reasons, [MissionReason::OtherMission as i32]);
    let write = |key: &str| pb::Write {
        lease: Some(lease.clone()),
        idempotency: Some(pb::Idempotency { key: key.into() }),
        campaign_id: id,
    };
    let refused = |e: tonic::Status| {
        assert_eq!(e.code(), Code::FailedPrecondition, "{e:?}");
        assert_eq!(
            nanoprobe_proto::errors::reason(&e),
            ErrorReason::MissionNotLoaded,
            "{e:?}"
        );
    };
    let mut commands = CommandsServiceClient::new(s.channel.clone());
    refused(
        commands
            .capture(pb::CaptureRequest {
                write: Some(write("k1")),
                entity_id: 1,
            })
            .await
            .expect_err("capture"),
    );
    refused(
        commands
            .materialize(pb::MaterializeRequest {
                write: Some(write("k2")),
                entity_ids: vec![1],
            })
            .await
            .expect_err("materialize"),
    );
    refused(
        commands
            .do_effect(pb::DoEffectRequest {
                write: Some(write("k3")),
                effect: Some(pb::Effect {
                    effect: Some(pb::effect::Effect::PictureStop(pb::PictureStop::default())),
                }),
            })
            .await
            .expect_err("do_effect"),
    );
    let mut ext = ExtensionServiceClient::new(s.channel.clone());
    refused(
        ext.invoke_lua(pb::InvokeLuaRequest {
            write: Some(write("k4")),
            name: "x".into(),
            args: None,
        })
        .await
        .expect_err("invoke"),
    );
    refused(
        ext.eval_lua(pb::EvalLuaRequest {
            write: Some(write("k5")),
            source: "return 1".into(),
        })
        .await
        .expect_err("eval"),
    );
    // Calls that send at once and store nothing answer `DCS_NOT_READY` until
    // the campaign's mission runs; chat needs only an attached agent.
    let not_ready = |e: tonic::Status| {
        assert_eq!(e.code(), Code::Unavailable, "{e:?}");
        assert_eq!(
            nanoprobe_proto::errors::reason(&e),
            ErrorReason::DcsNotReady,
            "{e:?}"
        );
    };
    use nanoprobe_proto::v1alpha1::players_service_client::PlayersServiceClient;
    let mut players = PlayersServiceClient::new(s.channel.clone());
    not_ready(
        commands
            .adjust_warehouse_stock(pb::AdjustWarehouseStockRequest {
                write: Some(write("k6")),
                theater: "Caucasus".into(),
                airbase: "Batumi".into(),
                weapon: [("Mk-82".to_owned(), 1.0)].into(),
                ..pb::AdjustWarehouseStockRequest::default()
            })
            .await
            .expect_err("adjust"),
    );
    not_ready(
        players
            .send_message(pb::SendMessageRequest {
                write: Some(write("k7")),
                audience: Some(pb::Audience {
                    to: Some(pb::audience::To::All(true)),
                }),
                text: "hello".into(),
                seconds: 5.0,
                clear: false,
            })
            .await
            .expect_err("message"),
    );
    players
        .send_chat(pb::SendChatRequest {
            write: Some(write("k8")),
            ucid: String::new(),
            text: "hello".into(),
        })
        .await
        .expect("chat needs only an attached agent");
}

#[test]
fn samples_of_another_mission_change_no_last_known_airbase_value() {
    use nanoprobe_sidecar::stock::{Item, Stock};
    let (_dir, _missions, _cfg, hub) = running_campaign(0);
    let mut stock = Stock::default();
    stock.set(Item::Weapon("Mk-82".into()), 10.0);
    {
        let mut g = hub.lock();
        fake(&mut g).add_airbase("Batumi", 2, stock);
    }
    steps(&hub, 40);
    let owner = |hub: &Hub| {
        hub.lock().campaigns[&1]
            .store
            .airbase_last("Batumi")
            .and_then(|a| a.coalition)
    };
    assert_eq!(owner(&hub), Some(2), "the campaign's mission is play");
    // An administrator loads another mission, which holds the airbase under
    // another owner: its samples are not play.
    {
        let mut g = hub.lock();
        fake(&mut g).load_mission_named("Other.miz");
        fake(&mut g).capture_airbase("Batumi", 1);
    }
    until(&hub, 200, "another mission runs", |g| !running(g));
    steps(&hub, 60);
    assert_eq!(
        owner(&hub),
        Some(2),
        "another mission's samples are not play"
    );
}
