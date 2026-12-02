//! The lifetime of adopted units: they follow the binding across mission
//! generations and sidecar restarts, share a group binding, and are never
//! reconciled.

use std::cell::RefCell;

use nanoprobe_sidecar::ids::EntityId;
use nanoprobe_sidecar::lifecycle::State;
use nanoprobe_sidecar::players::{Ctx, Note, Roster, Unmanaged};
use nanoprobe_sidecar::replay::Batch;
use nanoprobe_sidecar::sim::SimAdapter;
use nanoprobe_sidecar::sim::wire::Input;
use nanoprobe_sidecar::store::LostPolicy;
use nanoprobe_sidecar::store::{Entry, Flight, RemoveCause};
use nanoprobe_sim_fake::Config;
use nanoprobe_sim_fake::harness::{Op, World};
use nanoprobe_transport::layout::kind;

struct Probe {
    w: World,
    roster: Roster,
    cursor: usize,
    notes: Vec<Note>,
}

impl Probe {
    fn new() -> Probe {
        let mut w = World::new(1, 0, LostPolicy::Report);
        w.settle().expect("settles");
        let mut p = Probe {
            w,
            roster: Roster::new(),
            cursor: 0,
            notes: Vec::new(),
        };
        p.fold();
        p
    }

    /// A world whose subscribed sweep never runs in a test's frames.
    fn quiet() -> Probe {
        let mut w = World::with_config(
            1,
            0,
            LostPolicy::Report,
            Config {
                event_queue: 6,
                positions_every: 1_000_000,
                ..Config::default()
            },
        );
        w.settle().expect("settles");
        let mut p = Probe {
            w,
            roster: Roster::new(),
            cursor: 0,
            notes: Vec::new(),
        };
        p.fold();
        p
    }

    fn fold(&mut self) {
        let w = &mut self.w;
        let env = RefCell::new((&mut w.rec, &mut w.store, &mut w.sim));
        let bound = |o: u64| {
            let g = env.borrow();
            g.0.entity_of(&*g.1, o)
        };
        let adopt = |u: &Unmanaged| {
            let mut g = env.borrow_mut();
            let (rec, store, sim) = &mut *g;
            rec.adopt(store, &mut **sim as &mut dyn SimAdapter, u)
        };
        let ctx = Ctx {
            now: 1.0,
            bound: &bound,
            adopt: Some(&adopt),
        };
        for b in &w.recording.batches[self.cursor..] {
            if let Batch::Records(rs) = b {
                for r in rs {
                    self.notes.extend(self.roster.fold(r, &ctx));
                }
            }
        }
        self.cursor = w.recording.batches.len();
    }

    fn ticks(&mut self, n: usize) {
        for _ in 0..n {
            self.w.tick().expect("tick");
            self.fold();
            self.w.rec.set_subscribed(self.roster.occupied_units());
        }
    }

    fn seat(&mut self, conn: u32, ucid: &str, slot: &str, group: u64) -> u64 {
        self.w.sim.connect_client(conn, ucid, "P", 2);
        self.w.sim.client_slot(conn, 2, slot);
        self.ticks(2);
        let o = self.w.sim.birth_client_unit_in(slot, group, "F-16C_50");
        self.ticks(3);
        o
    }
}

#[test]
fn units_of_one_group_share_one_group_binding_and_are_not_reconciled() {
    let mut p = Probe::new();
    let a = p.seat(2, "ucid-a", "10", 77);
    let b = p.seat(3, "ucid-b", "11", 77);
    p.ticks(30);
    let (ua, ga) = p.w.sim.binding_of(a).expect("row");
    let (ub, gb) = p.w.sim.binding_of(b).expect("row");
    assert!(ua != 0 && ub != 0 && ua != ub);
    assert_eq!(ga, gb, "one group, one group entity");
    // A unit write and a group write for each unit, none repeated.
    assert_eq!(p.w.sim.binds(), 4);
    assert_eq!(p.w.rec.adopted().len(), 2);
    assert!(
        p.w.rec
            .is_adopted(&p.w.store, nanoprobe_sidecar::ids::EntityId(ga))
    );
    // In the store as adopted, and not in the managed binding.
    assert!(p.w.store.is_adopted(EntityId(ua)));
    assert_eq!(
        p.w.store.group(EntityId(ga)).map(|g| g.members.len()),
        Some(2)
    );
    assert!(!p.w.rec.binding().contains_key(&a));
    assert!(p.w.sim.subscribed().contains(&a) && p.w.sim.subscribed().contains(&b));
    // The IDs are not any the store gives out later.
    let next = p.w.store.adopt_id().expect("id");
    assert!(next.0 > ua.max(ub).max(ga));
}

#[test]
fn a_unit_that_leaves_is_forgotten_and_a_new_generation_drops_every_adoption() {
    let mut p = Probe::new();
    let a = p.seat(2, "ucid-a", "10", 77);
    assert_eq!(p.w.rec.adopted().len(), 1);
    p.w.sim.kill(a);
    p.ticks(3);
    assert!(p.w.rec.adopted().is_empty());

    let b = p.seat(3, "ucid-b", "11", 78);
    assert_eq!(p.w.rec.adopted().len(), 1);
    p.w.sim.load_mission();
    p.ticks(40);
    assert!(p.w.rec.adopted().is_empty(), "the generation changed");
    assert!(p.roster.occupied_units().is_empty());
    let _ = b;
}

#[test]
fn a_sidecar_restart_reads_the_adoption_back_from_the_agent() {
    let mut p = Probe::new();
    let a = p.seat(2, "ucid-a", "10", 77);
    let (unit, group) = p.w.sim.binding_of(a).expect("row");
    let binds = p.w.sim.binds();
    p.w.apply(&Op::SidecarRestart).expect("restart");
    p.ticks(40);
    // The enumeration after the HELLO carries the binding the agent holds.
    let row = p.w.rec.adopted().get(&a).copied().expect("adopted again");
    assert_eq!((row.unit.0, row.group.0), (unit, group));
    assert_eq!(p.w.sim.binds(), binds, "nothing is bound twice");
    // A new adoption never reuses the IDs the agent holds.
    let next = p.w.store.adopt_id().expect("id");
    assert!(next.0 > unit.max(group));
}

/// The first `OBJECT` after a `HELLO` brings a flight read, as the agent
/// reads `inAir` and the life with it. The subscribed sweep is out of reach
/// (`positions_every`), and `inAir` changes while no sidecar reads, so the
/// read after the `HELLO` alone brings the state back.
#[test]
fn the_flight_read_after_the_hello_brings_the_state_and_the_life_back() {
    let mut p = Probe::quiet();
    let a = p.seat(2, "ucid-a", "10", 77);
    let (unit, _) = p.w.sim.binding_of(a).expect("row");
    let unit = EntityId(unit);
    // The truth moves while the store is not told: no event, no read.
    p.w.sim.set_in_air(a, true);
    p.w.sim.set_life0(unit.0, 3.0);
    assert!(p.w.sim.set_life_percent(unit.0, 50.0));
    p.ticks(4);
    assert_ne!(flight(&p, unit), Some(Flight::Air), "nothing read it");
    p.w.apply(&Op::SidecarRestart).expect("restart");
    p.ticks(40);
    assert_eq!(
        flight(&p, unit),
        Some(Flight::Air),
        "the flight state is read again"
    );
    let life = p.w.store.unit(unit).expect("unit").state.life;
    assert!(
        (life - 1.5).abs() < 1e-6,
        "the life the agent reads, {life}"
    );
}

/// A damaged unit keeps its life through a restart: the flight read after
/// the `HELLO` reads the life it has, not a full one.
#[test]
fn a_damaged_unit_keeps_its_life_through_a_restart() {
    let mut p = Probe::quiet();
    let a = p.seat(2, "ucid-a", "10", 77);
    let (unit, _) = p.w.sim.binding_of(a).expect("row");
    let unit = EntityId(unit);
    p.w.sim.set_life0(unit.0, 2.0);
    assert!(p.w.sim.set_life_percent(unit.0, 25.0));
    // The first read after the restart is the one that sets it.
    p.w.apply(&Op::SidecarRestart).expect("restart");
    p.ticks(40);
    let life = p.w.store.unit(unit).expect("unit").state.life;
    assert!((life - 0.5).abs() < 1e-6, "life {life}");
    // A second restart reads the same.
    p.w.apply(&Op::SidecarRestart).expect("restart");
    p.ticks(40);
    let life = p.w.store.unit(unit).expect("unit").state.life;
    assert!((life - 0.5).abs() < 1e-6, "life {life}");
}

/// An unsubscribed managed unit has no vitals sweep: its flight state after
/// a restart comes only with the first `OBJECT` after the `HELLO`.
#[test]
fn an_unsubscribed_managed_unit_reads_its_flight_state_after_the_hello() {
    let mut p = Probe::quiet();
    p.ticks(4);
    let (object, entity) =
        p.w.sim
            .objects()
            .into_iter()
            .find(|(_, _, e)| *e != 0)
            .map(|(o, _, e)| (o, EntityId(e)))
            .expect("a managed unit");
    assert!(!p.w.sim.subscribed().contains(&object));
    p.w.sim.set_in_air(object, true);
    p.ticks(4);
    assert_ne!(flight(&p, entity), Some(Flight::Air), "nothing read it");
    p.w.apply(&Op::SidecarRestart).expect("restart");
    p.ticks(40);
    assert_eq!(flight(&p, entity), Some(Flight::Air));
}

#[test]
fn a_binding_the_agent_lost_is_written_again() {
    let mut p = Probe::new();
    let a = p.seat(2, "ucid-a", "10", 77);
    let ids = p.w.sim.binding_of(a).expect("row");
    let binds = p.w.sim.binds();
    // The agent's binding is cleared as a campaign change clears it; the
    // next enumeration carries the rows with no entity.
    let own = p.w.store.campaign().0;
    p.w.sim.set_campaign(own + 1);
    p.w.sim.set_campaign(own);
    assert_eq!(p.w.sim.binding_of(a), Some((0, 0)));
    // Two enumerations must agree before the row is bound again.
    p.ticks(160);
    assert_eq!(p.w.sim.binding_of(a), Some(ids), "bound again, same IDs");
    assert_eq!(p.w.sim.binds(), binds + 2);
}

/// An adoption is a store entity with no spec: journalled, sampled, with a
/// flight state from reads and events, and it ends at the leave with
/// `ADOPTION_ENDED`. A unit of the same DCS group brings the group back
/// under its ID, without the unit that left (spec/world.md, "Adopted
/// entities").
#[test]
fn an_adoption_is_journalled_sampled_and_ends_at_the_leave() {
    let mut p = Probe::new();
    let a = p.seat(2, "ucid-a", "10", 77);
    p.ticks(10);
    let (ua, ga) = p.w.sim.binding_of(a).expect("row");
    let (ua, ga) = (EntityId(ua), EntityId(ga));
    let g = p.w.store.group(ga).expect("group").clone();
    assert_eq!(g.state, State::Adopted);
    assert_eq!(g.spec_rev, 0);
    assert!(g.adopted_in.is_some());
    assert_eq!(g.members, vec![ua]);
    let u = p.w.store.unit(ua).expect("unit").clone();
    assert_eq!(u.label, "client-10");
    assert_eq!(u.object, a);
    assert!(u.sampled.at.is_some(), "positions reach the adopted unit");
    // The first read, at the row's add, says it is on the ground.
    assert_eq!(u.sampled.flight.map(|f| f.0), Some(Flight::Ground));
    assert!(
        p.w.store
            .entries()
            .iter()
            .any(|e| matches!(e, Entry::Adopted { unit, group } if *unit == ua && *group == ga))
    );

    // A takeoff sets it at once; a subscribed read follows the truth.
    p.w.sim.takeoff(a);
    p.ticks(2);
    assert_eq!(flight(&p, ua), Some(Flight::Air));
    p.w.sim.land(a);
    p.ticks(2);
    assert_eq!(flight(&p, ua), Some(Flight::Ground));
    p.w.sim.set_in_air(a, true);
    p.ticks(12);
    assert_eq!(flight(&p, ua), Some(Flight::Air), "the subscribed read");

    // The leave ends the unit's adoption, then the group's.
    p.w.sim.leave_client_unit(a);
    p.ticks(3);
    let u = p.w.store.unit(ua).expect("kept until the purge");
    assert!(u.missing && !u.removed && !u.dead, "OBJECT_GONE MISSING");
    // The OBJECT_GONE belongs to a later frame than the leave event.
    let (mut frame, mut leave, mut gone) = (0u64, None, None);
    for b in &p.w.recording.batches {
        let Batch::Records(rs) = b else { continue };
        for r in rs {
            if u64::from(r.kind) == kind::FRAME {
                frame += 1;
            }
            match Input::decode(r.kind, &r.payload) {
                Ok(Input::Event(e)) if e.id == 21 => leave = Some(frame),
                Ok(Input::ObjectGone(g)) if g.object == a => gone = Some(frame),
                _ => {}
            }
        }
    }
    let (leave, gone) = (leave.expect("leave event"), gone.expect("object gone"));
    assert!(gone > leave, "gone in frame {gone}, leave in frame {leave}");
    let g = p.w.store.group(ga).expect("group");
    assert!(g.removed);
    assert!(p.w.store.entries().iter().any(|e| matches!(
        e,
        Entry::Removed { entity, cause: RemoveCause::AdoptionEnded } if *entity == ga
    )));
    assert!(!p.w.store.attackable(ga) && !p.w.store.attackable(ua));

    // Another unit of the same DCS group: the same group ID, the unit that
    // left pruned.
    let b = p.seat(3, "ucid-b", "11", 77);
    let (ub, gb) = p.w.sim.binding_of(b).expect("row");
    assert_eq!(EntityId(gb), ga);
    let g = p.w.store.group(ga).expect("group");
    assert!(!g.removed);
    assert_eq!(g.members, vec![EntityId(ub)]);
    assert!(p.w.store.unit(ua).is_none(), "the unit that left is pruned");
    assert!(p.w.store.attackable(ga) && p.w.store.attackable(EntityId(ub)));
}

fn flight(p: &Probe, unit: EntityId) -> Option<Flight> {
    p.w.store
        .unit(unit)
        .and_then(|u| u.sampled.flight)
        .map(|f| f.0)
}

/// A death ends the adoption with a death fact; a new mission generation
/// ends every other as `REMOVED`, and the group's purge waits for neither
/// once the generation changed.
#[test]
fn a_death_and_a_new_generation_end_adoptions() {
    let mut p = Probe::new();
    let a = p.seat(2, "ucid-a", "10", 77);
    let b = p.seat(3, "ucid-b", "11", 78);
    let (ua, ga) = p.w.sim.binding_of(a).expect("row");
    let (ub, gb) = p.w.sim.binding_of(b).expect("row");
    p.w.sim.kill(a);
    p.ticks(3);
    assert!(p.w.store.unit(EntityId(ua)).expect("unit").dead);
    assert!(p.w.store.group(EntityId(ga)).expect("group").removed);
    assert!(p.w.store.purge_waits(EntityId(ga)), "it may come back");

    p.w.sim.load_mission();
    p.ticks(40);
    let u = p.w.store.unit(EntityId(ub)).expect("unit");
    assert!(
        u.removed && !u.dead,
        "a new generation of the same boot is a removal"
    );
    assert!(p.w.store.group(EntityId(gb)).expect("group").removed);
    assert!(!p.w.store.purge_waits(EntityId(ga)));
    assert!(p.w.store.adopted_units().is_empty());
}

/// After a sidecar restart the store's adoption is read back; one that left
/// while no sidecar read the agent ends as `MISSING` at the first full
/// enumeration (spec/world.md, "Adopted entities", "Restart").
#[test]
fn a_restart_reads_adoptions_back_and_ends_the_ones_that_left() {
    let mut p = Probe::new();
    let a = p.seat(2, "ucid-a", "10", 77);
    let b = p.seat(3, "ucid-b", "11", 78);
    let (ua, _) = p.w.sim.binding_of(a).expect("row");
    let (ub, gb) = p.w.sim.binding_of(b).expect("row");
    p.w.apply(&Op::SidecarRestart).expect("restart");
    p.w.sim.remove_silently(b);
    p.ticks(160);
    assert!(p.w.store.adoption_lasts(EntityId(ua)), "read back");
    assert!(p.w.rec.adopted().contains_key(&a));
    let u = p.w.store.unit(EntityId(ub)).expect("unit");
    assert!(u.missing && !u.removed, "ended as MISSING");
    assert!(p.w.store.group(EntityId(gb)).expect("group").removed);
}
