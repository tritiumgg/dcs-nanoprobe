//! The last known owner and stock of an airbase come back after a new
//! generation, through the reconciler and the fake sim (spec/world.md,
//! "Airbase owner and stock").

use nanoprobe_sidecar::ids::{self, CampaignId, NameKind};
use nanoprobe_sidecar::lifecycle::State;
use nanoprobe_sidecar::sim::wire::{lv, opcode};
use nanoprobe_sidecar::stock::{Item, Stock};
use nanoprobe_sidecar::store::{
    AirbaseLast, Authority, Entry, LostPolicy, NewGroup, NewUnit, Point, UnitState,
};
use nanoprobe_sim_fake::FarpSpawns;
use nanoprobe_sim_fake::harness::{CAMPAIGN, Op, THEATER, World};
use nanoprobe_transport::codec::Lv;

const BASE: &str = "Batumi";

fn world() -> World {
    let mut w = World::new(0, 0, LostPolicy::Report);
    w.settle().expect("settles");
    w
}

fn ticks(w: &mut World, n: usize) {
    for _ in 0..n {
        w.tick().expect("tick");
    }
}

fn sent(w: &World, op: u16) -> usize {
    w.store
        .entries()
        .iter()
        .filter(|e| matches!(e, Entry::Command(c) if c.opcode == op))
        .count()
}

fn weapon(n: &str, c: f64) -> Stock {
    let mut s = Stock::default();
    s.set(Item::Weapon(n.into()), c);
    s
}

fn mk82() -> Item {
    Item::Weapon("Mk-82".into())
}

/// A world whose mission file has `BASE` (owner 2, ten Mk-82) and in which
/// DCS captured it for 1 and used six bombs, all sampled.
fn played() -> World {
    let mut w = world();
    w.sim.add_airbase(BASE, 2, weapon("Mk-82", 10.0));
    ticks(&mut w, 12);
    w.sim.capture_airbase(BASE, 1);
    w.sim.use_stock(BASE, mk82(), 4.0);
    ticks(&mut w, 12);
    let last = w.store.airbase_last(BASE).expect("last known");
    assert_eq!(last.coalition, Some(1));
    assert_eq!(last.stock.as_ref().and_then(|s| s.get(&mk82())), Some(4.0));
    w
}

fn load(w: &mut World) {
    w.apply(&Op::LoadMission).expect("load");
}

#[test]
fn the_last_known_values_come_back_once_after_a_new_generation() {
    let mut w = played();
    load(&mut w);
    w.settle().expect("settles");
    ticks(&mut w, 30);
    assert_eq!(w.sim.airbase_owner(BASE), Some(1));
    assert_eq!(w.sim.airbase_stock(BASE).unwrap().get(&mk82()), Some(4.0));
    assert_eq!(sent(&w, opcode::AIRBASE_OWNER), 1);
    assert_eq!(sent(&w, opcode::WAREHOUSE_SET), 1);
    assert_eq!(w.rec.counters().restored, 2);
    // Play again: DCS changes follow into the last known values.
    w.sim.use_stock(BASE, mk82(), 2.0);
    ticks(&mut w, 12);
    let last = w.store.airbase_last(BASE).unwrap();
    assert_eq!(last.stock.as_ref().and_then(|s| s.get(&mk82())), Some(2.0));
    assert_eq!(sent(&w, opcode::WAREHOUSE_SET), 1, "not sent again");
}

#[test]
fn nothing_is_sent_when_the_first_samples_equal_the_last_known_values() {
    let mut w = world();
    w.sim.add_airbase(BASE, 2, weapon("Mk-82", 10.0));
    ticks(&mut w, 12);
    load(&mut w);
    w.settle().expect("settles");
    ticks(&mut w, 30);
    assert_eq!(sent(&w, opcode::AIRBASE_OWNER), 0);
    assert_eq!(sent(&w, opcode::WAREHOUSE_SET), 0);
}

#[test]
fn the_first_samples_of_a_generation_are_not_play() {
    let mut w = played();
    // The set is answered not ready once: the first samples stay not play
    // until a later one, after its answer.
    w.sim.stock_not_ready(1);
    load(&mut w);
    for _ in 0..600 {
        w.tick().expect("tick");
        let last = w.store.airbase_last(BASE).unwrap();
        assert_eq!(last.coalition, Some(1), "the seed owner is not play");
        assert_eq!(
            last.stock.as_ref().and_then(|s| s.get(&mk82())),
            Some(4.0),
            "the seed stock is not play"
        );
    }
    assert_eq!(w.sim.airbase_stock(BASE).unwrap().get(&mk82()), Some(4.0));
    assert_eq!(
        sent(&w, opcode::WAREHOUSE_SET),
        2,
        "a set that does not apply for now is sent again"
    );
    assert_eq!(sent(&w, opcode::AIRBASE_OWNER), 1);
}

#[test]
fn a_desired_value_wins_over_the_last_known_one() {
    let mut w = played();
    w.store.set_airbase_owner(THEATER, BASE, 2);
    w.store.set_stock(THEATER, BASE, &weapon("Mk-82", 7.0));
    ticks(&mut w, 12);
    load(&mut w);
    w.settle().expect("settles");
    ticks(&mut w, 30);
    assert_eq!(w.sim.airbase_owner(BASE), Some(2));
    assert_eq!(w.sim.airbase_stock(BASE).unwrap().get(&mk82()), Some(7.0));
    // One command each over every generation: the owner and the count the
    // controller set, sent once per revision and generation.
    let owners = sent(&w, opcode::AIRBASE_OWNER);
    let sets = sent(&w, opcode::WAREHOUSE_SET);
    ticks(&mut w, 30);
    assert_eq!(sent(&w, opcode::AIRBASE_OWNER), owners);
    assert_eq!(sent(&w, opcode::WAREHOUSE_SET), sets);
}

#[test]
fn an_item_of_an_unlimited_category_is_skipped() {
    let mut w = world();
    // An airdrome with aircraft listed and no weapon listed (unlimited
    // munitions), and unlimited fuel (100,000).
    let mut stock = Stock::default();
    stock.set(Item::Aircraft("F-15C".into()), 5.0);
    stock.set(Item::Liquid(0), 100_000.0);
    w.sim.add_airbase(BASE, 2, stock);
    ticks(&mut w, 12);
    w.sim.use_stock(BASE, mk82(), 9.0);
    w.sim.use_stock(BASE, Item::Aircraft("F-15C".into()), 3.0);
    w.sim.use_stock(BASE, Item::Liquid(0), 50_000.0);
    ticks(&mut w, 12);
    load(&mut w);
    w.settle().expect("settles");
    ticks(&mut w, 30);
    let stock = w.sim.airbase_stock(BASE).unwrap();
    assert_eq!(stock.get(&Item::Aircraft("F-15C".into())), Some(3.0));
    assert_eq!(stock.get(&mk82()), None, "unlimited munitions: skipped");
    assert_eq!(
        stock.get(&Item::Liquid(0)),
        Some(100_000.0),
        "unlimited fuel: skipped"
    );
    assert_eq!(sent(&w, opcode::WAREHOUSE_SET), 1);
}

fn f15() -> Item {
    Item::Aircraft("F-15C".into())
}

/// An airport whose play copy lists no aircraft (dynamic spawn) and whose
/// stock DCS keeps limited: its aircraft were sampled during play, so the
/// restore sets them, though its first sample lists none (spec/world.md,
/// "Airbase owner and stock").
#[test]
fn a_dynamic_spawn_airports_last_known_aircraft_are_restored() {
    let mut w = world();
    w.sim.add_airbase(BASE, 2, weapon("Mk-82", 10.0));
    ticks(&mut w, 12);
    w.sim.use_stock(BASE, f15(), 3.0);
    ticks(&mut w, 12);
    let last = w.store.airbase_last(BASE).expect("last known");
    assert_eq!(last.stock.as_ref().and_then(|s| s.get(&f15())), Some(3.0));
    load(&mut w);
    w.settle().expect("settles");
    ticks(&mut w, 30);
    assert_eq!(w.sim.airbase_stock(BASE).unwrap().get(&f15()), Some(3.0));
    assert_eq!(sent(&w, opcode::WAREHOUSE_SET), 1);
    let last = w.store.airbase_last(BASE).unwrap();
    assert_eq!(last.stock.as_ref().and_then(|s| s.get(&f15())), Some(3.0));
}

/// An airport whose aircraft are unlimited since its last known stock was
/// sampled: the set is sent and changes no count (LIVE, E6). If the first
/// play sample lists no aircraft (UNVERIFIED), it clears the last known
/// aircraft.
#[test]
fn an_airport_unlimited_since_gets_the_set_and_its_first_play_sample_clears_the_aircraft() {
    let mut w = world();
    let mut stock = weapon("Mk-82", 10.0);
    stock.set(f15(), 5.0);
    w.sim.add_airbase(BASE, 2, stock);
    ticks(&mut w, 12);
    w.sim.use_stock(BASE, f15(), 3.0);
    ticks(&mut w, 12);
    w.sim.unlimit_aircraft(BASE);
    load(&mut w);
    w.settle().expect("settles");
    ticks(&mut w, 30);
    assert_eq!(sent(&w, opcode::WAREHOUSE_SET), 1, "the set is sent once");
    assert!(w.sim.airbase_stock(BASE).unwrap().aircraft.is_empty());
    let last = w.store.airbase_last(BASE).unwrap();
    assert!(
        last.stock.as_ref().is_some_and(|s| s.aircraft.is_empty()),
        "{last:?}"
    );
    // The next generation sends no aircraft.
    load(&mut w);
    w.settle().expect("settles");
    ticks(&mut w, 30);
    assert_eq!(sent(&w, opcode::WAREHOUSE_SET), 1, "nothing to restore");
}

#[test]
fn an_airbase_the_mission_does_not_hold_is_skipped_and_kept() {
    let mut w = played();
    let ghost = AirbaseLast {
        coalition: Some(1),
        stock: Some(weapon("Mk-82", 1.0)),
        agent_boot: 1,
        mission_gen: 1,
        stock_agent_boot: 1,
        stock_mission_gen: 1,
    };
    w.store.set_airbase_last("Ghost", Some(ghost.clone()));
    load(&mut w);
    w.settle().expect("settles");
    ticks(&mut w, 30);
    assert_eq!(w.store.airbase_last("Ghost"), Some(&ghost));
    assert_eq!(sent(&w, opcode::AIRBASE_OWNER), 1, "only the held airbase");
}

#[test]
fn a_new_reconciler_over_the_same_store_restores_the_last_known_values_in_the_next_generation() {
    let mut w = played();
    w.apply(&Op::SidecarRestart).expect("restart");
    w.settle().expect("settles");
    load(&mut w);
    w.settle().expect("settles");
    ticks(&mut w, 30);
    assert_eq!(w.sim.airbase_owner(BASE), Some(1));
    assert_eq!(w.sim.airbase_stock(BASE).unwrap().get(&mk82()), Some(4.0));
}

#[test]
fn a_sidecar_restart_inside_a_generation_restores_nothing() {
    let mut w = played();
    // DCS changes the airbase after the last sample the store holds.
    w.sim.capture_airbase(BASE, 2);
    w.sim.use_stock(BASE, mk82(), 1.0);
    let (owner, stock) = (
        sent(&w, opcode::AIRBASE_OWNER),
        sent(&w, opcode::WAREHOUSE_SET),
    );
    w.apply(&Op::SidecarRestart).expect("restart");
    w.settle().expect("settles");
    ticks(&mut w, 30);
    assert_eq!(sent(&w, opcode::AIRBASE_OWNER), owner);
    assert_eq!(sent(&w, opcode::WAREHOUSE_SET), stock);
    assert_eq!(w.sim.airbase_owner(BASE), Some(2));
    assert_eq!(w.sim.airbase_stock(BASE).unwrap().get(&mk82()), Some(1.0));
    // The last known values follow DCS, so a later generation restores them.
    let last = w.store.airbase_last(BASE).expect("last known");
    assert_eq!(last.coalition, Some(2));
    assert_eq!(last.stock.as_ref().and_then(|s| s.get(&mk82())), Some(1.0));
}

fn farp_spec(x: f64) -> NewGroup {
    NewGroup {
        theater: THEATER.into(),
        country: 2,
        category: 0,
        coalition: 2,
        units: vec![NewUnit {
            extra: lv::obj(vec![("category", lv::s("Heliports"))]),
            ..NewUnit::new(
                "FARP",
                UnitState {
                    at: Point { x, y: 0.0, z: 0.0 },
                    ..UnitState::default()
                },
            )
        }],
        authority: Authority::Sim,
        label: "FARP".into(),
        extra: Lv::Nil,
    }
}

#[test]
fn a_spawned_farp_is_restored_once_it_is_spawned_and_sampled_again() {
    let mut w = world();
    w.sim.farp_spawns(FarpSpawns {
        make_airbase: true,
        ..FarpSpawns::default()
    });
    let id = w.store.create_static(farp_spec(-2_000.0)).expect("static");
    let name = ids::name(NameKind::Static, CampaignId(CAMPAIGN), id);
    ticks(&mut w, 15);
    assert_eq!(w.store.group(id).unwrap().state, State::Live);
    w.sim.capture_airbase(&name, 1);
    w.sim.use_stock(&name, mk82(), 10.0);
    ticks(&mut w, 15);
    assert_eq!(w.store.airbase_last(&name).unwrap().coalition, Some(1));
    load(&mut w);
    w.settle().expect("settles");
    ticks(&mut w, 40);
    assert_eq!(w.store.group(id).unwrap().state, State::Live);
    assert_eq!(w.sim.airbase_owner(&name), Some(1));
    assert_eq!(w.sim.airbase_stock(&name).unwrap().get(&mk82()), Some(10.0));
    assert_eq!(w.rec.counters().carried, 0, "a restore, not a carry");
    assert!(w.rec.counters().restored >= 2);
}

#[test]
fn the_row_of_a_removed_farps_airbase_goes_once_the_static_is_destroyed() {
    let mut w = world();
    w.sim.farp_spawns(FarpSpawns {
        make_airbase: true,
        ..FarpSpawns::default()
    });
    let id = w.store.create_static(farp_spec(-2_000.0)).expect("static");
    let name = ids::name(NameKind::Static, CampaignId(CAMPAIGN), id);
    ticks(&mut w, 15);
    w.sim.capture_airbase(&name, 1);
    ticks(&mut w, 15);
    assert!(w.store.airbase_last(&name).is_some(), "sampled and kept");
    w.store.remove_entity(id).expect("remove");
    ticks(&mut w, 40);
    assert!(w.store.airbase_last(&name).is_none(), "the row is gone");
    // A load of the mission does not bring the airbase back.
    load(&mut w);
    w.settle().expect("settles");
    ticks(&mut w, 40);
    assert!(w.store.airbase_last(&name).is_none());
}

/// The other answer to the same UNVERIFIED question: a set of aircraft at an
/// airport whose aircraft are unlimited lists the kind. The last known stock
/// keeps it, and each generation sends one set (spec/world.md, "Airbase
/// owner and stock").
#[test]
fn an_airport_unlimited_since_whose_set_lists_the_kind_gets_one_set_each_generation() {
    let mut w = world();
    let mut stock = weapon("Mk-82", 10.0);
    stock.set(f15(), 5.0);
    w.sim.add_airbase(BASE, 2, stock);
    ticks(&mut w, 12);
    w.sim.use_stock(BASE, f15(), 3.0);
    ticks(&mut w, 12);
    w.sim.unlimit_aircraft(BASE);
    w.sim.unlimited_set_lists(true);
    for generation in 1..=2 {
        load(&mut w);
        w.settle().expect("settles");
        ticks(&mut w, 30);
        assert_eq!(
            sent(&w, opcode::WAREHOUSE_SET),
            generation,
            "one set per generation"
        );
        let last = w.store.airbase_last(BASE).unwrap();
        assert_eq!(last.stock.as_ref().and_then(|s| s.get(&f15())), Some(3.0));
    }
}

/// An airbase whose warehouse does not read: its owner part restores and
/// becomes play on its own, a capture follows into the last known owner and
/// the desired owner, and its last known stock is kept (spec/world.md,
/// "Airbase owner and stock").
#[test]
fn an_airbase_with_no_warehouse_sample_has_its_owner_restored_and_its_capture_observed() {
    let mut w = played();
    w.sim.unread_warehouse(BASE);
    load(&mut w);
    w.settle().expect("settles");
    ticks(&mut w, 30);
    assert_eq!(w.sim.airbase_owner(BASE), Some(1), "the owner is restored");
    assert_eq!(sent(&w, opcode::AIRBASE_OWNER), 1);
    assert_eq!(sent(&w, opcode::WAREHOUSE_SET), 0);
    // The owner part is play: a capture becomes the last known owner.
    w.sim.capture_airbase(BASE, 2);
    ticks(&mut w, 12);
    let last = w.store.airbase_last(BASE).unwrap();
    assert_eq!(last.coalition, Some(2));
    assert_eq!(
        last.stock.as_ref().and_then(|s| s.get(&mk82())),
        Some(4.0),
        "the last known stock is kept"
    );
    // A capture away from a desired owner in effect replaces it.
    w.store.set_airbase_owner(THEATER, BASE, 2);
    ticks(&mut w, 12);
    w.sim.capture_airbase(BASE, 1);
    ticks(&mut w, 12);
    assert_eq!(
        w.store.desired_owner(THEATER, BASE).map(|d| d.coalition),
        Some(1),
        "the capture is observed"
    );
}

/// `WAREHOUSE` rows lost to the ring delay only the stock part: the owner
/// is restored and play, and the stock is restored once its first sample
/// comes.
#[test]
fn a_dropped_warehouse_row_delays_only_the_stock_part() {
    let mut w = played();
    w.sim.drop_warehouse_rows(true);
    load(&mut w);
    w.settle().expect("settles");
    ticks(&mut w, 30);
    assert_eq!(w.sim.airbase_owner(BASE), Some(1));
    assert_eq!(sent(&w, opcode::AIRBASE_OWNER), 1);
    assert_eq!(sent(&w, opcode::WAREHOUSE_SET), 0);
    assert_eq!(w.sim.airbase_stock(BASE).unwrap().get(&mk82()), Some(10.0));
    w.sim.capture_airbase(BASE, 2);
    ticks(&mut w, 12);
    let last = w.store.airbase_last(BASE).unwrap();
    assert_eq!(last.coalition, Some(2), "the owner part is play");
    assert_eq!(last.stock.as_ref().and_then(|s| s.get(&mk82())), Some(4.0));
    w.sim.drop_warehouse_rows(false);
    ticks(&mut w, 30);
    assert_eq!(sent(&w, opcode::WAREHOUSE_SET), 1);
    assert_eq!(w.sim.airbase_stock(BASE).unwrap().get(&mk82()), Some(4.0));
    assert_eq!(
        w.sim.airbase_owner(BASE),
        Some(2),
        "the owner is not restored again"
    );
}

/// A sidecar restart after the owner part played and before the stock was
/// sampled: the owner's stamp is this generation's, so the owner is play,
/// and the stock's is the last one's, so the stock is still restored.
#[test]
fn a_sidecar_restart_after_the_owner_part_played_still_restores_the_stock() {
    let mut w = played();
    w.sim.drop_warehouse_rows(true);
    load(&mut w);
    w.settle().expect("settles");
    ticks(&mut w, 30);
    assert_eq!(sent(&w, opcode::AIRBASE_OWNER), 1);
    // DCS captures it in play; the last known owner follows.
    w.sim.capture_airbase(BASE, 2);
    ticks(&mut w, 12);
    assert_eq!(w.store.airbase_last(BASE).unwrap().coalition, Some(2));
    w.apply(&Op::SidecarRestart).expect("restart");
    w.settle().expect("settles");
    // Captured again before the restarted sidecar's first sample: an owner
    // part read as a past generation's would set 2 back.
    w.sim.capture_airbase(BASE, 1);
    w.sim.drop_warehouse_rows(false);
    ticks(&mut w, 30);
    assert_eq!(sent(&w, opcode::AIRBASE_OWNER), 1, "the owner is play");
    assert_eq!(w.sim.airbase_owner(BASE), Some(1));
    assert_eq!(sent(&w, opcode::WAREHOUSE_SET), 1);
    assert_eq!(w.sim.airbase_stock(BASE).unwrap().get(&mk82()), Some(4.0));
}

/// `AIRBASE` rows lost to the ring delay only the owner part: the stock is
/// restored and play, and the owner is restored once its first sample comes.
#[test]
fn a_dropped_airbase_row_delays_only_the_owner_part() {
    let mut w = played();
    w.sim.drop_airbase_rows(true);
    load(&mut w);
    w.settle().expect("settles");
    ticks(&mut w, 30);
    assert_eq!(sent(&w, opcode::WAREHOUSE_SET), 1);
    assert_eq!(w.sim.airbase_stock(BASE).unwrap().get(&mk82()), Some(4.0));
    assert_eq!(sent(&w, opcode::AIRBASE_OWNER), 0);
    w.sim.use_stock(BASE, mk82(), 3.0);
    ticks(&mut w, 12);
    let last = w.store.airbase_last(BASE).unwrap();
    assert_eq!(
        last.stock.as_ref().and_then(|s| s.get(&mk82())),
        Some(3.0),
        "the stock part is play"
    );
    assert_eq!(last.coalition, Some(1));
    w.sim.drop_airbase_rows(false);
    ticks(&mut w, 30);
    assert_eq!(sent(&w, opcode::AIRBASE_OWNER), 1);
    assert_eq!(w.sim.airbase_owner(BASE), Some(1));
}

/// Each part settles on its own command: while the stock's restore is
/// answered `NOT_READY`, the owner part is play, and a capture becomes the
/// last known owner and is not undone.
#[test]
fn the_owner_part_is_play_while_the_stock_restore_is_not_ready() {
    let mut w = played();
    w.sim.stock_not_ready(1_000);
    load(&mut w);
    w.settle().expect("settles");
    ticks(&mut w, 30);
    assert_eq!(sent(&w, opcode::AIRBASE_OWNER), 1);
    assert!(sent(&w, opcode::WAREHOUSE_SET) >= 1);
    assert_eq!(w.sim.airbase_stock(BASE).unwrap().get(&mk82()), Some(10.0));
    w.sim.capture_airbase(BASE, 2);
    ticks(&mut w, 12);
    assert_eq!(
        w.sim.airbase_stock(BASE).unwrap().get(&mk82()),
        Some(10.0),
        "still not ready"
    );
    assert_eq!(w.store.airbase_last(BASE).unwrap().coalition, Some(2));
    assert_eq!(
        sent(&w, opcode::AIRBASE_OWNER),
        1,
        "the capture is not undone"
    );
    w.sim.stock_not_ready(0);
    for _ in 0..600 {
        w.tick().expect("tick");
        if w.sim.airbase_stock(BASE).unwrap().get(&mk82()) == Some(4.0) {
            break;
        }
    }
    assert_eq!(w.sim.airbase_stock(BASE).unwrap().get(&mk82()), Some(4.0));
    assert_eq!(w.sim.airbase_owner(BASE), Some(2));
}

/// The mirror of the restart test: the stock part played and the owner was
/// not sampled. The owner's stamp stays the last generation's, so a
/// restarted sidecar still restores the owner.
#[test]
fn a_sidecar_restart_after_the_stock_part_played_still_restores_the_owner() {
    let mut w = played();
    let owner_stamp = w
        .store
        .airbase_last(BASE)
        .map(|l| (l.agent_boot, l.mission_gen));
    w.sim.drop_airbase_rows(true);
    load(&mut w);
    w.settle().expect("settles");
    ticks(&mut w, 30);
    let last = w.store.airbase_last(BASE).unwrap();
    let now = w.store.loaded().map(|l| (l.agent_boot, l.mission_gen));
    assert_eq!(
        Some((last.agent_boot, last.mission_gen)),
        owner_stamp,
        "owner stamp kept"
    );
    assert_eq!(Some((last.stock_agent_boot, last.stock_mission_gen)), now);
    w.apply(&Op::SidecarRestart).expect("restart");
    w.settle().expect("settles");
    w.sim.drop_airbase_rows(false);
    ticks(&mut w, 30);
    assert_eq!(sent(&w, opcode::AIRBASE_OWNER), 1);
    assert_eq!(w.sim.airbase_owner(BASE), Some(1));
    assert_eq!(sent(&w, opcode::WAREHOUSE_SET), 1, "the stock is play");
}
