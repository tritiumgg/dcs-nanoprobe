//! The sampler driven by a simulated shim and a recorder in place of the
//! link, on a made-up clock.

use super::*;
use nanoprobe_transport::records::{EnumEnd, ObjectGone, Warehouse};
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};

/// A recorder in place of the link.
struct Rec {
    records: Vec<(u64, Vec<u8>)>,
    began: Instant,
    interval_us: f64,
    share: f64,
    syscall: bool,
    hellos: u64,
    /// Event-class records the recorder pretends to have dropped.
    drops: u64,
    boot: u64,
    slice: f64,
    periods: [f64; 4],
    /// The commanded work the last frame handed on, µs.
    commanded: f64,
    /// When set, the recorder holds event-class and control-class records
    /// until a flush, as the link does, and a sample goes into `records` at
    /// once, past them. Unset, every record goes into `records` at once.
    queue: Option<Vec<(u64, Vec<u8>)>>,
    /// A sidecar attached and its `HELLO` is due: the next flush writes it
    /// after the queue and counts it, and samples are dropped until then
    /// (spec/records.md, "Delivery classes").
    hello_due: bool,
}

impl Rec {
    fn new(share: f64, interval_us: f64) -> Rec {
        Rec {
            records: Vec::new(),
            began: Instant::now(),
            interval_us,
            share,
            syscall: false,
            hellos: 1,
            drops: 0,
            boot: 1,
            slice: 0.0,
            periods: [0.0; 4],
            commanded: 0.0,
            queue: None,
            hello_due: false,
        }
    }

    /// A sidecar of `boot` attaches: the link takes its boot at once, and
    /// writes its `HELLO` at the next flush.
    fn attach(&mut self, boot: u64) {
        self.queue.get_or_insert_with(Vec::new);
        self.boot = boot;
        self.hello_due = true;
    }

    /// The records since the last `HELLO`, or every record when there is
    /// none.
    fn since_hello(&self) -> &[(u64, Vec<u8>)] {
        let at = self.records.iter().rposition(|(k, _)| *k == kind::HELLO);
        &self.records[at.map_or(0, |i| i + 1)..]
    }

    fn of(&self, k: u64) -> impl Iterator<Item = &Vec<u8>> {
        self.records
            .iter()
            .filter(move |(kk, _)| *kk == k)
            .map(|(_, p)| p)
    }
}

impl Port for Rec {
    fn enqueue(&mut self, kind: u16, payload: Vec<u8>) {
        match &mut self.queue {
            Some(q) => q.push((u64::from(kind), payload)),
            None => self.records.push((u64::from(kind), payload)),
        }
    }
    fn sample(&mut self, kind: u16, payload: &[u8]) -> bool {
        if self.hello_due {
            return false;
        }
        // A sample goes into the ring past anything queued: no `VITALS` row
        // may name an object whose `OBJECT` still waits in the queue.
        if u64::from(kind) == kind::VITALS
            && let Some(q) = &self.queue
        {
            let objects = Vitals::decode(payload).unwrap().object;
            for (k, p) in q {
                if *k == kind::OBJECT {
                    let o = Object::decode(p).unwrap().object;
                    assert!(
                        !objects.contains(&o),
                        "a VITALS of {o} passed its queued OBJECT"
                    );
                }
            }
        }
        self.records.push((u64::from(kind), payload.to_vec()));
        true
    }
    fn flush(&mut self) {
        if let Some(q) = &mut self.queue {
            self.records.append(q);
        }
        if std::mem::take(&mut self.hello_due) {
            self.hellos += 1;
            self.records.push((kind::HELLO, Vec::new()));
        }
    }
    fn max_payload(&self) -> usize {
        32 << 10
    }
    fn began(&self) -> Instant {
        self.began
    }
    fn frame_interval_us(&self) -> f64 {
        self.interval_us
    }
    fn overhead_share(&self) -> f64 {
        self.share
    }
    fn syscall_frame(&self) -> bool {
        self.syscall
    }
    fn hellos(&self) -> u64 {
        self.hellos
    }
    fn event_drops(&self) -> u64 {
        self.drops
    }
    fn served_boot(&self) -> u64 {
        self.boot
    }
    fn set_sampling(&mut self, slice_us: f64, periods: [f64; 4], _rows_per_clock: u64) {
        self.slice = slice_us;
        self.periods = periods;
    }
    fn set_frame_commanded(&mut self, us: f64) {
        self.commanded = us;
    }
}

#[derive(Clone, Debug)]
struct Obj {
    kind: u32,
    name: String,
    group: u64,
    group_name: String,
    pos: [f64; 3],
    speed: f64,
    /// A static that can move.
    cargo: bool,
    /// DCS's category: 0 aircraft, 2 ground.
    category: u32,
}

/// What DCS holds, for the simulated shim.
#[derive(Default)]
struct World {
    objects: BTreeMap<u64, Obj>,
    births: Vec<u64>,
    airbases: usize,
    /// Airbase indexes the shim reports as tombstones: an empty name.
    gone_bases: Vec<u32>,
    /// The enumeration's list and how far it got.
    enum_list: Vec<u64>,
    enum_at: usize,
    /// What each batch costs apart from its rows, µs: the plan call, the
    /// shim's dispatch and its return.
    batch_us: f64,
    /// What resolving one birth costs, µs, when not the default.
    birth_us: Option<f64>,
    /// What reading each airbase's warehouse costs, µs, by its index, when
    /// not the default.
    base_us: Option<Vec<f64>>,
    /// What every 100th enumeration item costs, µs, when set: a
    /// `coalition.getGroups` call.
    enum_step_us: Option<f64>,
    /// When set, every second dear enumeration step costs this instead of
    /// `enum_step_us`.
    enum_step_alt: Option<f64>,
    /// Enumeration step calls so far, for the alternation, and those past a
    /// quarter of the cap (dear).
    enum_calls: u64,
    enum_steps: u64,
    /// A stall the next dear enumeration step takes on top of its cost, µs,
    /// as a garbage collection or a Wine stall inside `coalition.getGroups`.
    enum_stall: Option<f64>,
    /// Each enumeration's `ENUM_BEGIN` and `ENUM_END`, on the simulated
    /// clock.
    enum_spans: Vec<(Instant, Option<Instant>)>,
    /// What an enumeration item costs, µs, when not the default.
    enum_item_us: Option<f64>,
    /// What closing a batch costs, µs, on average; each close varies from
    /// half to one and a half times it.
    close_us: f64,
    /// Closes so far, for the variation.
    closes: u64,
    /// The host sweeps the units' positions itself in `frame`, each batch
    /// costing this much apart from its rows, µs, and each row `.1`.
    sweep: Option<(f64, f64)>,
    /// Rows the sweep read.
    swept: u64,
    /// Objects killed: their ID reads dead once DCS no longer has them.
    killed: HashSet<u64>,
    /// No sidecar is attached: frames run, nothing sweeps or pumps.
    detached: bool,
    /// Every second frame makes the system calls, as at 0.5 frames a second
    /// with a sidecar attached.
    alternate: bool,
    /// Existence checks the pumps made.
    checked: u64,
    /// When set, the host's sweep notes when it read each object.
    reads: Option<Reads>,
    /// Frames on which the sweep owed rows and read none, by why, in
    /// [`SweepWait`]'s order.
    waits: [u64; 5],
    /// What a row of each tier costs inside the pump, µs, where it is not
    /// [`cost`]'s default: a live cost.
    tier_us: [Option<f64>; 7],
    /// Births that arrive while a run goes on, as the spawns of a
    /// materialization do.
    stream: Option<Stream>,
    /// The pump resolves the newest birth first.
    newest_first: bool,
    /// What one loadout mark costs the pump, µs. `None`: the pump asks for
    /// no marks.
    mark_us: Option<f64>,
    /// When each streamed object was born, and how long after it its row
    /// was added, s.
    born: HashMap<u64, Instant>,
    lags: Vec<f64>,
    /// Loadout marks the pumps read.
    marks_read: u64,
}

/// A spawn stream: one unit born every `every` frames, `left` more to come.
/// Each birth is counted as the driver counts a birth event, and marked for
/// a loadout read when `held` says a player holds its slot.
struct Stream {
    next: u64,
    left: usize,
    every: u64,
    frame: u64,
    held: bool,
    /// One group of ten in this many moves, as [`halt_four_in_five`] has
    /// one in five; 0 for none.
    moving_in: u64,
    /// The spawn's handler reads the unit and adds its row, as commanded
    /// work, before the birth event counts (spec/commands.md, "Layout:
    /// GROUP_SPAWN").
    handler_adds: bool,
}

/// When the host's sweep read each object, and every gap between two reads
/// of one object, seconds, with the instant that closed it.
#[derive(Default)]
struct Reads {
    last: HashMap<u64, Instant>,
    gaps: Vec<(Instant, f64, u64)>,
}

impl World {
    fn found(&self, object: u64) -> Option<Found> {
        let o = self.objects.get(&object)?;
        Some(Found {
            object,
            group: o.group,
            kind: o.kind,
            category: o.category,
            coalition: 2,
            country: 2,
            life0: 3.0,
            name: o.name.clone(),
            type_name: "M-113".into(),
            group_name: o.group_name.clone(),
            movable: o.cargo,
        })
    }

    /// As the shim: a static's point is read when its row is added and when
    /// an enumeration finds it.
    fn spot(&self, s: &mut Sampler, object: u64) {
        if let Some(o) = self.objects.get(&object)
            && o.kind == object_kind::STATIC
        {
            s.spot(object, o.pos);
        }
    }

    fn spawn(&mut self, object: u64, kind: u32, name: String, speed: f64) {
        self.objects.insert(
            object,
            Obj {
                kind,
                name,
                group: if kind == object_kind::UNIT {
                    object / 10
                } else {
                    0
                },
                group_name: if kind == object_kind::UNIT {
                    format!("g{}", object / 10)
                } else {
                    String::new()
                },
                pos: [object as f64, 0.0, 0.0],
                speed,
                cargo: false,
                category: 2,
            },
        );
        self.births.push(object);
    }

    fn step(&mut self, dt: f64) {
        for o in self.objects.values_mut() {
            o.pos[0] += o.speed * dt;
        }
    }

    /// The frame's births from the spawn stream, at `now`: what the event
    /// handler does for each.
    fn arrive(&mut self, s: &mut Sampler, rec: &mut Rec, now: Instant) {
        let Some(st) = self.stream.as_mut() else {
            return;
        };
        st.frame += 1;
        if st.left == 0 || !st.frame.is_multiple_of(st.every) {
            return;
        }
        st.left -= 1;
        let (object, held, handler_adds) = (st.next, st.held, st.handler_adds);
        let moves = st.moving_in > 0 && (object / 10).is_multiple_of(st.moving_in);
        let speed = if moves { 5.0 } else { 0.0 };
        st.next += 1;
        self.spawn(object, object_kind::UNIT, format!("n{object}"), speed);
        // The handler's read is commanded work: the model's clock holds the
        // agent's own time only, so it does not move here. A unit whose row
        // the handler added has no lag; any other waits for the births tier.
        let added = handler_adds && self.found(object).is_some_and(|f| s.add(rec, f, false) > 0);
        if added {
            self.lags.push(0.0);
        } else {
            self.born.insert(object, now);
        }
        s.birth_waits();
        s.mark_loadout(Some(object as f64), Ammo::BIRTH, held);
    }
}

/// Microseconds each row costs on the simulated clock, by tier.
fn cost(tier: Tier) -> f64 {
    match tier {
        Tier::Births => 3.0,
        Tier::Enumeration => 1.0,
        Tier::Subscribed | Tier::Positions => 0.2,
        Tier::Stopped => 3.0,
        Tier::Vitals => 0.2,
        Tier::Warehouses => 50.0,
    }
}

struct Clock(Instant);

impl Clock {
    fn add(&mut self, us: f64) -> Instant {
        self.0 += Duration::from_nanos((us * 1000.0) as u64);
        self.0
    }
}

/// The shim's pump, simulated: what lua/agent/shim.lua does with the
/// sampler's plans.
fn pump(s: &mut Sampler, rec: &mut Rec, w: &mut World, clock: &mut Clock) {
    s.set_pending(w.births.len(), w.airbases);
    let b = s.begin(rec, clock.0);
    if !b.sample {
        return;
    }
    // The existence checks go first: a killed object reads dead, any other
    // that DCS no longer has raises.
    let mut ids = Vec::new();
    s.checks(&mut ids);
    w.checked += ids.len() as u64;
    for id in ids {
        if w.objects.contains_key(&id) {
            continue;
        }
        if w.killed.contains(&id) {
            s.gone(rec, id, Read::Value(Some(true)), Read::Value(Some(0.0)));
        } else {
            s.gone(rec, id, Read::Raised, Read::Raised);
        }
    }
    let mut slots = Vec::new();
    while let Some(plan) = {
        let t = clock.0;
        // Closing the last batch takes time: the clock moves on after the
        // plan's first read.
        w.closes += 1;
        let c = w.close_us * (0.5 + (w.closes * 7919 % 101) as f64 / 100.0);
        let closing = s.batch.tier.is_some();
        let c = if closing { c } else { 0.0 };
        let reads = std::cell::Cell::new(0u32);
        let p = s.plan(
            rec,
            || {
                reads.set(reads.get() + 1);
                if reads.get() == 1 {
                    t
                } else {
                    t + Duration::from_nanos((c * 1000.0) as u64)
                }
            },
            &mut slots,
        );
        if closing {
            clock.add(c);
        }
        p
    } {
        clock.add(w.batch_us);
        let mut stop = false;
        match plan.tier {
            Tier::Births => {
                for _ in 0..plan.rows {
                    let next = if w.newest_first {
                        w.births.pop()
                    } else {
                        (!w.births.is_empty()).then(|| w.births.remove(0))
                    };
                    let Some(object) = next else {
                        break;
                    };
                    // A birth the table already has costs the shim one
                    // `wants` check.
                    let wanted = s.wants(object);
                    if wanted && let Some(f) = w.found(object) {
                        s.add(rec, f, false);
                        w.spot(s, object);
                    }
                    let us = if wanted {
                        w.birth_us.unwrap_or(cost(plan.tier))
                    } else {
                        1.0
                    };
                    let t = clock.add(us);
                    if let Some(born) = w.born.remove(&object) {
                        w.lags.push(t.saturating_duration_since(born).as_secs_f64());
                    }
                    if s.item(|| t) {
                        stop = true;
                        break;
                    }
                }
            }
            Tier::Enumeration => {
                if plan.flag {
                    w.enum_list = w.objects.keys().copied().collect();
                    w.enum_at = 0;
                    w.enum_spans.push((clock.0, None));
                }
                for _ in 0..plan.rows {
                    if w.enum_at >= w.enum_list.len() {
                        s.enumeration_done(rec, clock.0);
                        if let Some(span) = w.enum_spans.last_mut() {
                            span.1.get_or_insert(clock.0);
                        }
                        break;
                    }
                    let object = w.enum_list[w.enum_at];
                    if w.enum_at.is_multiple_of(100)
                        && let Some(us) = w.enum_step_us
                    {
                        w.enum_calls += 1;
                        let alt = w.enum_calls.is_multiple_of(2);
                        let step = w.enum_step_alt.filter(|_| alt).unwrap_or(us);
                        // Only a dear step, past a quarter of the cap, counts
                        // as one: a frame with one is counted apart.
                        if step > SLICE_CAP_US / 4.0 {
                            w.enum_steps += 1;
                        }
                        clock.add(step);
                        if let Some(stall) = w.enum_stall.take() {
                            clock.add(stall);
                        }
                    }
                    w.enum_at += 1;
                    // As the shim's `visit`: one call for a known object,
                    // a read and `item` for a new one.
                    let t = clock.add(w.enum_item_us.unwrap_or(cost(plan.tier)));
                    let (found, end) = s.seen_item(rec, object, || t);
                    let end = if found == Some(0) {
                        if let Some(f) = w.found(object) {
                            s.add(rec, f, true);
                        }
                        w.spot(s, object);
                        s.item(|| t)
                    } else {
                        if found.is_some() {
                            w.spot(s, object);
                        }
                        end
                    };
                    if end {
                        stop = true;
                        break;
                    }
                }
                if !stop && w.enum_at >= w.enum_list.len() && s.enumeration().is_some() {
                    s.enumeration_done(rec, clock.0);
                    if let Some(span) = w.enum_spans.last_mut() {
                        span.1.get_or_insert(clock.0);
                    }
                }
            }
            Tier::Subscribed | Tier::Positions => {
                for &slot in &slots {
                    let p = s
                        .object_at(slot)
                        .and_then(|o| w.objects.get(&o))
                        .map(|o| o.pos);
                    let t = clock.add(w.tier_us[plan.tier.index()].unwrap_or(cost(plan.tier)));
                    let st = s.position(slot, p, || t);
                    if plan.flag {
                        s.attitude(slot, [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
                    }
                    if st {
                        stop = true;
                        break;
                    }
                }
            }
            Tier::Stopped => {
                for &slot in &slots {
                    s.attitude(slot, [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
                    let t = clock.add(cost(plan.tier));
                    if s.stopped_done(|| t) {
                        stop = true;
                        break;
                    }
                }
            }
            Tier::Vitals => {
                for &slot in &slots {
                    let t = clock.add(w.tier_us[plan.tier.index()].unwrap_or(cost(plan.tier)));
                    // A unit that wants its flight state reads it: in the
                    // air when its object ID is odd.
                    let air = s
                        .wants_flight(slot)
                        .then(|| s.row(slot).is_some_and(|r| r.found.object % 2 == 1));
                    if s.vitals(slot, Some(3.0), air, || t) {
                        stop = true;
                        break;
                    }
                }
            }
            Tier::Warehouses => {
                for &i in &slots {
                    let a = if w.gone_bases.contains(&i) {
                        Airbase::default()
                    } else {
                        Airbase {
                            object: u64::from(i) + 1,
                            coalition: 2,
                            airbase: format!("base{i}"),
                        }
                    };
                    let us = w
                        .base_us
                        .as_ref()
                        .map_or(cost(plan.tier), |v| v[i as usize % v.len()]);
                    let t = clock.add(us);
                    if s.airbase(rec, i, a, Some(Lv::Nil), || t) {
                        stop = true;
                        break;
                    }
                }
            }
        }
        let _ = stop;
    }
    // The loadout marks, after the tiers, as the shim's `loadouts`.
    if let Some(us) = w.mark_us {
        let mut marks = Vec::new();
        let n = s.loadouts_at(&mut marks, clock.0);
        w.marks_read += n as u64;
        clock.add(us * n as f64);
    }
    // A batch still open ends with its close, which takes what one in `plan`
    // does.
    if s.batch.tier.is_some() {
        w.closes += 1;
        let c = w.close_us * (0.5 + (w.closes * 7919 % 101) as f64 / 100.0);
        let t = clock.0;
        let reads = std::cell::Cell::new(0u32);
        s.end_pump(rec, || {
            reads.set(reads.get() + 1);
            if reads.get() == 1 {
                t
            } else {
                t + Duration::from_nanos((c * 1000.0) as u64)
            }
        });
        clock.add(c);
    } else {
        s.end_pump(rec, || clock.0);
    }
}

/// Frames at `fps` for `secs` seconds, a system-call frame costing
/// `syscall_us` once a second. Returns the agent's share of real time and
/// the position periods seen once a second.
struct Run {
    share: f64,
    samples: Vec<[f64; 4]>,
    /// Frames that pumped, frames that did not make system calls.
    pumps: usize,
    frames: usize,
    /// The longest frame, µs.
    longest_us: f64,
    /// The most credit left right after a pump frame, µs.
    #[cfg_attr(
        not(feature = "faults"),
        allow(dead_code, reason = "read by a faults test")
    )]
    credit_after_pump: f64,
    /// From the reports: frames that only swept rows, and those that ran
    /// past the budget by more than a clock interval.
    row_frames: u64,
    overrun_frames: u64,
    /// Debt the cap forgave, µs, and births' and the enumeration's time
    /// their balance forgave, from the reports.
    forgiven_us: f64,
    maintenance_forgiven_us: f64,
    /// From the reports: the host's sweeps, those their deadline stopped,
    /// and those that ran past their budget by more than the rows between
    /// two clock reads.
    sweeps: u64,
    sweep_cut: u64,
    sweep_overruns: u64,
    /// From the reports: each tier's rows, births first.
    #[cfg_attr(
        not(feature = "faults"),
        allow(dead_code, reason = "read by a faults test")
    )]
    tier_rows: [u64; 7],
    /// From the reports: vitals rows due at the target, and those the
    /// vitals cursor read (`due_vitals`, `swept_vitals`).
    vitals_due: f64,
    vitals_swept: u64,
    /// From the reports: pumps that planned no row.
    empty_pumps: u64,
    /// From the reports, each window: its seconds, its pumps, the pumps'
    /// batch time (`pump_work_us`), the measured call (`xcall_seen_us`) and
    /// the pumps that planned no row.
    windows: Vec<(f64, u64, f64, f64, u64)>,
    /// Seconds from the start to the first frame where the host's gate found
    /// the pump worth its call, and to the first pump.
    #[cfg_attr(
        not(feature = "faults"),
        allow(dead_code, reason = "read by a faults test")
    )]
    first_worth: Option<f64>,
    #[cfg_attr(
        not(feature = "faults"),
        allow(dead_code, reason = "read by a faults test")
    )]
    first_pump: Option<f64>,
    /// Existence checks waiting, once a second.
    checks: Vec<usize>,
    /// Frames over 250 µs, those whose pump came before any call was
    /// measured, and those with no dear enumeration step in them.
    over_250: usize,
    over_250_cold: usize,
    /// Frames over 250 µs whose pump the gate opened under its clamp, and
    /// those that were neither that, nor the first pump before any call was
    /// measured, nor a frame with a dear enumeration step in it.
    over_250_clamped: usize,
    over_250_other: usize,
    over_250_plain: usize,
    /// Frames over 250 µs with a batch for a tier whose cost per row or step
    /// was not yet measured: a first measurement, counted apart as the first pump.
    over_250_unmeasured: usize,
    /// Every report the run wrote.
    reports: Vec<Report>,
    /// The mean of what the host's sweep took of a frame, its rows and the
    /// savings it held back from the pump, at a gate while births waited,
    /// µs, and of the savings alone (`R`).
    sweep_hold_us: f64,
    reserve_us: f64,
    /// The least the call's estimate read after a gate, µs, and after a
    /// gate that opened while births waited.
    least_xcall_us: f64,
    least_open_xcall_us: f64,
    /// The most a frame left at the host's gate, µs: the slice less the
    /// frame's fixed work and the savings the gate keeps.
    most_left_us: f64,
    /// Frames each urgent check waited until the queue was empty, counting
    /// the frame that emptied it, and whether one still waits at the end.
    urgent_waits: Vec<usize>,
    urgent_waiting: bool,
}

fn run(s: &mut Sampler, rec: &mut Rec, w: &mut World, secs: f64, fps: f64, syscall_us: f64) -> Run {
    run_x(s, rec, w, secs, fps, syscall_us, 5.0, 2.0)
}

/// [`run`] with the cross-state call costing `xcall_us` and the link's work
/// before the decision `pre_us`.
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per knob of the simulation"
)]
fn run_x(
    s: &mut Sampler,
    rec: &mut Rec,
    w: &mut World,
    secs: f64,
    fps: f64,
    syscall_us: f64,
    xcall_us: f64,
    pre_us: f64,
) -> Run {
    let interval = 1e6 / fps;
    let mut clock = Clock(rec.began);
    let start = clock.0;
    let mut agent = 0.0;
    let mut samples = Vec::new();
    let frames = (secs * fps) as usize;
    let mut next_syscall = 0.0;
    let (mut pumps, mut counted, mut longest_us, mut credit_after_pump) = (0, 0, 0.0f64, 0.0f64);
    let (mut row_frames, mut overrun_frames, mut forgiven_us) = (0, 0, 0.0);
    let mut maintenance_forgiven_us = 0.0;
    let (mut sweeps, mut sweep_cut, mut sweep_overruns) = (0, 0, 0);
    let mut tier_rows = [0u64; 7];
    let (mut vitals_due, mut vitals_swept) = (0.0, 0);
    let mut empty_pumps = 0;
    let mut windows = Vec::new();
    let (mut first_worth, mut first_pump) = (None, None);
    let mut checks = Vec::new();
    let mut over_250 = 0;
    let mut over_250_cold = 0;
    let mut over_250_clamped = 0;
    let mut over_250_other = 0;
    let mut over_250_plain = 0;
    let mut over_250_unmeasured = 0;
    let mut reports = Vec::new();
    let mut report = None;
    let (mut hold_us, mut reserve_us, mut holds) = (0.0, 0.0, 0u32);
    let mut least_xcall_us = f64::INFINITY;
    let mut least_open_xcall_us = f64::INFINITY;
    let mut most_left_us = f64::NEG_INFINITY;
    let (mut urgent_waits, mut urgent_since) = (Vec::new(), None);
    for f in 0..frames {
        if !s.urgent.is_empty() {
            urgent_since.get_or_insert(f);
        }
        let t0 = start + Duration::from_nanos((f as f64 * interval * 1000.0) as u64);
        clock.0 = t0;
        rec.began = t0;
        let elapsed = f as f64 * interval / 1e6;
        w.step(interval / 1e6);
        w.arrive(s, rec, t0);
        rec.syscall = if w.alternate {
            f % 2 == 0
        } else {
            elapsed >= next_syscall
        };
        if rec.syscall {
            next_syscall += 1.0;
            clock.add(syscall_us);
        } else {
            // The link's work, then the cross-state call when the frame
            // samples, then `finish`.
            clock.add(pre_us);
            counted += 1;
            let mut clamped = false;
            let pumped = if w.detached {
                s.slice(rec, clock.0);
                false
            } else if let Some((batch_us, row_us)) = w.sweep {
                // As the driver's `frame`: the slice, the sweep with the
                // hook state's getter, then the gate.
                s.set_direct(true);
                s.slice(rec, clock.0);
                let now = clock.0;
                let rows = std::cell::Cell::new(0u64);
                let objects = &w.objects;
                let read_ids = std::cell::RefCell::new(Vec::new());
                let mut read = |object: u64| {
                    rows.set(rows.get() + 1);
                    read_ids.borrow_mut().push(object);
                    Ok(objects.get(&object).map(|o| o.pos))
                };
                // The sweep's clock: its fixed part, then each row read.
                let end = s.sweep(rec, now, &mut read, || {
                    now + Duration::from_nanos(
                        ((batch_us + rows.get() as f64 * row_us) * 1000.0) as u64,
                    )
                });
                w.swept += rows.get();
                if let Some(why) = s.sweep_wait() {
                    w.waits[why as usize] += 1;
                }
                if let Some(reads) = w.reads.as_mut() {
                    for object in read_ids.into_inner() {
                        if let Some(last) = reads.last.insert(object, end) {
                            reads.gaps.push((
                                end,
                                end.saturating_duration_since(last).as_secs_f64(),
                                object,
                            ));
                        }
                    }
                }
                clock.0 = end;
                if first_worth.is_none() && s.pump_worth(clock.0) {
                    first_worth = Some(elapsed);
                }
                if s.births > 0 {
                    hold_us +=
                        end.saturating_duration_since(now).as_secs_f64() * 1e6 + s.reserved();
                    reserve_us += s.reserved();
                    holds += 1;
                }
                let waited = s.births > 0;
                // What the frame leaves, as `Sampler::gate` reckons it.
                let reserved = if s.sub_wanted() || (!s.urgent.is_empty() && !s.behind()) {
                    0.0
                } else {
                    s.reserved()
                };
                let fixed = clock.0.saturating_duration_since(rec.began).as_secs_f64() * 1e6
                    + s.budget.events_us
                    - s.budget.commanded_us;
                most_left_us = most_left_us.max(s.budget.slice - fixed - reserved);
                let clamped0 = s.clamped_pumps;
                let open = s.gate(rec, clock.0);
                clamped = s.clamped_pumps > clamped0;
                least_xcall_us = least_xcall_us.min(s.xcall_us);
                if open && waited {
                    least_open_xcall_us = least_open_xcall_us.min(s.xcall_us);
                }
                open
            } else {
                s.decide(rec, clock.0)
            };
            let steps0 = w.enum_steps;
            // A pump before any call is measured: the gate has no floor yet.
            let cold = pumped && s.xcall_seen <= 0.0;
            let unmeasured0 = s.unmeasured_batches;
            if pumped {
                pumps += 1;
                first_pump.get_or_insert(elapsed);
                clock.add(xcall_us);
                pump(s, rec, w, &mut clock);
            }
            clock.add(1.0);
            report = s.end_frame(rec, clock.0);
            if pumped {
                credit_after_pump = credit_after_pump.max(s.credit_us());
            }
            let frame_us = clock.0.saturating_duration_since(t0).as_secs_f64() * 1e6;
            // A batch for a tier not yet measured: its rows' or steps' cost
            // is a guess until the batch measures it.
            let unmeasured = s.unmeasured_batches > unmeasured0 && !cold;
            over_250 += usize::from(frame_us > SLICE_CAP_US);
            over_250_cold += usize::from(frame_us > SLICE_CAP_US && cold);
            over_250_clamped += usize::from(frame_us > SLICE_CAP_US && clamped);
            over_250_unmeasured += usize::from(frame_us > SLICE_CAP_US && unmeasured && !clamped);
            over_250_other += usize::from(
                frame_us > SLICE_CAP_US
                    && !cold
                    && !clamped
                    && !unmeasured
                    && w.enum_steps == steps0,
            );
            // A frame past the cap with no dear enumeration step in it.
            over_250_plain += usize::from(frame_us > SLICE_CAP_US && w.enum_steps == steps0);
            longest_us = longest_us.max(frame_us);
        }
        if rec.syscall {
            report = s.end_frame(rec, clock.0);
        }
        if let Some(r) = report.take() {
            row_frames += r.row_frames;
            overrun_frames += r.overrun_frames;
            forgiven_us += r.forgiven_us;
            maintenance_forgiven_us += r.maintenance_forgiven_us;
            sweeps += r.sweeps;
            sweep_cut += r.sweep_cut;
            sweep_overruns += r.sweep_overruns;
            empty_pumps += r.empty_pumps;
            windows.push((
                r.window_s,
                r.pumps,
                r.spend.pump_work_us,
                r.xcall_seen_us,
                r.empty_pumps,
            ));
            vitals_due += r.vitals_due;
            vitals_swept += r.vitals_swept;
            for (sum, rows) in tier_rows.iter_mut().zip(r.spend.tier_rows) {
                *sum += rows;
            }
            reports.push(r);
        }
        agent += clock.0.saturating_duration_since(t0).as_secs_f64();
        if s.urgent.is_empty()
            && let Some(since) = urgent_since.take()
        {
            urgent_waits.push(f + 1 - since);
        }
        if f % (fps as usize).max(1) == 0 {
            samples.push(rec.periods);
            checks.push(s.checks_waiting());
        }
    }
    Run {
        share: agent / secs,
        samples,
        pumps,
        frames: counted,
        longest_us,
        credit_after_pump,
        row_frames,
        overrun_frames,
        forgiven_us,
        maintenance_forgiven_us,
        sweeps,
        sweep_cut,
        sweep_overruns,
        tier_rows,
        vitals_due,
        vitals_swept,
        empty_pumps,
        windows,
        first_worth,
        first_pump,
        checks,
        over_250,
        over_250_cold,
        over_250_clamped,
        over_250_other,
        over_250_plain,
        over_250_unmeasured,
        reports,
        sweep_hold_us: hold_us / f64::from(holds.max(1)),
        reserve_us: reserve_us / f64::from(holds.max(1)),
        least_xcall_us,
        least_open_xcall_us,
        most_left_us,
        urgent_waits,
        urgent_waiting: urgent_since.is_some(),
    }
}

fn world(units: u64, statics: u64, airbases: usize) -> World {
    let mut w = World {
        airbases,
        ..World::default()
    };
    for i in 1..=units {
        w.spawn(1000 + i, object_kind::UNIT, format!("u{i}"), 5.0);
    }
    for i in 1..=statics {
        w.spawn(100_000 + i, object_kind::STATIC, format!("s{i}"), 0.0);
    }
    w
}

/// Halt four groups of ten units in five, as the live scenario at 1,200 and
/// 2,000 objects does: a halted unit's position is read once in five sweeps.
fn halt_four_in_five(w: &mut World) {
    for (i, o) in w.objects.values_mut().enumerate() {
        if (i / 10) % 5 != 0 {
            o.speed = 0.0;
        }
    }
}

fn tail_mean(samples: &[[f64; 4]], tier: usize, n: usize) -> f64 {
    let tail = &samples[samples.len().saturating_sub(n)..];
    tail.iter().map(|p| p[tier]).sum::<f64>() / tail.len() as f64
}

#[test]
fn rates_meet_their_targets_and_the_mean_holds_at_2000_units() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(1960, 40, 20);
    run(&mut s, &mut rec, &mut w, 60.0, 110.0, 200.0);
    assert_eq!(s.len(), 2000);
    let r = run(&mut s, &mut rec, &mut w, 60.0, 110.0, 200.0);
    assert!(r.share <= 0.003 * 1.02, "share {}", r.share);
    for k in [
        kind::POSITIONS,
        kind::VITALS,
        kind::AIRBASE,
        kind::WAREHOUSE,
    ] {
        assert!(rec.of(k).count() > 0, "no record of kind {k}");
    }
    let pos = tail_mean(&r.samples, 0, 30);
    let vit = tail_mean(&r.samples, 1, 30);
    let wh = tail_mean(&r.samples, 2, 30);
    assert!((0.9..1.3).contains(&pos), "position period {pos}");
    assert!((4.5..6.0).contains(&vit), "vitals period {vit}");
    assert!((54.0..72.0).contains(&wh), "warehouse period {wh}");
}

/// A spawned FARP that is gone stays in the shim's list as a tombstone, an
/// empty name: the airbases after it keep their index, and nothing is
/// written for it.
#[test]
fn a_tombstone_airbase_writes_nothing() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(10, 0, 3);
    // Slots count from 0; the shim's list from 1.
    w.gone_bases = vec![1];
    run(&mut s, &mut rec, &mut w, 200.0, 110.0, 200.0);
    let names: BTreeSet<String> = rec
        .of(kind::AIRBASE)
        .filter_map(|p| Airbase::decode(p).ok())
        .map(|a| a.airbase)
        .collect();
    let want: BTreeSet<String> = ["base0", "base2"].iter().map(|n| n.to_string()).collect();
    assert_eq!(names, want);
    let stocked: BTreeSet<String> = rec
        .of(kind::WAREHOUSE)
        .filter_map(|p| Warehouse::decode(p).ok())
        .map(|x| x.airbase)
        .collect();
    assert_eq!(stocked, want);
}

/// A FARP spawned within a generation adds an airbase: the count the shim
/// gives grows, and the new index is read with the others.
#[test]
fn an_airbase_count_that_grows_reads_the_new_airbase() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(10, 0, 2);
    run(&mut s, &mut rec, &mut w, 130.0, 110.0, 200.0);
    let names = |rec: &Rec| -> Vec<String> {
        rec.of(kind::AIRBASE)
            .filter_map(|p| Airbase::decode(p).ok())
            .map(|a| a.airbase)
            .collect()
    };
    let before = names(&rec);
    assert!(!before.contains(&"base2".to_string()), "{before:?}");
    w.airbases = 3;
    run(&mut s, &mut rec, &mut w, 130.0, 110.0, 200.0);
    let after = names(&rec);
    let count = |n: &str, v: &[String]| v.iter().filter(|x| *x == n).count();
    assert!(count("base2", &after) > 0, "the new airbase was not read");
    for n in ["base0", "base1"] {
        assert!(
            count(n, &after) > count(n, &before),
            "{n} was not read again"
        );
    }
}

/// The host sweeps the units' positions in `frame` with LIVE costs (S10: a
/// row 0.7 µs, a batch 1.5 µs around its rows, the call 29 µs, the link's
/// work 2.2 µs): every unit is read once a second, the pump runs for the
/// other tiers only, and a spawn's births and the enumeration still get
/// their turn.
#[test]
fn the_hosts_sweep_reads_each_unit_once_a_second_and_leaves_the_pump_its_turn() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 100.0);
    let mut w = world(1960, 40, 20);
    w.sweep = Some((1.5, 0.7));
    w.batch_us = 7.0;
    w.close_us = 3.0;
    let r = run_x(&mut s, &mut rec, &mut w, 60.0, 100.0, 185.0, 29.0, 2.2);
    assert_eq!(s.len(), 2000, "births left: {}", w.births.len());
    let before = w.swept;
    let r2 = run_x(&mut s, &mut rec, &mut w, 60.0, 100.0, 185.0, 29.0, 2.2);
    assert!(
        r.share <= 0.003 * 1.02 && r2.share <= 0.003 * 1.02,
        "share {} {}",
        r.share,
        r2.share
    );
    let rate = (w.swept - before) as f64 / 60.0 / 1960.0;
    assert!(
        (0.95..1.05).contains(&rate),
        "each unit read {rate} times a second"
    );
    let pos = tail_mean(&r2.samples, 0, 30);
    let vit = tail_mean(&r2.samples, 1, 30);
    assert!((0.9..1.2).contains(&pos), "position period {pos}");
    assert!((4.5..6.5).contains(&vit), "vitals period {vit}");
    // The statics' points come with their vitals.
    let statics = rec
        .of(kind::POSITIONS)
        .filter_map(|p| Positions::decode(p).ok())
        .flat_map(|p| p.object)
        .filter(|o| *o > 100_000)
        .count();
    assert!(statics > 0, "no static's position");
    // With the ruled gate a pump comes every 4 frames when the pump reads
    // the positions (25 a second, LIVE). Here the simulated tiers below
    // positions stay owed, so the pump still runs often.
    assert!(
        r2.pumps as f64 / 60.0 < 15.0,
        "{} pumps a second; enumeration {:?} due {} stopped {} births {} call {} tiers {:?}",
        r2.pumps as f64 / 60.0,
        s.enumeration,
        s.enum_due,
        s.stopped.len(),
        s.births,
        s.xcall_seen,
        [Tier::Vitals, Tier::Warehouses]
            .map(|t| (s.tiers[t.index()].credit, s.tiers[t.index()].cost)),
    );
    assert!(r2.longest_us <= 250.0, "a frame of {} µs", r2.longest_us);
}

/// A row that costs the sweep twice what it planned with, and then ten times
/// (a slow getter): the sweep reads the clock every few rows and stops at
/// its deadline, so no frame passes 250 µs and the mean holds; the rows it
/// did not read stay owed, and the cost estimate follows within seconds.
#[test]
fn the_sweep_stops_at_its_deadline_when_a_row_costs_more_than_planned() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 100.0);
    let mut w = world(1960, 40, 20);
    w.sweep = Some((1.5, 0.7));
    w.batch_us = 7.0;
    w.close_us = 3.0;
    let settled = run_x(&mut s, &mut rec, &mut w, 90.0, 100.0, 185.0, 29.0, 2.2);
    assert_eq!(s.len(), 2000);
    assert!(
        settled.sweeps > 0 && settled.sweep_overruns == 0,
        "settled: {} overruns",
        settled.sweep_overruns
    );
    for (row_us, label) in [(1.4, "twice"), (7.0, "ten times")] {
        w.sweep = Some((1.5, row_us));
        let r = run_x(&mut s, &mut rec, &mut w, 20.0, 100.0, 185.0, 29.0, 2.2);
        assert!(
            r.longest_us <= 250.0,
            "{label}: a frame of {} µs",
            r.longest_us
        );
        assert!(r.share <= 0.003 * 1.02, "{label}: share {}", r.share);
        assert!(r.sweep_cut > 0, "{label}: no sweep was stopped");
        assert_eq!(r.sweep_overruns, 0, "{label}: a sweep ran past its budget");
        assert!(
            r.sweeps > 0 && r.forgiven_us == 0.0,
            "{label}: {} sweeps",
            r.sweeps
        );
    }
    // The estimate has followed the getter: sweeps are planned to fit again.
    let after = run_x(&mut s, &mut rec, &mut w, 20.0, 100.0, 185.0, 29.0, 2.2);
    assert!(
        after.sweep_cut * 10 <= after.sweeps,
        "{} of {} sweeps still stopped",
        after.sweep_cut,
        after.sweeps
    );
    assert!(
        (6.0..8.0).contains(&s.sweep_row_us),
        "row estimate {}",
        s.sweep_row_us
    );
}

/// The sweep's first rows, with no estimate of its own yet: a getter that
/// costs 50 µs a row is stopped within the clock interval, well inside the
/// frame's limit.
#[test]
fn a_cold_sweep_with_a_slow_getter_stays_inside_the_slice() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 100.0);
    let mut w = world(1960, 0, 0);
    w.sweep = Some((1.5, 50.0));
    let r = run_x(&mut s, &mut rec, &mut w, 30.0, 100.0, 185.0, 29.0, 2.2);
    assert!(r.longest_us <= 250.0, "a frame of {} µs", r.longest_us);
    assert!(r.share <= 0.003 * 1.02, "share {}", r.share);
    assert!(w.swept > 0, "nothing was read");
}

/// A row that costs the sweep 9 µs with an allowance of 500 µs a frame, as
/// on the mock (a debug build, Lua getters, a share of 5 %): a frame can
/// spend 250 µs at most, so the sweep's savings and its least batch are
/// taken from that. Sized from the allowance, the least batch was more than
/// a frame could ever read, the sweep never ran, and its savings shut the
/// pump out for good (the rehearsal, S10).
#[test]
fn a_dear_row_and_a_large_allowance_do_not_stop_the_sweep() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.05, 1e6 / 100.0);
    let mut w = world(480, 20, 4);
    w.sweep = Some((40.0, 9.0));
    w.batch_us = 7.0;
    w.close_us = 3.0;
    run_x(&mut s, &mut rec, &mut w, 20.0, 100.0, 185.0, 29.0, 2.2);
    assert_eq!(s.len(), 500, "births left: {}", w.births.len());
    let before = w.swept;
    let r = run_x(&mut s, &mut rec, &mut w, 20.0, 100.0, 185.0, 29.0, 2.2);
    let rate = (w.swept - before) as f64 / 20.0 / 480.0;
    assert!(
        (0.95..1.05).contains(&rate),
        "each unit read {rate} times a second"
    );
    assert!(
        r.pumps > 0 && r.longest_us <= 300.0,
        "{} pumps, a frame of {} µs",
        r.pumps,
        r.longest_us
    );
    let vit = tail_mean(&r.samples, 1, 10);
    assert!((4.5..6.5).contains(&vit), "vitals period {vit}");
}

/// A sidecar that attaches holds no samples. After its `HELLO` every row is
/// read again within seconds, the halted ones too: a position (a static's
/// with the enumeration the attach asks for), and life.
#[test]
fn an_attach_reads_every_row_again() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 100.0);
    let mut w = world(1960, 40, 20);
    halt_four_in_five(&mut w);
    w.sweep = Some((1.5, 0.7));
    run_x(&mut s, &mut rec, &mut w, 60.0, 100.0, 185.0, 29.0, 2.2);
    assert_eq!(s.len(), 2000);
    assert!(
        s.idle_units > 1500,
        "{} units read less often",
        s.idle_units
    );
    rec.hellos += 1;
    rec.records.clear();
    run_x(&mut s, &mut rec, &mut w, 10.0, 100.0, 185.0, 29.0, 2.2);
    let positions: std::collections::BTreeSet<u64> = rec
        .of(kind::POSITIONS)
        .filter_map(|p| Positions::decode(p).ok())
        .flat_map(|p| p.object)
        .collect();
    let vitals: std::collections::BTreeSet<u64> = rec
        .of(kind::VITALS)
        .filter_map(|p| Vitals::decode(p).ok())
        .flat_map(|p| p.object)
        .collect();
    assert_eq!(positions.len(), 2000, "positions after the attach");
    assert_eq!(vitals.len(), 2000, "life after the attach");
    // The halted rows go back to their slow schedule.
    run_x(&mut s, &mut rec, &mut w, 10.0, 100.0, 185.0, 29.0, 2.2);
    assert!(
        s.idle_units > 1500,
        "{} units read less often",
        s.idle_units
    );
}

/// Rows the records since the last `HELLO` give an `OBJECT`, rows they give
/// a `VITALS` row, and rows whose `VITALS` row comes before their `OBJECT`.
fn order_since_hello(rec: &Rec) -> (BTreeSet<u64>, BTreeSet<u64>, BTreeSet<u64>) {
    let (mut known, mut vital, mut early) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    for (k, p) in rec.since_hello() {
        if *k == kind::OBJECT {
            known.insert(Object::decode(p).unwrap().object);
        } else if *k == kind::VITALS {
            for o in Vitals::decode(p).unwrap().object {
                if !known.contains(&o) {
                    early.insert(o);
                }
                vital.insert(o);
            }
        }
    }
    (known, vital, early)
}

/// A sidecar of a new boot holds no row until the row's first `OBJECT`
/// after its `HELLO`: no row's `VITALS` goes before it (spec/records.md,
/// "Samples"), in the order the ring holds records. Every row still has its
/// life within seconds. Each attach comes after hits marked 50 rows. The
/// third one's `HELLO` is written by a flush inside a pump, after five
/// births queued their `OBJECT`: an order stricter than the driver's, which
/// pumps only once a new boot's first `HELLO` is written at a frame's last
/// flush.
#[test]
fn after_a_new_sidecar_attaches_no_vitals_precede_the_object() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 100.0);
    let mut w = world(1960, 40, 20);
    halt_four_in_five(&mut w);
    w.sweep = Some((1.5, 0.7));
    run_x(&mut s, &mut rec, &mut w, 60.0, 100.0, 185.0, 29.0, 2.2);
    assert_eq!(s.len(), 2000);
    for attach in 0..3u64 {
        for o in 1001 + attach * 100..1051 + attach * 100 {
            s.mark(Some(o as f64));
        }
        let hellos = rec.hellos;
        rec.attach(rec.boot + 1);
        if attach == 2 {
            for i in 0..5 {
                w.spawn(50_000 + i, object_kind::UNIT, format!("n{i}"), 5.0);
            }
        } else {
            // The frame's last flush, before the next frame's check_attach.
            rec.flush();
        }
        run_x(&mut s, &mut rec, &mut w, 10.0, 100.0, 185.0, 29.0, 2.2);
        assert_eq!(rec.hellos, hellos + 1, "attach {attach}: HELLO");
        if attach == 2 {
            // The births' OBJECT records went before the HELLO: the agent
            // counts those rows as not held.
            let at = rec.records.len() - rec.since_hello().len();
            let before: BTreeSet<u64> = rec.records[..at]
                .iter()
                .filter(|(k, _)| *k == kind::OBJECT)
                .map(|(_, p)| Object::decode(p).unwrap().object)
                .collect();
            assert!(
                (50_000..50_005).all(|o| before.contains(&o)),
                "the births' OBJECT records after the HELLO"
            );
        }
        let (known, vital, early) = order_since_hello(&rec);
        assert!(
            early.is_empty(),
            "attach {attach}: {} rows' VITALS before their OBJECT",
            early.len()
        );
        assert_eq!(known.len(), s.len(), "attach {attach}: OBJECT records");
        assert_eq!(
            vital.len(),
            s.len(),
            "attach {attach}: life after the attach"
        );
    }
}

/// A sidecar keeps its table across a later `HELLO` of its own boot, such as
/// the resync after `CONTROL_LOST`, so a subscribed row's life is not held
/// for the row's `OBJECT`: over three resyncs at live costs (an enumeration
/// item 10 µs, a `coalition.getGroups` step 570 µs), the subscribed rows,
/// which the enumeration reaches last, have life written before their
/// `OBJECT`.
#[test]
fn after_a_resync_subscribed_rows_keep_their_life() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 100.0);
    let mut w = world(1960, 40, 20);
    w.sweep = Some((1.5, 0.7));
    w.batch_us = 7.0;
    w.close_us = 3.0;
    w.enum_item_us = Some(10.0);
    w.enum_step_us = Some(570.0);
    halt_four_in_five(&mut w);
    s.set_campaign(1);
    for i in 1941..=1960u64 {
        w.objects.get_mut(&(1000 + i)).unwrap().name = unit_name(i);
    }
    run_x(&mut s, &mut rec, &mut w, 120.0, 100.0, 185.0, 35.0, 2.2);
    // After the first frame's attach, which drops what a sidecar of
    // another boot subscribed.
    s.subscribe(1.0, false, &(1941..=1960).collect::<Vec<_>>());
    run_x(&mut s, &mut rec, &mut w, 10.0, 100.0, 185.0, 35.0, 2.2);
    let watched: BTreeSet<u64> = (2941..=2960).collect();
    let rows: BTreeSet<u64> = s
        .sub_slots
        .iter()
        .filter_map(|slot| s.object_at(*slot))
        .collect();
    assert_eq!(rows, watched, "the subscribed rows");
    let mut before = 0;
    for _ in 0..3 {
        rec.attach(rec.boot);
        rec.flush();
        run_x(&mut s, &mut rec, &mut w, 30.0, 100.0, 185.0, 35.0, 2.2);
        let (_, _, early) = order_since_hello(&rec);
        before += watched.intersection(&early).count();
    }
    eprintln!("subscribed rows' life before their OBJECT: {before}");
    assert!(
        before > 0,
        "every subscribed row's life waited for its OBJECT"
    );
}

/// The agent's time around an attach at live costs (the costs of
/// `at_live_costs_the_fill_the_enumeration_and_no_row_owed_keep_the_pump_bound`),
/// and for each row the seconds from its first `OBJECT` after the `HELLO`
/// to its first life the new sidecar keeps: a `VITALS` after that
/// `OBJECT`. Prints its figures.
#[test]
#[ignore = "a measurement, run by hand"]
fn agent_time_around_an_attach_at_live_costs() {
    const SECS: u32 = 60;
    const ATTACHES: u32 = 5;
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 100.0);
    let mut w = world(1960, 40, 20);
    w.sweep = Some((1.5, 0.7));
    w.batch_us = 7.0;
    w.close_us = 3.0;
    w.enum_item_us = Some(10.0);
    w.enum_step_us = Some(570.0);
    halt_four_in_five(&mut w);
    run_x(&mut s, &mut rec, &mut w, 120.0, 100.0, 185.0, 35.0, 2.2);
    let (mut share, mut frames, mut over, mut plain) = (0.0, 0, 0, 0);
    let (mut longest, mut pumps) = (0.0f64, 0);
    for attach in 0..ATTACHES {
        // A sidecar of a new boot, with no table.
        rec.records.clear();
        rec.attach(rec.boot + 1);
        rec.flush();
        let mut object_at: BTreeMap<u64, u32> = BTreeMap::new();
        let mut life_at: BTreeMap<u64, u32> = BTreeMap::new();
        let mut early = 0;
        for second in 1..=SECS {
            let r = run_x(&mut s, &mut rec, &mut w, 1.0, 100.0, 185.0, 35.0, 2.2);
            share += r.share;
            frames += r.frames;
            over += r.over_250;
            plain += r.over_250_plain;
            longest = longest.max(r.longest_us);
            pumps += r.pumps;
            for (k, p) in rec.records.drain(..) {
                if k == kind::OBJECT {
                    object_at
                        .entry(Object::decode(&p).unwrap().object)
                        .or_insert(second);
                } else if k == kind::VITALS {
                    for o in Vitals::decode(&p).unwrap().object {
                        if object_at.contains_key(&o) {
                            life_at.entry(o).or_insert(second);
                        } else {
                            early += 1;
                        }
                    }
                }
            }
        }
        let waits: Vec<u32> = object_at
            .iter()
            .filter_map(|(o, at)| life_at.get(o).map(|l| l - at))
            .collect();
        // Rows whose `OBJECT` came 10 s or more before the end, with no
        // kept life.
        let unvital = object_at
            .iter()
            .filter(|(o, at)| **at + 10 <= SECS && !life_at.contains_key(o))
            .count();
        eprintln!(
            "attach {attach}: {} rows with an OBJECT, {} with life, {early} VITALS rows \
             before their OBJECT, {unvital} rows without life 10 s after their OBJECT, \
             longest wait {} s",
            object_at.len(),
            life_at.len(),
            waits.iter().max().copied().unwrap_or(0)
        );
    }
    let secs = f64::from(SECS * ATTACHES);
    eprintln!(
        "around an attach: share {:.5}, frames over 250 µs {:.4} % ({:.4} % with no \
         enumeration step), longest {longest:.0} µs, {:.2} pumps a second",
        share / secs,
        100.0 * over as f64 / frames.max(1) as f64,
        100.0 * plain as f64 / frames.max(1) as f64,
        pumps as f64 / secs
    );
}

/// One rule for births and the enumeration (S10 ruling on the adoption
/// brief, 1b): they earn half of each frame's sampling allowance, the sweep
/// saves from the other half while they wait, and the pump takes no second
/// half. With LIVE costs at 2,000 objects (an enumeration item 10 µs with
/// the table full, a `coalition.getGroups` step of 570 µs, the call 29 µs)
/// the enumeration keeps its 60 s period, and the positions and vitals keep
/// theirs while it runs.
#[test]
fn the_enumeration_keeps_its_period_at_2000_with_live_costs() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 100.0);
    let mut w = world(1960, 40, 20);
    w.sweep = Some((1.5, 0.7));
    w.batch_us = 7.0;
    w.close_us = 3.0;
    w.enum_item_us = Some(10.0);
    w.enum_step_us = Some(570.0);
    halt_four_in_five(&mut w);
    let first = run_x(&mut s, &mut rec, &mut w, 120.0, 100.0, 185.0, 29.0, 2.2);
    assert_eq!(s.len(), 2000, "births left: {}", w.births.len());
    let r = run_x(&mut s, &mut rec, &mut w, 240.0, 100.0, 185.0, 29.0, 2.2);
    assert!(
        first.share <= 0.003 * 1.02 && r.share <= 0.003 * 1.02,
        "share {} {}",
        first.share,
        r.share
    );
    let worst = |tier: usize| r.samples.iter().map(|p| p[tier]).fold(0.0f64, f64::max);
    // The period is begin to begin, 60 s. An enumeration of this size takes
    // about 35 s, and while one runs the reported period grows from the
    // last ended one's begin: at most the target plus the duration.
    let ended = s.periods()[3];
    assert!((59.0..61.0).contains(&ended), "enumeration period {ended}");
    assert!(
        worst(3) <= 60.0 + 40.0,
        "enumeration period grew to {}",
        worst(3)
    );
    assert!(
        worst(0) <= 1.3,
        "position period {} during an enumeration",
        worst(0)
    );
    assert!(
        worst(1) <= 7.5,
        "vitals period {} during an enumeration",
        worst(1)
    );
    assert_eq!(r.forgiven_us, 0.0);
}

/// LIVE, S10: a batch costs a fixed part (about 20 µs under Wine) besides
/// its rows (about 0.2 µs each, E5). A cost per row that absorbs the fixed
/// part plans small batches, each paying it again, and the positions took
/// 4 s at 2,000 rows. With the fixed part apart, they keep their 1 s.
#[test]
fn a_fixed_cost_per_batch_does_not_slow_the_positions() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(1960, 40, 20);
    w.batch_us = 20.0;
    // Closing a batch varies around the 6 µs measured live.
    w.close_us = 6.0;
    let r = run_x(&mut s, &mut rec, &mut w, 120.0, 110.0, 165.0, 23.0, 3.0);
    assert!(r.share <= 0.003 * 1.02, "share {}", r.share);
    let pos = tail_mean(&r.samples, 0, 30);
    assert!(pos <= 1.1, "position period {pos}");
    // A close that varies from 3 to 9 µs runs past the budget in at most
    // 1 % of the frames that only swept rows.
    assert!(
        r.row_frames > 0 && r.overrun_frames * 100 <= r.row_frames,
        "{} of {} row frames ran past the budget",
        r.overrun_frames,
        r.row_frames
    );
    let c = s.costs()[Tier::Positions.index()];
    assert!((0.15..0.3).contains(&c), "cost per position {c}");
    // The estimate decays 1 % on each pump, so it sits a little under the
    // true 20 µs.
    assert!(
        (15.0..25.0).contains(&s.batch_us()),
        "batch cost {}",
        s.batch_us()
    );
}

/// LIVE, S10: a 2,000-object spawn brought births at 37 µs each, which
/// ranked first and took every pump for over a minute: positions and the
/// enumeration stalled. Births now take at most half the sampling time while
/// rows are owed, and go before a running enumeration.
#[test]
fn a_birth_burst_leaves_the_positions_and_the_enumeration_their_turn() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(1000, 0, 0);
    w.batch_us = 20.0;
    w.birth_us = Some(37.0);
    run_x(&mut s, &mut rec, &mut w, 40.0, 110.0, 165.0, 23.0, 3.0);
    assert_eq!(s.len(), 1000);
    for i in 1..=1000 {
        w.spawn(5000 + i, object_kind::UNIT, format!("b{i}"), 5.0);
    }
    // The next run starts one frame after the last one began.
    rec.began += Duration::from_nanos(9_090_909);
    // Every birth resolves within one enumeration period plus that
    // enumeration's duration: 60 s at most.
    let r = run_x(&mut s, &mut rec, &mut w, 60.0, 110.0, 165.0, 23.0, 3.0);
    assert!(r.share <= 0.003 * 1.02, "share {}", r.share);
    let worst = r.samples.iter().map(|p| p[0]).fold(0.0f64, f64::max);
    assert!(worst <= 3.0, "positions took {worst:.1} s during the burst");
    let en = r.samples.iter().map(|p| p[3]).fold(0.0f64, f64::max);
    // The enumeration keeps its 60 s target, within half again.
    assert!(en <= 90.0, "the enumeration took {en:.1} s");
    assert_eq!(s.len(), 2000, "every birth resolved");
}

/// A frame whose fixed work is 60 µs still pumps on full credit: the gate's
/// cap counts the fixed work (S10 ruling on the per-batch cost). Fixed work
/// over the allowance on every frame leaves no credit to pump with, which
/// is the `starved` warning's case.
#[test]
fn sixty_us_of_fixed_work_still_pumps_on_full_credit() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(500, 0, 0);
    w.batch_us = 20.0;
    run_x(&mut s, &mut rec, &mut w, 10.0, 110.0, 165.0, 23.0, 3.0);
    s.budget.debt = -CREDIT_CAP_US;
    s.xcall_us = 23.0;
    s.batch_us = 20.0;
    rec.syscall = false;
    let t0 = rec.began + Duration::from_nanos(9_090_909);
    s.last_began = Some(rec.began);
    rec.began = t0;
    let now = t0 + Duration::from_micros(60);
    assert!(s.decide(&rec, now), "slice {} µs", s.slice_us());
}

/// At a tenth of the slice, with the costs measured live (a birth 37 µs, a
/// `coalition.getGroups` 687 µs, the call 23 µs, a batch's fixed part
/// 20 µs), the rates fall in order and subscribed positions keep a rate.
#[cfg(feature = "faults")]
#[test]
fn at_a_tenth_with_live_costs_subscribed_positions_keep_a_rate() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(1960, 40, 20);
    w.batch_us = 20.0;
    w.birth_us = Some(37.0);
    w.enum_step_us = Some(687.0);
    // Closing a batch varies around the 6 µs measured live.
    w.close_us = 6.0;
    s.set_campaign(1);
    for i in 1..=20u64 {
        let o = w.objects.get_mut(&(1000 + i)).unwrap();
        o.name = unit_name(i);
    }
    s.subscribe(1.0, false, &(1..=20).collect::<Vec<_>>());
    run_x(&mut s, &mut rec, &mut w, 120.0, 110.0, 165.0, 23.0, 3.0);
    s.set_scale(0.1).unwrap();
    for i in 1..=50 {
        w.spawn(9000 + i, object_kind::UNIT, format!("c{i}"), 5.0);
    }
    rec.began += Duration::from_nanos(9_090_909);
    let enumerations = s.enum_count;
    let r = run_x(&mut s, &mut rec, &mut w, 900.0, 110.0, 165.0, 23.0, 3.0);
    assert!(r.share <= 0.003 * 1.02, "share {}", r.share);
    assert_eq!(r.forgiven_us, 0.0, "debt forgiven");
    let sub = s.subscribed_period();
    assert!(sub > 0.0 && sub < 10.0, "subscribed period {sub}");
    assert!(s.enum_count > enumerations + 1, "no enumeration completed");
    // Past the change of k, as the live run's reports are.
    rec.began += Duration::from_nanos(9_090_909);
    let r2 = run_x(&mut s, &mut rec, &mut w, 60.0, 110.0, 165.0, 23.0, 3.0);
    // Sampling stays within k·B plus one clock interval of rows, in all but
    // 1 % of the frames that only swept rows, though each close varies. A
    // batch whose fixed part alone passes k·B counts as a lone row instead.
    assert!(
        r2.overrun_frames * 100 <= r2.row_frames.max(1),
        "{} of {} row frames ran past the budget",
        r2.overrun_frames,
        r2.row_frames
    );
    // Strict rank: positions keep a rate, and the lower tiers may get no
    // rows. A tier that gets none shows a period that grows; none reads 0.
    let half = &r.samples[r.samples.len() / 2];
    let end = r.samples.last().copied().unwrap_or_default();
    let pos = end[0];
    assert!(pos > 0.0 && pos < 60.0, "positions period {pos}");
    assert!(pos >= sub, "positions {pos} against subscribed {sub}");
    for (i, name) in [(1, "vitals"), (2, "warehouses")] {
        assert!(end[i] > 0.0, "{name} reads 0");
        assert!(
            end[i] >= pos,
            "{name} {} s against positions {pos} s",
            end[i]
        );
        // Starved, its period grows with the run; served, it is steady.
        assert!(
            end[i] >= half[i] || end[i] < 120.0,
            "{name} {} s fell from {} s",
            end[i],
            half[i]
        );
    }
}

/// Strict rank at k = 1 too (S10 ruling on starvation): a saturating
/// subscription leaves the lower tiers no rows. Their periods grow and never
/// read 0, the mean holds and nothing is forgiven; once the subscription
/// ends, every tier returns to its target period.
#[test]
fn a_saturating_subscription_starves_the_lower_tiers_and_they_recover() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(1960, 40, 20);
    w.batch_us = 7.0;
    w.close_us = 3.0;
    s.set_campaign(1);
    for i in 1..=1960u64 {
        let o = w.objects.get_mut(&(1000 + i)).unwrap();
        o.name = unit_name(i);
    }
    run_x(&mut s, &mut rec, &mut w, 60.0, 110.0, 165.0, 23.0, 3.0);
    let before = rec.periods;
    s.subscribe(0.1, true, &(1..=1960).collect::<Vec<_>>());
    rec.began += Duration::from_nanos(9_090_909);
    let r = run_x(&mut s, &mut rec, &mut w, 120.0, 110.0, 165.0, 23.0, 3.0);
    assert!(r.share <= 0.003 * 1.02, "share {}", r.share);
    assert_eq!(r.forgiven_us, 0.0, "debt forgiven");
    let starved = rec.periods;
    for (i, name) in [(0, "positions"), (1, "vitals")] {
        assert!(
            starved[i] > 2.0 * before[i].max(1.0),
            "{name} {} s did not grow from {} s",
            starved[i],
            before[i]
        );
    }
    s.subscribe(1.0, false, &[]);
    rec.began += Duration::from_nanos(9_090_909);
    let r = run_x(&mut s, &mut rec, &mut w, 120.0, 110.0, 165.0, 23.0, 3.0);
    let pos = tail_mean(&r.samples, 0, 20);
    let vit = tail_mean(&r.samples, 1, 20);
    assert!((0.9..1.3).contains(&pos), "positions recovered to {pos} s");
    assert!((4.5..6.5).contains(&vit), "vitals recovered to {vit} s");
}

/// With the sampling budget at a tenth, warehouses fall first, then
/// vitals, then positions; subscribed positions last; the mean still holds.
#[cfg(feature = "faults")]
#[test]
fn with_a_tenth_of_the_slice_the_rates_fall_in_order() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    s.set_scale(0.1).unwrap();
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(1960, 40, 20);
    // Bind 50 units by name to a campaign, and subscribe them.
    s.set_campaign(1);
    for i in 1..=50u64 {
        let o = w.objects.get_mut(&(1000 + i)).unwrap();
        o.name = unit_name(i);
    }
    // The first frame sees the sidecar's boot and drops the subscriptions
    // of any sidecar before it: subscribe after it.
    run(&mut s, &mut rec, &mut w, 1.0, 110.0, 200.0);
    s.subscribe(1.0, false, &(1..=50).collect::<Vec<_>>());
    let r = run(&mut s, &mut rec, &mut w, 240.0, 110.0, 200.0);
    assert!(r.share <= 0.003, "share {}", r.share);
    let ratio = |tier: usize, target: f64| tail_mean(&r.samples, tier, 60) / target;
    let pos = ratio(0, 1.0);
    let sub = s.subscribed_period();
    assert!(sub > 0.0 && sub < 1.3, "subscribed period {sub}");
    // Positions fell, and the lower tiers fell further: in achieved period,
    // vitals ≥ positions (S10 ruling on the tenth). A tier that got no rows
    // shows a period that grows from when it first owed them, never 0.
    assert!(pos > 1.2, "positions did not fall: {pos}");
    let period = |tier: usize| tail_mean(&r.samples, tier, 60);
    let (pos_p, vit_p) = (period(0), period(1));
    assert!(vit_p > 0.0, "vitals {vit_p} s");
    assert!(
        vit_p > pos_p,
        "vitals {vit_p} s against positions {pos_p} s"
    );
}

/// At scale 1 the faults build plans exactly what a sampler never scaled
/// plans: the same records, byte for byte, on the same clock.
#[cfg(feature = "faults")]
#[test]
fn at_scale_one_the_plan_is_the_release_plan() {
    let records = |set: bool| {
        let mut s = Sampler::new(Rates::default(), 0.07);
        if set {
            s.set_scale(0.25).unwrap();
            s.set_scale(1.0).unwrap();
        }
        let mut rec = Rec::new(0.003, 1e6 / 110.0);
        let mut w = world(500, 10, 5);
        run(&mut s, &mut rec, &mut w, 20.0, 110.0, 200.0);
        rec.records
    };
    let (a, b) = (records(false), records(true));
    assert!(!a.is_empty());
    assert!(a == b, "the plans differ");
    let mut s = Sampler::new(Rates::default(), 0.07);
    assert!(s.set_scale(0.0).is_err() && s.set_scale(1.5).is_err());
}

/// The live case on the Wine server: the cross-state call costs 22 µs and
/// the slice is about 25 µs (LIVE, S10). Frames that do not pump carry
/// their allowance as credit, and a pump comes every few frames; the rates
/// hold and the mean stays under the share.
#[test]
fn a_dear_cross_state_call_pumps_every_few_frames() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(1960, 40, 20);
    let r = run_x(&mut s, &mut rec, &mut w, 120.0, 110.0, 165.0, 22.0, 2.0);
    assert_eq!(s.len(), 2000);
    assert!(r.share <= 0.003 * 1.02, "share {}", r.share);
    let pos = tail_mean(&r.samples, 0, 30);
    let vit = tail_mean(&r.samples, 1, 30);
    assert!((0.9..1.3).contains(&pos), "position period {pos}");
    assert!((4.5..6.5).contains(&vit), "vitals period {vit}");
}

/// The ruled cadence: with A = 27 µs, F = 3 µs, a 23 µs call and a batch's
/// fixed part of 20 µs, the gate is 3 × (23 + 20) = 129 µs, so a pump comes
/// every 4 to 7 frames; the mean stays at or under the share over 10 s, and
/// no frame, its closing and finish included, passes 250 µs.
#[test]
fn a_23_us_call_and_a_20_us_batch_pump_every_4_to_7_frames() {
    // A load that takes every pump's whole budget: positions every 0.2 s
    // and vitals every second for 2,000 rows. A lighter load leaves credit
    // after a pump, and the next one comes sooner.
    let rates = Rates {
        position_s: 0.2,
        vitals_s: 1.0,
        ..Rates::default()
    };
    let mut s = Sampler::new(rates, 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(1960, 40, 20);
    w.batch_us = 20.0;
    // Settle past the first enumeration and births, then measure 10 s.
    run_x(&mut s, &mut rec, &mut w, 30.0, 110.0, 165.0, 23.0, 3.0);
    rec.began += Duration::from_secs(30);
    let r = run_x(&mut s, &mut rec, &mut w, 10.0, 110.0, 165.0, 23.0, 3.0);
    let every = r.frames as f64 / r.pumps.max(1) as f64;
    // By the gate, 3 × (23 + 20) = 129 µs at about 24 µs of allowance a
    // frame: the sixth frame.
    assert!(
        (4.0..=7.0).contains(&every),
        "a pump every {every:.2} frames"
    );
    assert!(r.share <= 0.003, "share {}", r.share);
    assert!(r.longest_us <= 250.0, "a frame of {:.1} µs", r.longest_us);
}

/// Credit stops at its cap however long the agent goes without a pump, as
/// while detached.
#[test]
fn credit_stops_at_its_cap_after_a_long_detach() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let rec = &mut Rec::new(0.003, 1e6 / 110.0);
    let t0 = rec.began;
    for f in 0..110 * 60u64 {
        let t = t0 + Duration::from_micros(9091 * f);
        rec.began = t;
        rec.syscall = false;
        s.end_frame(rec, t + Duration::from_micros(2));
    }
    assert!(
        s.credit_us() <= 150.0 && s.credit_us() > 140.0,
        "credit {}",
        s.credit_us()
    );
    // The next frame's slice holds the plain slice and the credit, under 250.
    let t = t0 + Duration::from_micros(9091 * 110 * 60);
    rec.began = t;
    s.decide(rec, t);
    assert!(
        s.slice_us() <= 250.0 && s.slice_us() > 150.0,
        "slice {}",
        s.slice_us()
    );
}

/// After a frame interval over twice the average the frame spends only its
/// plain slice.
#[test]
fn a_slow_frame_spends_no_credit() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let rec = &mut Rec::new(0.003, 1e6 / 110.0);
    let t0 = rec.began;
    for f in 0..200u64 {
        let t = t0 + Duration::from_micros(9091 * f);
        rec.began = t;
        s.decide(rec, t);
        s.end_frame(rec, t + Duration::from_micros(2));
    }
    assert!(s.credit_us() > 100.0);
    let t = t0 + Duration::from_micros(9091 * 200);
    rec.began = t;
    s.decide(rec, t);
    assert!(s.slice_us() > 100.0, "an ordinary frame spends its credit");
    // A stall: the next frame begins five intervals later.
    let t = t + Duration::from_micros(9091 * 5);
    rec.began = t;
    s.decide(rec, t);
    let plain = 0.003 * 1e6 / 110.0;
    assert!(
        s.slice_us() <= plain + 0.01,
        "slice {} after a stall",
        s.slice_us()
    );
}

/// At k = 0.1 the withheld budget counts as spent: no credit is left after
/// a pump frame beyond one frame's allowance, and the order of the rates
/// holds.
#[cfg(feature = "faults")]
#[test]
fn at_a_tenth_the_withheld_budget_builds_no_credit() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    s.set_scale(0.1).unwrap();
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(1960, 40, 20);
    let r = run_x(&mut s, &mut rec, &mut w, 60.0, 110.0, 165.0, 23.0, 3.0);
    let allowance = 0.003 * 1e6 / 110.0;
    assert!(r.pumps > 0);
    assert!(
        r.credit_after_pump <= allowance,
        "credit {} after a pump",
        r.credit_after_pump
    );
    assert!(r.share <= 0.003, "share {}", r.share);
}

/// Tier periods stay steady when a 200 µs system-call frame comes once a
/// second, and the mean stays at or under the share.
#[test]
fn periods_are_steady_with_a_200_us_frame_each_second() {
    // One enumeration at the start, and none in the window measured.
    let rates = Rates {
        enumeration_s: 1e6,
        ..Rates::default()
    };
    let mut s = Sampler::new(rates, 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(2000, 0, 0);
    let r = run(&mut s, &mut rec, &mut w, 90.0, 110.0, 200.0);
    assert!(r.share <= 0.003, "share {}", r.share);
    let tail: Vec<f64> = r.samples[r.samples.len() - 40..]
        .iter()
        .map(|p| p[0])
        .collect();
    let (lo, hi) = tail
        .iter()
        .fold((f64::MAX, 0.0f64), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
    assert!(
        lo > 0.0 && hi / lo < 1.25,
        "position periods from {lo} to {hi}"
    );
    // No frame after the system-call frame was zeroed by it: the slice
    // stays near its share.
    assert!(
        s.slice_us() > 0.5 * 0.003 * 1e6 / 110.0,
        "slice {}",
        s.slice_us()
    );
}

/// The platform name of unit `i` of campaign 1.
fn unit_name(i: u64) -> String {
    use nanoprobe_transport::names::{Kind, name, tag_of};
    name(Kind::Unit, tag_of(1), i)
}

#[test]
fn one_slow_cross_state_call_does_not_stop_sampling() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(200, 0, 0);
    run(&mut s, &mut rec, &mut w, 5.0, 110.0, 200.0);
    // One pump that begins 5 ms after the decision, as a stalled call would.
    let t = Instant::now() + Duration::from_secs(10);
    rec.began = t;
    rec.syscall = false;
    assert!(s.decide(&rec, t));
    s.begin(&rec, t + Duration::from_millis(5));
    s.end_pump(&mut rec, || t + Duration::from_millis(5));
    s.end_frame(&mut rec, t + Duration::from_millis(5));
    // The 5 ms frame is debt, repaid within about 1.3 s; within 3 s the
    // pump is called again.
    let mut sampled = false;
    for f in 1..330u64 {
        let t = t + Duration::from_micros(9091 * f);
        rec.began = t;
        if s.decide(&rec, t + Duration::from_micros(2)) {
            sampled = true;
            break;
        }
        s.end_frame(&mut rec, t + Duration::from_micros(3));
    }
    assert!(
        sampled,
        "no sampling frame within a second of one slow call"
    );
}

#[test]
fn names_give_entities_only_under_their_campaign() {
    // Campaign 1's tag is `blp`, campaign 7's `hGx` (spec/world.md, "Names").
    assert_eq!(name_entity("np.blp1B", 1, object_kind::UNIT), 73);
    assert_eq!(name_entity("np#blp1B", 1, object_kind::STATIC), 73);
    assert_eq!(name_entity("np!blp2", 1, object_kind::GROUP), 2);
    assert_eq!(name_entity("np.blp1B", 7, object_kind::UNIT), 0);
    assert_eq!(name_entity("np.hGx2", 7, object_kind::UNIT), 2);
    assert_eq!(name_entity("np.BLP2", 1, object_kind::UNIT), 0);
    assert_eq!(name_entity("np!blp2", 1, object_kind::UNIT), 0);
    assert_eq!(name_entity("np.blp2", 1, object_kind::GROUP), 0);
    assert_eq!(name_entity("np.blp2", 1, object_kind::STATIC), 0);
    assert_eq!(name_entity("np.blp02", 1, object_kind::UNIT), 0);
    assert_eq!(name_entity("np.blp0", 1, object_kind::UNIT), 0);
    assert_eq!(name_entity("np.u.1.2", 1, object_kind::UNIT), 0);
    assert_eq!(name_entity("Ground-1-1", 1, object_kind::UNIT), 0);
    assert_eq!(name_entity("np.blp2", 0, object_kind::UNIT), 0);
}

#[test]
fn heading_pitch_and_roll_come_from_the_vectors() {
    let (h, p, r) = euler([0.0, 0.0, 1.0], [0.0, 1.0, 0.0]).unwrap();
    assert!(
        (h - std::f64::consts::FRAC_PI_2).abs() < 1e-9,
        "east is pi/2: {h}"
    );
    assert!(p.abs() < 1e-9 && r.abs() < 1e-9);
    let (_, p, _) = euler([0.0, 1.0, 0.0], [-1.0, 0.0, 0.0]).unwrap();
    assert!((p - std::f64::consts::FRAC_PI_2).abs() < 1e-9);
}

/// One step of the table property test.
#[derive(Clone, Debug)]
enum Op {
    /// DCS adds an object, which sends a birth.
    Spawn { kind: u32 },
    /// A death event about an object, with a category.
    Death { pick: usize, category: Option<u8> },
    /// DCS removes an object with no event.
    Vanish { pick: usize },
    /// A death event about an object the table never had.
    Stranger { category: u8 },
    /// Frames pass.
    Frames { n: u8 },
    /// The sidecar asks for an enumeration.
    Enumerate,
    /// A BIND of an object to an entity.
    Bind { pick: usize, entity: u16 },
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => prop_oneof![Just(object_kind::UNIT), Just(object_kind::STATIC)].prop_map(|kind| Op::Spawn { kind }),
        2 => (any::<usize>(), prop_oneof![Just(None), Just(Some(1u8)), Just(Some(3u8)), Just(Some(5u8)), Just(Some(2u8))])
            .prop_map(|(pick, category)| Op::Death { pick, category }),
        1 => any::<usize>().prop_map(|pick| Op::Vanish { pick }),
        1 => prop_oneof![Just(1u8), Just(5u8)].prop_map(|category| Op::Stranger { category }),
        3 => (1u8..40).prop_map(|n| Op::Frames { n }),
        1 => Just(Op::Enumerate),
        1 => (any::<usize>(), 1u16..500).prop_map(|(pick, entity)| Op::Bind { pick, entity }),
    ]
}

fn pick(w: &World, i: usize) -> Option<u64> {
    let keys: Vec<u64> = w.objects.keys().copied().collect();
    (!keys.is_empty()).then(|| keys[i % keys.len()])
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// The table against a model of DCS: rows come from births and
    /// enumerations, and leave only by an existence check, which a death
    /// event and an enumeration that misses the object ask for. Every
    /// OBJECT_GONE names the binding its row had; a killed object leaves as
    /// DEAD; every ENUM_END counts the OBJECTs of its enumeration; a dead
    /// object never comes back.
    #[test]
    fn the_table_follows_dcs(ops in proptest::collection::vec(op(), 1..60)) {
        let mut s = Sampler::new(Rates::default(), 0.07);
        let mut rec = Rec::new(0.003, 1e6 / 110.0);
        let mut w = World::default();
        let mut next = 1u64;
        let mut dead: HashSet<u64> = HashSet::new();
        let mut bound: HashMap<u64, u64> = HashMap::new();
        let mut ents: HashMap<u64, (u64, u64)> = HashMap::new();
        let mut clock = Clock(rec.began);
        let frame = |s: &mut Sampler, rec: &mut Rec, w: &mut World, clock: &mut Clock| {
            clock.add(9091.0);
            rec.began = clock.0;
            rec.syscall = false;
            clock.add(2.0);
            if s.decide(rec, clock.0) {
                clock.add(5.0);
                pump(s, rec, w, clock);
            }
            s.end_frame(rec, clock.0);
        };
        for op in ops {
            match op {
                Op::Spawn { kind } => {
                    next += 1;
                    w.spawn(next, kind, format!("o{next}"), 1.0);
                }
                Op::Death { pick: i, category } => {
                    if let Some(o) = pick(&w, i) {
                        let n = rec.of(kind::OBJECT_GONE).count();
                        let counts = matches!(category, Some(1) | Some(3));
                        if counts {
                            // DCS removes the dead object before its event.
                            w.objects.remove(&o);
                            w.killed.insert(o);
                            dead.insert(o);
                        }
                        // A death event removes nothing by itself.
                        let r = s.death(&mut rec, Some(o as f64), category.map(f64::from));
                        prop_assert_eq!(r, 0);
                        prop_assert_eq!(rec.of(kind::OBJECT_GONE).count(), n);
                        if let Some(e) = s.entities(o) {
                            ents.insert(o, e);
                        }
                    }
                }
                Op::Vanish { pick: i } => {
                    if let Some(o) = pick(&w, i) {
                        w.objects.remove(&o);
                    }
                }
                Op::Stranger { category } => {
                    let len = s.len();
                    s.death(&mut rec, Some(9e9), Some(f64::from(category)));
                    prop_assert_eq!(s.len(), len);
                }
                Op::Frames { n } => {
                    for _ in 0..n {
                        frame(&mut s, &mut rec, &mut w, &mut clock);
                    }
                }
                Op::Enumerate => s.request_enumeration(),
                Op::Bind { pick: i, entity } => {
                    if let Some(o) = pick(&w, i).filter(|o| s.slot_of(*o).is_some()) {
                        let kind = w.objects[&o].kind;
                        s.bind(kind, &[(u64::from(entity), o)]);
                        bound.insert(o, u64::from(entity));
                        prop_assert_eq!(s.entities(o).map(|e| e.0), Some(u64::from(entity)));
                    }
                }
            }
        }
        // Finish: one enumeration from start to end, with no change in DCS.
        s.request_enumeration();
        for _ in 0..2000 {
            frame(&mut s, &mut rec, &mut w, &mut clock);
            if s.enumeration().is_none() && w.births.is_empty() && rec.of(kind::ENUM_END).count() > 0 {
                let last_end = rec.records.iter().rposition(|(k, _)| *k == kind::ENUM_END).unwrap();
                let last_begin = rec.records.iter().rposition(|(k, _)| *k == kind::ENUM_BEGIN).unwrap();
                if last_end > last_begin && s.objects() == w.objects.keys().copied().collect::<Vec<_>>() {
                    break;
                }
            }
        }
        prop_assert_eq!(s.objects(), w.objects.keys().copied().collect::<Vec<_>>());
        // A killed object that the table held left as DEAD, with the
        // binding it had when its death event came.
        for (k, p) in &rec.records {
            if *k == kind::OBJECT_GONE {
                let g = ObjectGone::decode(p).unwrap();
                if dead.contains(&g.object) {
                    prop_assert_eq!(g.reason, gone::DEAD);
                    if let Some(e) = ents.get(&g.object) {
                        prop_assert_eq!((g.entity, g.group_entity), *e);
                    }
                }
            }
        }
        // Every ENUM_END counts the OBJECTs of its enumeration.
        let mut current: Option<(u64, u32)> = None;
        for (k, p) in &rec.records {
            match *k {
                k if k == kind::ENUM_BEGIN => {
                    current = Some((EnumBegin::decode(p).unwrap().enumeration, 0));
                }
                k if k == kind::OBJECT => {
                    let o = Object::decode(p).unwrap();
                    if let Some((n, c)) = current.as_mut()
                        && o.enumeration == *n
                    {
                        *c += 1;
                    }
                }
                k if k == kind::ENUM_END => {
                    let e = EnumEnd::decode(p).unwrap();
                    let (n, c) = current.take().unwrap();
                    prop_assert_eq!(e.enumeration, n);
                    prop_assert_eq!(e.objects, c);
                }
                _ => {}
            }
        }
    }
}

/// An enumeration writes each known row's `OBJECT` from a payload encoded
/// once and patched with its number: the same bytes a fresh encoding gives,
/// and fresh again after the row's entity changes.
#[test]
fn an_enumeration_patches_each_rows_cached_object() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = World::default();
    w.spawn(1001, object_kind::UNIT, unit_name(5), 0.0);
    let slot = s.add(&mut rec, w.found(1001).unwrap(), false) - 1;
    let expect = |s: &Sampler, n: u64| object_record(s.row(slot).unwrap(), n).encode();
    for n in [3u64, 4] {
        s.enumeration = Some(n);
        assert_eq!(s.seen(&mut rec, 1001), Some(slot + 1));
        let last = rec.of(kind::OBJECT).last().unwrap().clone();
        assert_eq!(last, expect(&s, n));
    }
    // A new campaign gives the row an entity from its name: the cache is
    // encoded again.
    s.set_campaign(1);
    s.enumeration = Some(5);
    s.seen(&mut rec, 1001);
    let last = Object::decode(rec.of(kind::OBJECT).last().unwrap()).unwrap();
    assert_ne!(last.entity, 0);
    assert_eq!(last.enumeration, 5);
    assert_eq!(rec.of(kind::OBJECT).last().unwrap(), &expect(&s, 5));
}

/// At a tenth with the host's sweep and LIVE costs (a sweep's fixed part
/// 15 µs, a row 0.6 µs, the call 23 µs, a pump batch 20 µs): the sweep saves
/// for whole batches, so the positions keep about a tenth of their rows and
/// never stop; over the span the vitals fall at least as far as the
/// positions; both paths stay within their budgets; the mean holds.
#[cfg(feature = "faults")]
#[test]
fn at_a_tenth_the_sweep_saves_for_whole_batches_and_the_order_holds() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(1960, 40, 20);
    w.sweep = Some((15.0, 0.6));
    // As the live scenario: one group in five moves.
    halt_four_in_five(&mut w);
    w.batch_us = 20.0;
    w.birth_us = Some(37.0);
    w.enum_step_us = Some(687.0);
    w.close_us = 6.0;
    s.set_campaign(1);
    for i in 1..=20u64 {
        let o = w.objects.get_mut(&(1000 + i)).unwrap();
        o.name = unit_name(i);
    }
    run_x(&mut s, &mut rec, &mut w, 1.0, 110.0, 165.0, 23.0, 3.0);
    // Subscribed with their attitude: the pump reads them.
    s.subscribe(1.0, true, &(1..=20).collect::<Vec<_>>());
    rec.began += Duration::from_nanos(9_090_909);
    run_x(&mut s, &mut rec, &mut w, 60.0, 110.0, 165.0, 23.0, 3.0);
    rec.began += Duration::from_nanos(9_090_909);
    let full = run_x(&mut s, &mut rec, &mut w, 120.0, 110.0, 165.0, 23.0, 3.0);
    eprintln!(
        "at k = 1: periods {:?}, enumerations {}",
        rec.periods, s.enum_count
    );
    let enumerations = s.enum_count;
    s.set_scale(0.1).unwrap();
    rec.began += Duration::from_nanos(9_090_909);
    let tenth = run_x(&mut s, &mut rec, &mut w, 600.0, 110.0, 165.0, 23.0, 3.0);
    let rate = |r: &Run, t: Tier, secs: f64| r.tier_rows[t.index()] as f64 / secs;
    let pos = (
        rate(&full, Tier::Positions, 120.0),
        rate(&tenth, Tier::Positions, 600.0),
    );
    let sub = (
        rate(&full, Tier::Subscribed, 120.0),
        rate(&tenth, Tier::Subscribed, 600.0),
    );
    let vit = (
        rate(&full, Tier::Vitals, 120.0),
        rate(&tenth, Tier::Vitals, 600.0),
    );
    eprintln!(
        "rows a second, full and tenth: positions {pos:?}, subscribed {sub:?}, vitals {vit:?}; \
         sweeps {} cut {} overruns {}; row frames {} overrun {}; share {} periods {:?}; \
         cost {} row {} batch {}",
        tenth.sweeps,
        tenth.sweep_cut,
        tenth.sweep_overruns,
        tenth.row_frames,
        tenth.overrun_frames,
        tenth.share,
        rec.periods,
        s.tiers[Tier::Positions.index()].cost,
        s.sweep_row_us,
        s.sweep_batch_us,
    );
    eprintln!(
        "enumerations at a tenth: {}, items a second {}, pumps a second {}, maintenance {} µs, lone {}, debt {}",
        s.enum_count - enumerations,
        rate(&tenth, Tier::Enumeration, 600.0),
        tenth.pumps as f64 / 600.0,
        s.maintenance_us,
        s.lone_rows,
        s.debt_us(),
    );
    assert!(tenth.share <= 0.003 * 1.02, "share {}", tenth.share);
    // The scale did something: the spend falls well below the k = 1 spend
    // of the same run, and the positions keep a fraction of their rows.
    eprintln!("share {} at k = 1, {} at k = 0.1", full.share, tenth.share);
    assert!(
        tenth.share < 0.75 * full.share,
        "share {} at k = 0.1, {} at k = 1",
        tenth.share,
        full.share
    );
    assert!(pos.1 < 0.5 * pos.0, "positions {pos:?} rows a second");
    assert_eq!(tenth.forgiven_us, 0.0, "debt forgiven");
    // The positions never stop, and a sweep is a whole batch.
    assert!(tenth.sweeps > 0, "no sweep at a tenth");
    let swept =
        tenth.tier_rows[Tier::Positions.index()] + tenth.tier_rows[Tier::Subscribed.index()];
    let per_sweep = swept as f64 / tenth.sweeps as f64;
    assert!(per_sweep >= 32.0, "{per_sweep} rows a sweep");
    assert!(pos.1 >= 0.04 * pos.0, "positions {pos:?} rows a second");
    // Subscribed positions fall last: they keep nearly all their rows, and
    // at least the positions' ratio.
    assert!(
        sub.1 >= 0.9 * sub.0 && sub.1 / sub.0 >= pos.1 / pos.0,
        "subscribed {sub:?}, positions {pos:?}"
    );
    // Few of the pump's calls plan no row. The ruled bound of under 5 pumps
    // a second is in `at_a_tenth_the_pump_comes_under_5_times_a_second`.
    assert!(
        tenth.empty_pumps * 100 <= tenth.pumps as u64,
        "{} of {} pumps planned no row",
        tenth.empty_pumps,
        tenth.pumps
    );
    // The lower tiers fall first, over the span.
    assert!(
        vit.1 / vit.0 <= pos.1 / pos.0,
        "vitals {vit:?}, positions {pos:?}"
    );
    // Each path stays within its budget, but for the rows between two clock
    // reads.
    assert!(
        tenth.sweep_overruns * 100 <= tenth.sweeps,
        "{} of {} sweeps ran past their budget",
        tenth.sweep_overruns,
        tenth.sweeps
    );
    assert!(
        tenth.overrun_frames * 100 <= tenth.row_frames.max(1),
        "{} of {} row frames ran past the budget",
        tenth.overrun_frames,
        tenth.row_frames
    );
}

/// 01:38 ruling, item 4: at a tenth, with subscribed rows read with their
/// attitude, under 5 pumps a second. With an enumeration running for most of
/// the span at a tenth (a few hundred seconds, an item or so a pump) the pump
/// comes 7 to 8 times a second, about one enumeration row each: the
/// enumeration's efficiency at a tenth, deferred to S11 (01:14 ruling, item
/// 6). Ignored until the coordinator rules.
#[cfg(feature = "faults")]
#[test]
fn at_a_tenth_the_pump_comes_under_5_times_a_second() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(1960, 40, 20);
    w.sweep = Some((15.0, 0.6));
    halt_four_in_five(&mut w);
    w.batch_us = 20.0;
    w.birth_us = Some(37.0);
    w.enum_step_us = Some(687.0);
    w.close_us = 6.0;
    s.set_campaign(1);
    for i in 1..=20u64 {
        let o = w.objects.get_mut(&(1000 + i)).unwrap();
        o.name = unit_name(i);
    }
    run_x(&mut s, &mut rec, &mut w, 1.0, 110.0, 165.0, 23.0, 3.0);
    s.subscribe(1.0, true, &(1..=20).collect::<Vec<_>>());
    rec.began += Duration::from_nanos(9_090_909);
    run_x(&mut s, &mut rec, &mut w, 180.0, 110.0, 165.0, 23.0, 3.0);
    s.set_scale(0.1).unwrap();
    rec.began += Duration::from_nanos(9_090_909);
    let r = run_x(&mut s, &mut rec, &mut w, 200.0, 110.0, 165.0, 23.0, 3.0);
    eprintln!(
        "k = 0.1: {} pumps a second, enumeration period {}, enumerations {}",
        r.pumps as f64 / 200.0,
        s.periods()[3],
        s.enum_count
    );
    assert!(
        r.pumps as f64 / 200.0 < 5.0,
        "{} pumps a second",
        r.pumps as f64 / 200.0
    );
}

/// Whatever a pump batch's fixed part costs, 7 to 20 µs, with and without
/// dear enumeration steps: the estimates of the call and of the batch hold
/// between pumps, so the gate waits for a pump worth its call. Every tier
/// keeps its period, the enumeration its 60 s, and the pump comes a few
/// times a second (LIVE, S10: with estimates that read near 0 the pump came
/// 20 to 30 times a second during an enumeration and took the whole budget).
fn every_tier_holds(cases: &[(Sweep, f64, f64, Option<f64>, bool)]) {
    for &(sweep, batch, call, step, attitude) in cases {
        let mut s = Sampler::new(Rates::default(), 0.07);
        let mut rec = Rec::new(0.003, 1e6 / 110.0);
        let mut w = world(1960, 40, 20);
        w.sweep = Some(sweep);
        halt_four_in_five(&mut w);
        w.batch_us = batch;
        w.enum_step_us = step;
        w.close_us = 6.0;
        if attitude {
            s.set_campaign(1);
            for i in 1..=20u64 {
                let o = w.objects.get_mut(&(1000 + i)).unwrap();
                o.name = unit_name(i);
            }
            run_x(&mut s, &mut rec, &mut w, 1.0, 110.0, 165.0, call, 3.0);
            s.subscribe(1.0, true, &(1..=20).collect::<Vec<_>>());
            rec.began += Duration::from_nanos(9_090_909);
        }
        run_x(&mut s, &mut rec, &mut w, 60.0, 110.0, 165.0, call, 3.0);
        rec.began += Duration::from_nanos(9_090_909);
        let r = run_x(&mut s, &mut rec, &mut w, 180.0, 110.0, 165.0, call, 3.0);
        let case = format!(
            "sweep {sweep:?}, batch {batch}, call {call}, step {step:?}, attitude {attitude}"
        );
        let mut p = rec.periods;
        // A vitals sweep that repays rows after a hold reads under its
        // period, so one reading scatters (4.2 to 5.4 s in one run): the
        // mean of the last minute stands for them.
        p[1] = tail_mean(&r.samples, 1, 60);
        if attitude {
            // The pump reads the subscribed rows in batches of its own, so
            // the positions' single readings scatter too.
            p[0] = tail_mean(&r.samples, 0, 60);
        }
        assert!(
            (0.9..1.2).contains(&p[0]),
            "{case}: position period {}",
            p[0]
        );
        assert!((4.5..6.5).contains(&p[1]), "{case}: vitals period {}", p[1]);
        assert!(
            (58.0..64.0).contains(&p[3]),
            "{case}: enumeration period {}",
            p[3]
        );
        // The reported period grows while one runs: at most the target and
        // the duration.
        let worst = r.samples.iter().map(|p| p[3]).fold(0.0f64, f64::max);
        assert!(worst <= 60.0 + 40.0, "{case}: enumeration period {worst}");
        if attitude {
            // The warehouses are still read: within about twice their
            // period, whatever the pump leaves them.
            assert!(
                p[2] > 0.0 && p[2] <= 2.0 * 60.0,
                "{case}: warehouse period {}",
                p[2]
            );
            // A row's period is the span over the rows read.
            let sub = 20.0 * 180.0 / r.tier_rows[Tier::Subscribed.index()] as f64;
            assert!(
                (0.99..1.3).contains(&sub),
                "{case}: subscribed period {sub}"
            );
        }
        let pumps = r.pumps as f64 / 180.0;
        assert!(pumps < 5.0, "{case}: {pumps} pumps a second");
        assert_eq!(
            r.maintenance_forgiven_us, 0.0,
            "{case}: the balance forgave time"
        );
        assert!(r.share <= 0.003, "{case}: share {}", r.share);
        assert!(
            (0.75 * batch..=1.25 * batch).contains(&s.batch_us),
            "{case}: the batch estimate reads {}",
            s.batch_us
        );
    }
}

type Sweep = (f64, f64);

#[test]
fn every_tier_holds_whatever_a_pump_batch_costs() {
    every_tier_holds(&[
        ((1.5, 0.7), 7.0, 29.0, Some(570.0), false),
        ((15.0, 0.6), 7.0, 23.0, Some(687.0), false),
        ((1.5, 0.7), 20.0, 23.0, Some(687.0), false),
        ((15.0, 0.6), 20.0, 23.0, Some(687.0), false),
        ((15.0, 0.6), 20.0, 23.0, None, false),
        ((15.0, 0.6), 12.0, 23.0, Some(687.0), false),
    ]);
}

/// Twenty rows subscribed with their attitude, read by the pump (01:38
/// ruling, item 4). The ruled bound of under 5 pumps a second does not hold:
/// the pump comes 17 to 24 times a second, each reading about one
/// subscribed row (the share holds). Ignored until the coordinator rules.
#[test]
fn every_tier_holds_whatever_a_pump_batch_costs_with_an_attitude_subscription() {
    every_tier_holds(&[
        ((1.5, 0.7), 7.0, 29.0, Some(570.0), true),
        ((15.0, 0.6), 20.0, 23.0, Some(687.0), true),
    ]);
}

/// An estimate at its 62.5 µs clamp, under a sweep that reserves its
/// savings: three calls then pass the gate's `reach`, no pump comes to correct
/// the estimate, and it decays on each frame that wants a pump until one
/// does. With a pump wanted, by an enumeration asked for or by subscribed
/// rows read with their attitude and no enumeration, and calls of 23 µs, the
/// pump is back within 2 s of the first frame that wanted it, at the whole
/// budget and at a tenth. The same holds for a batch's fixed part read too
/// high, under a full reserve.
#[cfg(feature = "faults")]
#[test]
fn an_estimate_read_too_high_does_not_shut_the_pump() {
    #[derive(Clone, Copy, Debug)]
    enum Want {
        Enumeration,
        Attitude,
    }
    for k in [1.0, 0.1] {
        for (high_call, want) in [
            (true, Want::Enumeration),
            (false, Want::Enumeration),
            (true, Want::Attitude),
            (false, Want::Attitude),
        ] {
            let mut s = Sampler::new(Rates::default(), 0.07);
            let mut rec = Rec::new(0.003, 1e6 / 110.0);
            let mut w = world(500, 20, 5);
            w.sweep = Some((15.0, 0.6));
            halt_four_in_five(&mut w);
            w.batch_us = 20.0;
            w.close_us = 6.0;
            s.set_campaign(1);
            for i in 1..=20u64 {
                let o = w.objects.get_mut(&(1000 + i)).unwrap();
                o.name = unit_name(i);
            }
            run_x(&mut s, &mut rec, &mut w, 1.0, 110.0, 165.0, 23.0, 3.0);
            if matches!(want, Want::Attitude) {
                s.subscribe(1.0, true, &(1..=20).collect::<Vec<_>>());
            }
            run_x(&mut s, &mut rec, &mut w, 60.0, 110.0, 165.0, 23.0, 3.0);
            s.set_scale(k).unwrap();
            if high_call {
                s.xcall_us = SLICE_CAP_US / 4.0;
            } else {
                s.batch_us = SLICE_CAP_US / 4.0;
                // A full reserve: the sweep holds all it may.
                s.sweep_fund = 1e4;
            }
            rec.began += Duration::from_nanos(9_090_909);
            match want {
                Want::Enumeration => s.request_enumeration(),
                Want::Attitude => {
                    assert!(
                        s.enumeration.is_none() && !s.enum_due,
                        "an enumeration is under way"
                    );
                    // The first frame that wants the pump finds the rows
                    // owed within a second.
                }
            }
            let r = run_x(&mut s, &mut rec, &mut w, 4.0, 110.0, 165.0, 23.0, 3.0);
            let case = format!("k = {k}, high call {high_call}, {want:?}");
            let (Some(worth), Some(first)) = (r.first_worth, r.first_pump) else {
                panic!(
                    "{case}: worth {:?}, pump {:?}; call {} µs, batch {} µs",
                    r.first_worth, r.first_pump, s.xcall_us, s.batch_us
                );
            };
            assert!(
                first - worth <= 2.0,
                "{case}: the first pump came {:.2} s after the first frame that wanted one; \
                 call {} µs, batch {} µs",
                first - worth,
                s.xcall_us,
                s.batch_us
            );
        }
    }
}

/// `x` decays at most once a frame: the guard on the gate and the decay on
/// a pump's start count as one.
#[test]
fn the_call_estimate_decays_at_most_once_a_frame() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let t = rec.began;
    rec.syscall = false;
    s.xcall_us = 60.0;
    s.slice(&rec, t);
    // Three calls pass what a frame can reach: the gate refuses and decays.
    assert!(!s.gate(&rec, t));
    assert!((s.xcall_us - 59.4).abs() < 1e-9, "{}", s.xcall_us);
    // A second look at the gate in the same frame decays nothing.
    s.gate(&rec, t);
    assert!((s.xcall_us - 59.4).abs() < 1e-9, "{}", s.xcall_us);
    // A pump starting in the frame, a call of 60 µs: no second decay.
    s.begin(&rec, t + Duration::from_micros(60));
    let blended = 59.4 * 0.9 + 60.0 * 0.1;
    assert!((s.xcall_us - blended).abs() < 1e-9, "{}", s.xcall_us);
    // The next frame decays once more.
    let t2 = t + Duration::from_micros(9091);
    rec.began = t2;
    s.slice(&rec, t2);
    s.gate(&rec, t2);
    assert!((s.xcall_us - blended * 0.99).abs() < 1e-9, "{}", s.xcall_us);
}

/// Under a sweep that reserves its savings, a call's estimate that was
/// driven to the clamp reads the true 23 µs again within 10 s: the floor of
/// three calls does not hold it up.
#[test]
fn the_call_estimate_returns_to_the_true_cost_under_a_reserving_sweep() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(1960, 40, 20);
    w.sweep = Some((15.0, 0.6));
    halt_four_in_five(&mut w);
    w.batch_us = 20.0;
    w.close_us = 6.0;
    run_x(&mut s, &mut rec, &mut w, 60.0, 110.0, 165.0, 23.0, 3.0);
    s.xcall_us = SLICE_CAP_US / 4.0;
    rec.began += Duration::from_nanos(9_090_909);
    let r = run_x(&mut s, &mut rec, &mut w, 10.0, 110.0, 165.0, 23.0, 3.0);
    assert!(r.pumps > 0);
    assert!(
        (0.75 * 23.0..=1.25 * 23.0).contains(&s.xcall_us),
        "the call estimate reads {} µs after 10 s",
        s.xcall_us
    );
}

/// LIVE, S10, the storm case: a batch's fixed part of 20 µs, a call of 23 µs
/// and `coalition.getGroups` steps of 687 µs. Every tier holds its target,
/// the enumeration runs at 60 s plus its duration at most, the pump comes
/// under about 5 times a second, and the estimate of the fixed part reads
/// within 25 % of the true 20 µs. Births go before the enumeration, so the
/// 2,000 births of the fill resolve at 37 µs each before the first
/// enumeration reads on: that one lasts about 106 s, and the reported period
/// holds it until two more have run. The measure starts after them.
#[test]
fn the_live_cost_storm_case_holds_every_tier_at_k_1() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(1960, 40, 20);
    w.sweep = Some((15.0, 0.6));
    halt_four_in_five(&mut w);
    w.batch_us = 20.0;
    w.enum_step_us = Some(687.0);
    w.birth_us = Some(37.0);
    w.close_us = 6.0;
    run_x(&mut s, &mut rec, &mut w, 240.0, 110.0, 165.0, 23.0, 3.0);
    assert!(w.births.is_empty(), "the fill did not resolve");
    rec.began += Duration::from_nanos(9_090_909);
    let r = run_x(&mut s, &mut rec, &mut w, 180.0, 110.0, 165.0, 23.0, 3.0);
    let p = rec.periods;
    assert!((0.9..1.2).contains(&p[0]), "positions {}", p[0]);
    assert!((4.5..6.5).contains(&p[1]), "vitals {}", p[1]);
    let worst = r.samples.iter().map(|p| p[3]).fold(0.0f64, f64::max);
    assert!(worst <= 60.0 + 40.0, "enumeration period {worst}");
    assert!(r.share <= 0.003, "share {}", r.share);
    assert!(r.pumps as f64 / 180.0 < 5.0, "{} pumps", r.pumps);
    assert!((15.0..=25.0).contains(&s.batch_us), "batch {}", s.batch_us);
    assert_eq!(r.forgiven_us, 0.0);
    assert_eq!(r.maintenance_forgiven_us, 0.0, "the balance forgave time");
}

/// At 2,000 rows the slow sweep of life queues an existence check for each
/// row it reads, about 33 a second; at one pump a second or so the queue
/// stays bounded.
#[test]
fn the_check_queue_stays_bounded_at_2000_rows() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(1960, 40, 20);
    w.sweep = Some((1.5, 0.7));
    w.batch_us = 7.0;
    w.close_us = 3.0;
    halt_four_in_five(&mut w);
    let r = run_x(&mut s, &mut rec, &mut w, 90.0, 110.0, 165.0, 29.0, 2.2);
    let peak = |a: &[usize]| a.iter().copied().max().unwrap_or(0);
    let (first, last) = (peak(&r.checks[20..55]), peak(&r.checks[55..]));
    eprintln!(
        "check queue: {first} then {last}; {} pumps a second",
        r.pumps as f64 / 90.0
    );
    // The queue settles where the waiting checks are worth a call: about
    // three calls' worth of vitals rows.
    assert!(
        last * 10 <= first * 11 + 50,
        "the queue grew: {first} then {last}"
    );
    assert!(last <= 500, "{last} checks waiting");
}

/// The vitals band at k = 1 (quorum 2 on maintenance with no row owed,
/// 2026-11-15): the period is judged as a rate, the target period × the
/// rows due at it / the rows the vitals cursor read over the window
/// (`due_vitals` and `swept_vitals`; event-marked reads are in neither). The readings of the
/// reported period are printed; while an enumeration runs a vitals pass can
/// wait for it and a reading shows the wait (11 to 14 s in the host runs),
/// so their maximum is bounded at `VITALS_READING_MAX_S` and a stall that
/// grows still fails. The bound is three vitals periods: above the waits an
/// enumeration causes, below what a pass that waits for two causes.
const VITALS_READING_MAX_S: f64 = 15.0;

/// The vitals period as a rate over a window, and its readings' mean,
/// median and maximum, printed with `what`; asserts the band and the
/// readings' maximum.
fn assert_vitals_band(what: &str, due: f64, read: u64, readings: &mut [f64]) -> f64 {
    assert_vitals_band_within(what, due, read, readings, VITALS_READING_MAX_S)
}

/// [`assert_vitals_band`] with the readings' maximum bounded at `max_s`.
fn assert_vitals_band_within(
    what: &str,
    due: f64,
    read: u64,
    readings: &mut [f64],
    max_s: f64,
) -> f64 {
    let rate = Rates::default().vitals_s * due / read.max(1) as f64;
    readings.sort_by(f64::total_cmp);
    let n = readings.len();
    let mean = readings.iter().sum::<f64>() / n as f64;
    let median = if n % 2 == 1 {
        readings[n / 2]
    } else {
        (readings[n / 2 - 1] + readings[n / 2]) / 2.0
    };
    let max = readings[n - 1];
    eprintln!(
        "{what}: vitals {rate:.2} s as a rate ({read} rows of {due:.0} due); \
         readings mean {mean:.2} s, median {median:.2} s, maximum {max:.2} s"
    );
    assert!(
        (4.5..=6.5).contains(&rate),
        "{what}: vitals {rate} s as a rate"
    );
    assert!(max <= max_s, "{what}: a vitals reading of {max} s");
    rate
}

/// The start offsets the band tests run at: where the pump's batches and the
/// enumeration fall moves with them (the Fable analysis, 2026-11-15).
const BAND_OFFSETS_S: [f64; 4] = [0.0, 0.37, 1.91, 3.53];

/// 01:38 ruling, item 4: at k = 1 with twenty rows subscribed with their
/// attitude, every tier holds its target, the pump comes under 5 times a
/// second, and the mean holds.
#[test]
fn at_full_scale_subscribed_attitude_rows_keep_their_period() {
    attitude_at(BAND_OFFSETS_S[0]);
}

/// The attitude case at the other start offsets.
#[test]
fn at_full_scale_subscribed_attitude_rows_keep_their_period_at_offsets() {
    for offset in &BAND_OFFSETS_S[1..] {
        attitude_at(*offset);
    }
}

fn attitude_at(offset: f64) {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(1960, 40, 20);
    w.sweep = Some((15.0, 0.6));
    halt_four_in_five(&mut w);
    w.batch_us = 20.0;
    w.enum_step_us = Some(687.0);
    w.close_us = 6.0;
    s.set_campaign(1);
    for i in 1..=20u64 {
        let o = w.objects.get_mut(&(1000 + i)).unwrap();
        o.name = unit_name(i);
    }
    run_x(&mut s, &mut rec, &mut w, 1.0, 110.0, 165.0, 23.0, 3.0);
    s.subscribe(1.0, true, &(1..=20).collect::<Vec<_>>());
    rec.began += Duration::from_nanos(9_090_909);
    run_x(
        &mut s,
        &mut rec,
        &mut w,
        60.0 + offset,
        110.0,
        165.0,
        23.0,
        3.0,
    );
    rec.began += Duration::from_nanos(9_090_909);
    // Read each 5 s over two minutes: the positions readings are averaged;
    // the vitals band is judged as a rate over the two minutes, and its
    // readings are printed with their maximum bounded (`assert_vitals_band`).
    let (mut pumps, mut empty, mut share) = (0, 0, 0.0f64);
    let (mut sub_rows, mut pos) = (0u64, 0.0);
    let mut readings = Vec::new();
    let (due, swept) = (s.vitals_due, s.vitals_swept);
    for _ in 0..24 {
        let r = run_x(&mut s, &mut rec, &mut w, 5.0, 110.0, 165.0, 23.0, 3.0);
        rec.began += Duration::from_nanos(9_090_909);
        pumps += r.pumps;
        empty += r.empty_pumps;
        share += r.share / 24.0;
        sub_rows += r.tier_rows[Tier::Subscribed.index()];
        pos += rec.periods[0] / 24.0;
        readings.push(rec.periods[1]);
    }
    let what = format!("attitude, offset {offset} s");
    // A row's period is the span over the rows read: the pump's partial
    // batches make the reported sweep period scatter below it.
    let sub = 20.0 * 120.0 / sub_rows as f64;
    assert!(
        (0.99..=1.2).contains(&sub),
        "{what}: subscribed period {sub}"
    );
    assert!((0.9..=1.2).contains(&pos), "{what}: positions {pos}");
    assert_vitals_band(
        &what,
        s.vitals_due - due,
        s.vitals_swept - swept,
        &mut readings,
    );
    assert!(share <= 0.003, "{what}: share {share}");
    eprintln!("{what}: {:.2} pumps a second", pumps as f64 / 120.0);
    assert!(
        pumps as f64 / 120.0 < 5.0,
        "{what}: {} pumps a second; empty {empty}",
        pumps as f64 / 120.0
    );
    // No subscribed row waits more than 1.2 s and a pump's wait (1 s) for a
    // read: seen in every window of 2 s.
    let mut last = [0usize; 20];
    for chunk in 1..=60usize {
        rec.records.clear();
        run_x(&mut s, &mut rec, &mut w, 0.5, 110.0, 165.0, 23.0, 3.0);
        rec.began += Duration::from_nanos(9_090_909);
        for o in positions_read(&rec) {
            if (1001..=1020).contains(&o) {
                last[(o - 1001) as usize] = chunk;
            }
        }
        if chunk > 8 {
            for (i, l) in last.iter().enumerate() {
                assert!(
                    chunk - l <= 4,
                    "subscribed row {i} unread for {} s",
                    (chunk - l) as f64 / 2.0
                );
            }
        }
    }
}

/// A table of `units` rows added by hand, with the host's sweep on and no
/// births waiting.
fn table(units: u64) -> (Sampler, Rec, World) {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(units, 0, 0);
    for id in w.objects.keys().copied().collect::<Vec<_>>() {
        s.add(&mut rec, w.found(id).unwrap(), false);
    }
    w.births.clear();
    // No row waits for its first life read, and no enumeration is due.
    s.life_marks.clear();
    for row in s.rows.iter_mut().flatten() {
        row.life_marked = false;
        row.flight_marked = false;
    }
    s.enum_due = false;
    s.enum_last_begin = Some(rec.began);
    s.hellos_seen = rec.hellos();
    s.set_direct(true);
    (s, rec, w)
}

/// One pump at `t`, as a frame that sampled.
fn one_pump(s: &mut Sampler, rec: &mut Rec, w: &mut World, t: Instant) {
    rec.began = t;
    rec.syscall = false;
    s.slice(rec, t);
    pump(s, rec, w, &mut Clock(t));
}

fn objects_of<T>(rec: &Rec, k: u64, f: impl Fn(&[u8]) -> Option<Vec<u64>>) -> Vec<u64> {
    let _ = std::marker::PhantomData::<T>;
    rec.of(k).filter_map(|p| f(p)).flatten().collect()
}

fn vitals_read(rec: &Rec) -> Vec<u64> {
    objects_of::<Vitals>(rec, kind::VITALS, |p| {
        Vitals::decode(p).ok().map(|v| v.object)
    })
}

/// The objects whose `inAir` a `VITALS` record carries, with what it gave.
fn flight_read(rec: &Rec) -> Vec<(u64, bool)> {
    rec.of(kind::VITALS)
        .filter_map(|p| Vitals::decode(p).ok())
        .flat_map(|v| {
            (0..v.object.len())
                .filter_map(|i| v.air(i).map(|a| (v.object[i], a)))
                .collect::<Vec<_>>()
        })
        .collect()
}

fn positions_read(rec: &Rec) -> Vec<u64> {
    objects_of::<Positions>(rec, kind::POSITIONS, |p| {
        Positions::decode(p).ok().map(|v| v.object)
    })
}

/// One sweep at `t` with `credit` positions owed and the last sweep `age_s`
/// old: how many rows it read.
fn sweep_once(credit: f64, age_s: f64) -> usize {
    let (mut s, mut rec, w) = table(500);
    let t = rec.began + Duration::from_secs(10);
    rec.began = t;
    rec.syscall = false;
    s.accrue(t);
    s.tiers[Tier::Positions.index()].credit = credit;
    s.tiers[Tier::Vitals.index()].credit = 0.0;
    s.last_sweep = Some(t - Duration::from_secs_f64(age_s));
    s.sweep_fund = 1e4;
    s.budget.debt = -CREDIT_CAP_US;
    s.slice(&rec, t);
    s.tiers[Tier::Positions.index()].credit = credit;
    let reads = std::cell::Cell::new(0usize);
    let objects = &w.objects;
    s.sweep(
        &mut rec,
        t,
        &mut |o| {
            reads.set(reads.get() + 1);
            Ok(objects.get(&o).map(|o| o.pos))
        },
        || t,
    );
    reads.get()
}

/// The sweep waits until it can read `SWEEP_MIN` rows, or every row owed
/// when the last sweep is `SWEEP_LATE` of a period old.
#[test]
fn the_sweep_waits_for_a_batch_unless_the_last_one_is_late() {
    // Ten rows owed, the last sweep 50 ms old (under SWEEP_LATE of 1 s).
    assert_eq!(sweep_once(10.0, 0.05), 0);
    // The same, the last sweep 200 ms old: every row owed.
    assert_eq!(sweep_once(10.0, 0.2), 10);
    // A batch of SWEEP_MIN or more goes at once.
    assert_eq!(sweep_once(SWEEP_MIN as f64 + 36.0, 0.05), SWEEP_MIN + 36);
    assert_eq!(sweep_once(SWEEP_MIN as f64, 0.05), SWEEP_MIN);
    assert_eq!(sweep_once(SWEEP_MIN as f64 - 1.0, 0.05), 0);
}

/// A unit unmoved for `IDLE_AFTER` reads is read once in `IDLE_EVERY`
/// sweeps, and the first read that finds it moved returns it to every
/// sweep; each sweep reads an even fifth of the idle rows.
#[test]
fn an_unmoved_unit_backs_off_and_a_moving_one_returns() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 100.0);
    let mut w = world(200, 0, 0);
    w.sweep = Some((1.5, 0.7));
    for o in w.objects.values_mut() {
        o.speed = 0.0;
    }
    run_x(&mut s, &mut rec, &mut w, 20.0, 100.0, 185.0, 29.0, 2.2);
    assert_eq!(s.idle_units, 200, "units not read less often");
    // Each sweep reads an even fifth.
    for pass in 0..IDLE_EVERY {
        s.passes[0] = pass;
        let n = (0..s.rows.len())
            .filter(|p| s.readable(Tier::Positions, *p).is_some())
            .count();
        assert_eq!(n, 200 / IDLE_EVERY as usize, "pass {pass}");
    }
    // Over 50 s each unit is read about once in five seconds.
    rec.records.clear();
    run_x(&mut s, &mut rec, &mut w, 50.0, 100.0, 185.0, 29.0, 2.2);
    let reads = positions_read(&rec)
        .into_iter()
        .filter(|o| *o > 1000 && *o <= 1200)
        .count() as f64;
    let per_unit = reads / 200.0 / 50.0;
    assert!(
        (0.15..0.26).contains(&per_unit),
        "each idle unit read {per_unit} times a second"
    );
    // One unit moves: it is read every sweep again within one idle round.
    w.objects.get_mut(&1100).unwrap().speed = 5.0;
    rec.records.clear();
    run_x(&mut s, &mut rec, &mut w, 10.0, 100.0, 185.0, 29.0, 2.2);
    let reads = positions_read(&rec).iter().filter(|o| **o == 1100).count();
    assert!(reads >= 5, "the moving unit was read {reads} times in 10 s");
    assert_eq!(s.idle_units, 199);
}

/// While the host's sweep is behind, the pump reads no tier below the
/// positions (strict rank); with the positions served it does.
#[test]
fn the_pump_reads_no_lower_tier_while_the_sweep_is_behind() {
    for behind in [true, false] {
        let (mut s, mut rec, mut w) = table(500);
        let t = rec.began + Duration::from_secs(10);
        rec.began = t;
        s.accrue(t);
        s.tiers[Tier::Vitals.index()].cost = 0.2;
        s.tiers[Tier::Vitals.index()].credit = 50.0;
        s.tiers[Tier::Positions.index()].credit = if behind { 500.0 } else { 0.0 };
        assert_eq!(s.behind(), behind);
        assert_eq!(s.pump_worth(t), !behind || false, "pump_worth");
        s.budget.debt = -CREDIT_CAP_US;
        one_pump(&mut s, &mut rec, &mut w, t);
        assert_eq!(
            !vitals_read(&rec).is_empty(),
            !behind,
            "behind {behind}: vitals read {:?}",
            vitals_read(&rec).len()
        );
    }
}

/// A HIT names a row's life: it is read on the next pump, and a row read
/// again within `LIFE_AGAIN_S` waits.
#[test]
fn marks_read_the_named_row_and_not_again_within_their_wait() {
    let (mut s, mut rec, mut w) = table(100);
    // The positions are not owed here: the sweep that would read them does
    // not run between these pumps.
    s.set_rates(Rates {
        position_s: 1e6,
        ..s.rates()
    });
    let t0 = rec.began + Duration::from_secs(10);
    s.budget.debt = -CREDIT_CAP_US;
    s.mark(Some(1005.0));
    one_pump(&mut s, &mut rec, &mut w, t0);
    assert_eq!(vitals_read(&rec), vec![1005]);
    rec.records.clear();
    // Hit again 0.5 s later: too soon.
    s.mark(Some(1005.0));
    one_pump(&mut s, &mut rec, &mut w, t0 + Duration::from_millis(500));
    assert!(!vitals_read(&rec).contains(&1005), "read again at 0.5 s");
    one_pump(&mut s, &mut rec, &mut w, t0 + Duration::from_millis(1200));
    assert!(vitals_read(&rec).contains(&1005), "not read at 1.2 s");
    // An object the table lacks is ignored.
    s.mark(Some(5.0));
    s.mark(Some(f64::NAN));
    assert!(s.life_marks.is_empty());
}

/// A takeoff, landing or runway event asks for one read of a unit's
/// `inAir` with its life, under the hit's wait; a hit alone reads no flight
/// state, a static never does, and a new unit row reads it with its first
/// life (spec/sampling.md, "Tiers").
#[test]
fn a_flight_mark_reads_in_air_once_with_the_life() {
    let (mut s, mut rec, mut w) = table(100);
    s.set_rates(Rates {
        position_s: 1e6,
        ..s.rates()
    });
    let t0 = rec.began + Duration::from_secs(10);
    s.budget.debt = -CREDIT_CAP_US;
    s.mark_flight(Some(1005.0));
    one_pump(&mut s, &mut rec, &mut w, t0);
    assert_eq!(flight_read(&rec), vec![(1005, true)]);
    rec.records.clear();
    // A second takeoff 0.5 s later waits for the hit's wait.
    s.mark_flight(Some(1005.0));
    one_pump(&mut s, &mut rec, &mut w, t0 + Duration::from_millis(500));
    assert!(flight_read(&rec).is_empty(), "read again at 0.5 s");
    one_pump(&mut s, &mut rec, &mut w, t0 + Duration::from_millis(1200));
    assert_eq!(flight_read(&rec), vec![(1005, true)]);
    rec.records.clear();
    // A hit reads the life and not the flight state.
    s.mark(Some(1006.0));
    one_pump(&mut s, &mut rec, &mut w, t0 + Duration::from_millis(2500));
    assert!(vitals_read(&rec).contains(&1006));
    assert!(flight_read(&rec).is_empty());
    rec.records.clear();
    // A static is ignored; an object the table lacks too.
    let (mut s2, _, _) = {
        let mut s2 = Sampler::new(Rates::default(), 0.07);
        let mut rec2 = Rec::new(0.003, 1e6 / 110.0);
        let w2 = world(0, 1, 0);
        for id in w2.objects.keys().copied().collect::<Vec<_>>() {
            s2.add(&mut rec2, w2.found(id).unwrap(), false);
        }
        (s2, rec2, w2)
    };
    let slot = s2.slot_of(100_001).unwrap();
    assert!(!s2.wants_flight(slot), "a static's first read");
    s2.mark_flight(Some(100_001.0));
    assert!(!s2.wants_flight(slot));
    s.mark_flight(Some(5.0));
    // A unit added now reads it with its first life.
    w.spawn(9001, object_kind::UNIT, "late".into(), 5.0);
    s.add(&mut rec, w.found(9001).unwrap(), false);
    one_pump(&mut s, &mut rec, &mut w, t0 + Duration::from_millis(4000));
    assert_eq!(flight_read(&rec), vec![(9001, true)]);
}

/// A vitals batch is planned for `slot` alone and closed by hand: the
/// shim's one read, then the write.
fn one_vitals_batch(s: &mut Sampler, rec: &mut Rec, slot: u32, air: Option<bool>, t: Instant) {
    s.batch.tier = Some(Tier::Vitals);
    s.batch.slots = vec![slot];
    s.batch.versions = vec![s.row(slot).unwrap().version];
    s.batch.done = 0;
    s.vitals(slot, Some(3.0), air, || t);
    s.write_batch(rec, Tier::Vitals);
}

/// Two vitals batches in one pump: the second record's flags are its own
/// rows' and nothing the first batch read.
#[test]
fn a_second_vitals_batch_in_a_pump_carries_only_its_own_flags() {
    let (mut s, mut rec, _w) = table(100);
    let t = rec.began + Duration::from_secs(10);
    let (a, b) = (s.slot_of(1005).unwrap(), s.slot_of(1006).unwrap());
    one_vitals_batch(&mut s, &mut rec, a, Some(true), t);
    one_vitals_batch(&mut s, &mut rec, b, None, t);
    one_vitals_batch(&mut s, &mut rec, a, Some(false), t);
    let records: Vec<Vitals> = rec
        .of(kind::VITALS)
        .map(|p| Vitals::decode(p).unwrap())
        .collect();
    assert_eq!(records.len(), 3);
    assert_eq!(records[0].object, vec![1005]);
    assert_eq!(records[0].air(0), Some(true));
    assert_eq!(records[1].object, vec![1006]);
    assert_eq!(records[1].air(0), None, "the first batch's flags carried");
    assert_eq!(records[2].air(0), Some(false));
    assert!(s.batch.vitals.flags.is_empty());
}

/// A flight read in a vitals batch cut early for a row the sidecar does not
/// hold is still wanted: the row is marked again and a later pump sends it.
#[test]
fn a_flight_read_cut_early_is_marked_again_and_sent_on_a_later_pump() {
    let (mut s, mut rec, mut w) = table(100);
    s.set_rates(Rates {
        position_s: 1e6,
        ..s.rates()
    });
    let slot = s.slot_of(1005).unwrap();
    let t0 = rec.began + Duration::from_secs(10);
    // The sidecar is counted as not holding the row: its last `OBJECT` is
    // not past the `HELLO` count the batch is judged by.
    let from = s.known_from(&rec);
    s.rows[slot as usize].as_mut().unwrap().sent = from;
    s.budget.debt = -CREDIT_CAP_US;
    s.mark_flight(Some(1005.0));
    one_pump(&mut s, &mut rec, &mut w, t0);
    assert!(
        !vitals_read(&rec).contains(&1005),
        "the early row was written"
    );
    assert!(flight_read(&rec).is_empty());
    assert!(
        s.wants_flight(slot),
        "the cut flight read was dropped, not marked again"
    );
    // The sidecar holds the row now: a later pump sends the read.
    s.rows[slot as usize].as_mut().unwrap().sent = from + 1;
    for i in 1..=40 {
        one_pump(&mut s, &mut rec, &mut w, t0 + Duration::from_secs(i * 5));
    }
    let reads: Vec<_> = flight_read(&rec)
        .into_iter()
        .filter(|(o, _)| *o == 1005)
        .collect();
    assert_eq!(reads, vec![(1005, true)]);
    assert!(!s.wants_flight(slot));
}

/// A unit's first `OBJECT` after a `HELLO` marks it for a flight read, and
/// the next pump reads it once.
#[test]
fn a_hello_marks_every_unit_for_one_flight_read() {
    let (mut s, mut rec, mut w) = table(100);
    s.set_rates(Rates {
        position_s: 1e6,
        ..s.rates()
    });
    let slot = s.slot_of(1005).unwrap();
    assert!(!s.wants_flight(slot), "the table starts with no mark");
    // A new sidecar attaches; its `HELLO` makes the row's next `OBJECT`
    // fresh.
    rec.attach(rec.boot + 1);
    rec.flush();
    let t0 = rec.began + Duration::from_secs(10);
    s.budget.debt = -CREDIT_CAP_US;
    s.enumeration = None;
    s.enum_due = true;
    for i in 0..3 {
        one_pump(&mut s, &mut rec, &mut w, t0 + Duration::from_secs(i * 3));
    }
    let reads: Vec<_> = flight_read(&rec)
        .into_iter()
        .filter(|(o, _)| *o == 1005)
        .collect();
    assert_eq!(reads, vec![(1005, true)], "one flight read after the HELLO");
}

/// A row a getter raised on is left out of every tier until an enumeration
/// settles it.
#[test]
fn a_suspect_row_is_read_by_no_tier_until_an_enumeration_finds_it() {
    let (mut s, mut rec, _w) = table(20);
    let slot = s.slot_of(1005).unwrap();
    s.suspect(slot);
    for tier in [Tier::Positions, Tier::Vitals] {
        assert!(s.readable(tier, slot as usize).is_none(), "{tier:?}");
    }
    assert!(s.readable(Tier::Positions, slot as usize + 1).is_some());
    s.accrue(rec.began);
    assert_eq!((s.suspect_rows, s.suspect_units), (1, 1));
    s.enumeration = Some(1);
    s.seen(&mut rec, 1005);
    s.accrue(rec.began);
    assert_eq!(s.suspect_rows, 0);
    assert!(s.readable(Tier::Positions, slot as usize).is_some());
}

/// The sweep with a getter that raises on its fifth row: the four before it
/// are written, the fifth is suspect and the sweep ends; nothing stays
/// batched, and a later sweep never calls the getter on the suspect row.
#[test]
fn a_getter_that_raises_mid_sweep_leaves_the_sampler_whole() {
    let (mut s, mut rec, w) = table(200);
    let t = rec.began + Duration::from_secs(10);
    rec.began = t;
    rec.syscall = false;
    s.accrue(t);
    s.sweep_fund = 1e4;
    s.budget.debt = -CREDIT_CAP_US;
    s.slice(&rec, t);
    s.tiers[Tier::Positions.index()].credit = 200.0;
    let calls = std::cell::RefCell::new(Vec::new());
    let objects = &w.objects;
    s.sweep(
        &mut rec,
        t,
        &mut |o| {
            calls.borrow_mut().push(o);
            if calls.borrow().len() == 5 {
                Err(())
            } else {
                Ok(objects.get(&o).map(|o| o.pos))
            }
        },
        || t,
    );
    let calls1 = calls.borrow().clone();
    assert_eq!(calls1.len(), 5);
    assert_eq!(positions_read(&rec), calls1[..4].to_vec());
    assert!(s.batch.positions.object.is_empty() && s.batch.tier.is_none());
    let bad = calls1[4];
    let slot = s.slot_of(bad).unwrap();
    assert!(s.row(slot).unwrap().suspect);
    assert!(s.checks_waiting() >= 1, "no existence check queued");
    // The next sweep reads the others, and not the suspect row.
    calls.borrow_mut().clear();
    let t2 = t + Duration::from_micros(9091);
    rec.began = t2;
    s.budget.debt = -CREDIT_CAP_US;
    s.slice(&rec, t2);
    s.tiers[Tier::Positions.index()].credit = 200.0;
    s.sweep_fund = 1e4;
    s.sweep(
        &mut rec,
        t2,
        &mut |o| {
            calls.borrow_mut().push(o);
            Ok(objects.get(&o).map(|o| o.pos))
        },
        || t2,
    );
    assert!(!calls.borrow().is_empty(), "the sweep read nothing");
    assert!(!calls.borrow().contains(&bad), "the suspect row was read");
}

/// One rule for the maintenance share: half of each frame's allowance, three
/// quarters while the enumeration is overdue; the sweep saves the rest while
/// births or the enumeration wait.
#[test]
fn the_sweep_saves_what_maintenance_leaves() {
    let fund_after = |births: usize, overdue: bool| {
        let (mut s, mut rec, _w) = table(500);
        let t = rec.began + Duration::from_secs(10);
        rec.began = t;
        rec.syscall = false;
        s.accrue(t);
        s.births = births;
        if overdue {
            s.enumeration = Some(1);
            s.enum_last_begin = Some(t - Duration::from_secs(61));
        }
        s.slice(&rec, t);
        s.tiers[Tier::Positions.index()].credit = 500.0;
        s.sweep_fund = 0.0;
        let share = s.maintenance_share(t);
        // Too few rows for a batch: the sweep waits, with its savings.
        s.last_sweep = Some(t);
        s.sweep(&mut rec, t, &mut |_| Ok(Some([1.0, 0.0, 0.0])), || t);
        (s.sweep_fund, share, s.budget.allowance)
    };
    let (none, share, a) = fund_after(0, false);
    assert!((none - a).abs() < 1e-6 && share == 0.5, "{none} of {a}");
    let (waiting, share, a) = fund_after(5, false);
    assert_eq!(share, MAINTENANCE_SHARE);
    assert!((waiting - 0.5 * a).abs() < 1e-6, "{waiting} of {a}");
    let (overdue, share, a) = fund_after(5, true);
    assert_eq!(share, MAINTENANCE_SHARE_OVERDUE);
    assert!((overdue - 0.25 * a).abs() < 1e-6, "{overdue} of {a}");
}

/// A static's point is read when its row is added and when an enumeration
/// finds it, and by no other read; cargo, a static that can move, is swept
/// with the units.
#[test]
fn a_static_has_a_point_at_its_add_and_cargo_is_swept() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 100.0);
    let mut w = world(30, 3, 0);
    w.spawn(200_001, object_kind::STATIC, "cargo".into(), 5.0);
    w.objects.get_mut(&200_001).unwrap().cargo = true;
    w.sweep = Some((1.5, 0.7));
    run_x(&mut s, &mut rec, &mut w, 30.0, 100.0, 185.0, 29.0, 2.2);
    let all = positions_read(&rec);
    let count = |o: u64| all.iter().filter(|x| **x == o).count();
    for st in 100_001..=100_003 {
        // At its add, and at the first enumeration; no more in 30 s.
        assert!((1..=2).contains(&count(st)), "static {st}: {}", count(st));
    }
    assert!(count(200_001) >= 20, "cargo read {} times", count(200_001));
    assert!(count(1005) >= 20, "unit read {} times", count(1005));
    assert_eq!(s.cargo, 1);
}

/// Work that is not worth a call by its size waits at most `PUMP_WAIT_S`.
#[test]
fn a_small_job_waits_one_second_for_a_pump() {
    let (mut s, rec, _w) = table(100);
    let t = rec.began + Duration::from_secs(10);
    s.accrue(t);
    s.tiers[Tier::Vitals.index()].cost = 0.2;
    s.tiers[Tier::Vitals.index()].credit = 1.0;
    // The job is a row, 0.2 µs: far under three calls.
    s.last_pump = Some(t);
    assert!(!s.pump_worth(t + Duration::from_millis(500)));
    assert!(s.pump_worth(t + Duration::from_secs(1)));
    // With nothing owed, no wait is long enough.
    s.tiers[Tier::Vitals.index()].credit = 0.0;
    assert!(!s.pump_worth(t + Duration::from_secs(30)));
}

/// `encode_into` gives the bytes `encode` gives, over a buffer that held
/// something else.
#[test]
fn encode_into_matches_encode() {
    let p = Positions {
        object: vec![1, 2, 3],
        x: vec![1.0, 2.0, 3.0],
        y: vec![4.0, 5.0, 6.0],
        z: vec![7.0, 8.0, 9.0],
    };
    let v = Vitals {
        object: vec![4, 5],
        life: vec![1.5, 2.5],
        flags: vec![0, Vitals::AIR_READ | Vitals::AIR],
    };
    let a = Attitude {
        object: vec![6],
        heading: vec![0.1],
        pitch: vec![0.2],
        roll: vec![0.3],
    };
    let mut out = vec![0xAAu8; 500];
    p.encode_into(&mut out);
    assert_eq!(out, p.encode());
    v.encode_into(&mut out);
    assert_eq!(out, v.encode());
    a.encode_into(&mut out);
    assert_eq!(out, a.encode());
    Positions::default().encode_into(&mut out);
    assert_eq!(out, Positions::default().encode());
}

/// The sweep while no sidecar is attached (the host runs no sweep), through
/// a pause with nothing moving, and across a mission change: each leaves
/// the table whole and every tier back at its period within seconds.
#[test]
fn the_sweep_survives_a_detach_a_pause_and_a_mission_change() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 100.0);
    let mut w = world(500, 20, 4);
    w.sweep = Some((1.5, 0.7));
    w.batch_us = 7.0;
    run_x(&mut s, &mut rec, &mut w, 30.0, 100.0, 185.0, 29.0, 2.2);
    // Detached for a minute: frames run, nothing sweeps, credit stops.
    w.detached = true;
    run_x(&mut s, &mut rec, &mut w, 60.0, 100.0, 185.0, 29.0, 2.2);
    w.detached = false;
    let credit = s.tiers[Tier::Positions.index()].credit;
    assert!(credit <= 520.0, "{credit} positions owed");
    let r = run_x(&mut s, &mut rec, &mut w, 10.0, 100.0, 185.0, 29.0, 2.2);
    assert!(r.longest_us <= 250.0, "a frame of {} µs", r.longest_us);
    assert!(r.share <= 0.003 * 1.02, "share {}", r.share);
    assert!(tail_mean(&r.samples, 0, 3) <= 1.3);
    // Paused: DCS runs frames, nothing moves. Every unit is idle after a
    // while, and moving again brings each back within one idle round.
    let speeds: Vec<(u64, f64)> = w.objects.iter().map(|(k, o)| (*k, o.speed)).collect();
    for o in w.objects.values_mut() {
        o.speed = 0.0;
    }
    run_x(&mut s, &mut rec, &mut w, 15.0, 100.0, 185.0, 29.0, 2.2);
    assert_eq!(s.idle_units, 500);
    for (k, v) in speeds {
        w.objects.get_mut(&k).unwrap().speed = v;
    }
    run_x(&mut s, &mut rec, &mut w, 12.0, 100.0, 185.0, 29.0, 2.2);
    assert!(s.idle_units <= 25, "{} units still idle", s.idle_units);
    // A mission change: a new generation, a new world.
    s.new_generation(2);
    let mut w2 = world(300, 10, 4);
    w2.sweep = Some((1.5, 0.7));
    w2.batch_us = 7.0;
    let r = run_x(&mut s, &mut rec, &mut w2, 30.0, 100.0, 185.0, 29.0, 2.2);
    assert_eq!(s.len(), 310, "births left: {}", w2.births.len());
    assert!(r.longest_us <= 250.0, "a frame of {} µs", r.longest_us);
    assert!(r.share <= 0.003 * 1.02, "share {}", r.share);
    assert!(tail_mean(&r.samples, 0, 5) <= 1.3);
    assert!(w2.swept > 0);
}

/// A cost estimate half the true cost, on every path: no frame passes
/// 250 µs and the mean holds, while the estimates find the truth again.
#[test]
fn estimates_at_half_the_true_cost_keep_every_frame_under_250_us() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(1960, 40, 20);
    w.sweep = Some((15.0, 0.6));
    halt_four_in_five(&mut w);
    w.batch_us = 20.0;
    w.close_us = 6.0;
    run_x(&mut s, &mut rec, &mut w, 60.0, 110.0, 165.0, 23.0, 3.0);
    for t in &mut s.tiers {
        t.cost *= 0.5;
    }
    s.sweep_row_us *= 0.5;
    s.sweep_batch_us *= 0.5;
    s.xcall_us *= 0.5;
    s.xcall_seen *= 0.5;
    s.batch_us *= 0.5;
    s.close_us *= 0.5;
    rec.began += Duration::from_nanos(9_090_909);
    let r = run_x(&mut s, &mut rec, &mut w, 30.0, 110.0, 165.0, 23.0, 3.0);
    assert!(r.longest_us <= 250.0, "a frame of {} µs", r.longest_us);
    assert!(r.share <= 0.003 * 1.02, "share {}", r.share);
    assert!(
        (0.75 * 20.0..=1.25 * 20.0).contains(&s.batch_us),
        "batch {}",
        s.batch_us
    );
}

/// At 0.5 frames a second with a sidecar attached the system-call frames
/// alternate with sampling frames: no frame passes 250 µs, the mean holds,
/// and the sampler goes on sampling (the link's own alternation is tested in
/// `link.rs`).
#[test]
fn at_half_a_frame_a_second_the_sampling_frames_stay_under_250_us() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 2e6);
    let mut w = world(200, 5, 2);
    w.alternate = true;
    w.sweep = Some((1.5, 0.7));
    w.batch_us = 7.0;
    let r = run_x(&mut s, &mut rec, &mut w, 600.0, 0.5, 200.0, 29.0, 2.2);
    assert_eq!(s.len(), 205, "births left: {}", w.births.len());
    assert!(
        r.longest_us <= SLICE_CAP_US,
        "a frame of {} µs; {} of {} over 250",
        r.longest_us,
        r.over_250,
        r.frames
    );
    assert!(r.share <= 0.003, "share {}", r.share);
    assert!(r.frames > 100 && r.pumps + (w.swept > 0) as usize > 0);
    assert!(w.swept > 200, "{} rows swept", w.swept);
}

/// No aircraft exception: an unsubscribed aircraft's life is read when its
/// row is added, after a hit, and on the slow sweep; a subscribed aircraft's
/// life every 5 s.
#[test]
fn only_a_subscribed_aircraft_has_its_life_read_every_vitals_period() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 100.0);
    let mut w = world(100, 0, 0);
    for o in w.objects.values_mut() {
        o.category = 0;
        o.speed = 100.0;
    }
    w.sweep = Some((1.5, 0.7));
    w.batch_us = 7.0;
    s.set_campaign(1);
    for i in 1..=10u64 {
        w.objects.get_mut(&(1000 + i)).unwrap().name = unit_name(i);
    }
    run_x(&mut s, &mut rec, &mut w, 1.0, 100.0, 185.0, 29.0, 2.2);
    s.subscribe(1.0, false, &(1..=10).collect::<Vec<_>>());
    rec.began += Duration::from_millis(10);
    run_x(&mut s, &mut rec, &mut w, 20.0, 100.0, 185.0, 29.0, 2.2);
    rec.records.clear();
    rec.began += Duration::from_millis(10);
    run_x(&mut s, &mut rec, &mut w, 120.0, 100.0, 185.0, 29.0, 2.2);
    let all = vitals_read(&rec);
    let count = |o: u64| all.iter().filter(|x| **x == o).count();
    for o in 1001..=1010 {
        let n = count(o);
        assert!((20..=26).contains(&n), "subscribed {o}: {n} reads in 120 s");
    }
    for o in 1011..=1100 {
        let n = count(o);
        assert!(n <= 3, "unsubscribed {o}: {n} reads in 120 s");
    }
    // A hit names one: read within two seconds, once.
    rec.records.clear();
    s.mark(Some(1050.0));
    rec.began += Duration::from_millis(10);
    run_x(&mut s, &mut rec, &mut w, 2.0, 100.0, 185.0, 29.0, 2.2);
    assert!(
        vitals_read(&rec).contains(&1050),
        "a hit did not read the aircraft's life"
    );
}

/// A HIT on a row DCS no longer has: the existence check wants a pump at
/// once, and the row leaves as `DEAD` within 0.5 s at 110 frames a second
/// (00:38 ruling, item 7) at the whole budget. At a tenth the
/// pump is not called within 10 s (recorded): the sweep's withheld budget is
/// debt, and the gate waits for credit.
#[cfg(feature = "faults")]
#[test]
fn a_hit_on_a_gone_row_is_classified_within_half_a_second() {
    for k in [1.0, 0.1] {
        let mut s = Sampler::new(Rates::default(), 0.07);
        let mut rec = Rec::new(0.003, 1e6 / 110.0);
        let mut w = world(1960, 40, 20);
        w.sweep = Some((15.0, 0.6));
        halt_four_in_five(&mut w);
        w.batch_us = 20.0;
        w.close_us = 6.0;
        run_x(&mut s, &mut rec, &mut w, 90.0, 110.0, 165.0, 23.0, 3.0);
        s.set_scale(k).unwrap();
        rec.began += Duration::from_nanos(9_090_909);
        run_x(&mut s, &mut rec, &mut w, 5.0, 110.0, 165.0, 23.0, 3.0);
        for (n, object) in [1500u64, 1501, 1502, 1503].into_iter().enumerate() {
            // The unit dies; the HIT names it.
            w.objects.remove(&object);
            w.killed.insert(object);
            rec.records.clear();
            s.watch(Some(object as f64));
            let mut waited = 0.0;
            let gone = |rec: &Rec| {
                rec.of(kind::OBJECT_GONE)
                    .filter_map(|p| ObjectGone::decode(p).ok())
                    .any(|g| g.object == object && g.reason == gone::DEAD)
            };
            while !gone(&rec) && waited < 10.0 {
                rec.began += Duration::from_nanos(9_090_909);
                run_x(&mut s, &mut rec, &mut w, 0.05, 110.0, 165.0, 23.0, 3.0);
                waited += 0.05;
            }
            eprintln!("k = {k}, kill {n}: DEAD after {waited:.2} s");
            // At a tenth the sweep's withheld budget is debt that keeps the
            // gate shut (the slice stays at about 12 µs against a gate of
            // 63 µs or more): recorded, not asserted.
            if k == 1.0 {
                assert!(waited <= 0.5, "k = {k}: DEAD after {waited:.2} s");
            }
        }
    }
}

/// 200 HITs at 0.5 frames a second, with a sidecar attached: the checks they
/// queue are made in step with the budget, and no frame passes 250 µs.
#[test]
fn two_hundred_hits_at_half_a_frame_a_second_keep_every_frame_under_250_us() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 2e6);
    let mut w = world(400, 5, 2);
    w.alternate = true;
    w.sweep = Some((1.5, 0.7));
    w.batch_us = 7.0;
    w.close_us = 3.0;
    run_x(&mut s, &mut rec, &mut w, 120.0, 0.5, 200.0, 29.0, 2.2);
    let mut longest = 0.0f64;
    for n in 0..100u64 {
        rec.began += Duration::from_secs(4);
        for h in 0..2 {
            s.watch(Some((1001 + (n * 2 + h) % 400) as f64));
        }
        let r = run_x(&mut s, &mut rec, &mut w, 4.0, 0.5, 200.0, 29.0, 2.2);
        longest = longest.max(r.longest_us);
    }
    assert!(longest <= SLICE_CAP_US, "a frame of {longest} µs");
    assert!(
        s.checks_waiting() < 50,
        "{} checks waiting",
        s.checks_waiting()
    );
    assert!(s.urgent.len() < 20, "{} urgent", s.urgent.len());
}

/// Fire on a survivor, a HIT every 0.1 s: each queues a check that finds it
/// alive. The pumps they call do not starve the positions.
#[test]
fn sustained_hits_on_survivors_leave_the_positions_at_target() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(1960, 40, 20);
    w.sweep = Some((15.0, 0.6));
    halt_four_in_five(&mut w);
    w.batch_us = 20.0;
    w.close_us = 6.0;
    run_x(&mut s, &mut rec, &mut w, 90.0, 110.0, 165.0, 23.0, 3.0);
    let mut share = 0.0;
    let mut worst = 0.0f64;
    let mut pumps = 0;
    for n in 0..300u64 {
        rec.began += Duration::from_nanos(9_090_909);
        s.watch(Some((1001 + n % 1960) as f64));
        let r = run_x(&mut s, &mut rec, &mut w, 0.2, 110.0, 165.0, 23.0, 3.0);
        share += r.share / 300.0;
        pumps += r.pumps;
        if n > 50 {
            worst = worst.max(rec.periods[0]);
        }
    }
    assert!(worst <= 1.3, "positions {worst} s");
    assert!(share <= 0.003 * 1.02, "share {share}");
    assert!(pumps < 300 * 5, "{pumps} pumps in 60 s");
}

/// At k = 0.1 with rows owed the enumeration's items a second are 1 % to
/// 10 % of its rate at k = 1 (half the allowance over a row's cost), it
/// completes and reports a period, and the pump comes under 5 times a second
/// (03:09 and 03:12 rulings).
#[cfg(feature = "faults")]
#[test]
fn at_a_tenth_the_enumeration_runs_at_a_fraction_of_its_rate() {
    let build = || {
        let mut s = Sampler::new(Rates::default(), 0.07);
        let mut rec = Rec::new(0.003, 1e6 / 110.0);
        let mut w = world(1960, 40, 20);
        w.sweep = Some((15.0, 0.6));
        halt_four_in_five(&mut w);
        w.batch_us = 20.0;
        w.enum_step_us = Some(687.0);
        w.close_us = 6.0;
        run_x(&mut s, &mut rec, &mut w, 60.0, 110.0, 165.0, 23.0, 3.0);
        (s, rec, w)
    };
    // At k = 1 with rows owed the enumeration earns half the allowance: it
    // reads that many µs of its rows a second, at the cost a row measured
    // plus its share of the dear step every 100th item costs.
    let (s, _, _) = build();
    let cost = s.costs()[Tier::Enumeration.index()] + 687.0 / 100.0;
    let full = 0.5 * 0.003 * 1e6 / cost;
    // At k = 0.1 with rows owed, run until it completes.
    let (mut s, mut rec, mut w) = build();
    s.set_scale(0.1).unwrap();
    s.request_enumeration();
    let before = s.enum_count;
    // Over the 10 s windows in which an enumeration ran.
    let (mut rows, mut active, mut pumps) = (0u64, 0.0, 0usize);
    for _ in 0..90 {
        rec.began += Duration::from_nanos(9_090_909);
        let running = s.enumeration.is_some();
        let r = run_x(&mut s, &mut rec, &mut w, 10.0, 110.0, 165.0, 23.0, 3.0);
        pumps += r.pumps;
        if running || s.enumeration.is_some() {
            rows += r.tier_rows[Tier::Enumeration.index()];
            active += 10.0;
        }
    }
    let tenth = rows as f64 / active;
    let ratio = tenth / full;
    eprintln!(
        "enumeration items a second: {full:.1} at k = 1 with rows owed, {tenth:.1} at k = 0.1 \
         (ratio {ratio:.3}); period {}; {} pumps a second",
        s.periods()[3],
        pumps as f64 / 900.0
    );
    assert!(
        (0.01..=0.10).contains(&ratio),
        "{tenth} items a second against {full}"
    );
    assert!(
        s.enum_count > before + 1,
        "the enumeration did not complete"
    );
    assert!(s.periods()[3] > 0.0, "no period reported");
    assert!(pumps as f64 / 900.0 < 5.0, "{} pumps", pumps);
}

/// The starvation guard: a late tier takes at most one row per late
/// interval.
#[test]
fn the_starvation_guard_takes_one_row_at_a_time() {
    guard_rows_at(BAND_OFFSETS_S[0]);
}

/// The starvation guard's one row at a time at the other start offsets.
#[test]
fn the_starvation_guard_takes_one_row_at_a_time_at_offsets() {
    for offset in &BAND_OFFSETS_S[1..] {
        guard_rows_at(*offset);
    }
}

fn guard_rows_at(offset: f64) {
    let run_with = |guard: bool| {
        let mut s = Sampler::new(Rates::default(), 0.07);
        s.no_guard = !guard;
        let mut rec = Rec::new(0.003, 1e6 / 110.0);
        let mut w = world(1960, 40, 20);
        w.sweep = Some((15.0, 0.6));
        halt_four_in_five(&mut w);
        w.batch_us = 20.0;
        w.enum_step_us = Some(687.0);
        w.close_us = 6.0;
        s.set_campaign(1);
        for i in 1..=20u64 {
            w.objects.get_mut(&(1000 + i)).unwrap().name = unit_name(i);
        }
        run_x(&mut s, &mut rec, &mut w, 1.0, 110.0, 165.0, 23.0, 3.0);
        s.subscribe(1.0, true, &(1..=20).collect::<Vec<_>>());
        rec.began += Duration::from_nanos(9_090_909);
        run_x(
            &mut s,
            &mut rec,
            &mut w,
            60.0 + offset,
            110.0,
            165.0,
            23.0,
            3.0,
        );
        rec.began += Duration::from_nanos(9_090_909);
        let r = run_x(&mut s, &mut rec, &mut w, 180.0, 110.0, 165.0, 23.0, 3.0);
        (tail_mean(&r.samples, 1, 120), r)
    };
    let (_, r) = run_with(true);
    let (_, bare) = run_with(false);
    // The warehouses: 20 rows a minute are due; the guard adds one row at
    // most each late interval (the pump's wait, 1 s) and never more than a
    // row a pump.
    let rows = r.tier_rows[Tier::Warehouses.index()];
    let without = bare.tier_rows[Tier::Warehouses.index()];
    eprintln!(
        "offset {offset} s: warehouse rows in 180 s: {rows} with the guard, {without} without"
    );
    // The warehouses' mark lasts the pump's wait from when it was first set
    // (2026-11-15 ruling on live row costs), so the subscribed pumps cannot
    // keep them out and they are read without the guard too (61 rows of 60
    // due). The guard must take none away; a run's last row falls on either
    // side of the window's end, so the two runs may differ by one.
    assert!(
        rows + 1 >= without,
        "offset {offset} s: {rows} rows with the guard, {without} without"
    );
    assert!(
        rows <= 180 + 60,
        "offset {offset} s: {rows} warehouse rows in 180 s"
    );
    assert!(
        rows <= r.pumps as u64,
        "offset {offset} s: {rows} rows in {} pumps",
        r.pumps
    );
}

/// With the starvation guard the vitals period stays inside its target
/// band, 4.5 to 6.5 s as a rate; it is reported beside the period without
/// the guard.
#[test]
fn the_starvation_guard_keeps_the_vitals_period_in_its_band() {
    guard_band_at(BAND_OFFSETS_S[0]);
}

fn guard_band_at(offset: f64) {
    let run_with = |guard: bool| {
        let mut s = Sampler::new(Rates::default(), 0.07);
        s.no_guard = !guard;
        let mut rec = Rec::new(0.003, 1e6 / 110.0);
        let mut w = world(1960, 40, 20);
        w.sweep = Some((15.0, 0.6));
        halt_four_in_five(&mut w);
        w.batch_us = 20.0;
        w.enum_step_us = Some(687.0);
        w.close_us = 6.0;
        s.set_campaign(1);
        for i in 1..=20u64 {
            w.objects.get_mut(&(1000 + i)).unwrap().name = unit_name(i);
        }
        run_x(&mut s, &mut rec, &mut w, 1.0, 110.0, 165.0, 23.0, 3.0);
        s.subscribe(1.0, true, &(1..=20).collect::<Vec<_>>());
        rec.began += Duration::from_nanos(9_090_909);
        run_x(
            &mut s,
            &mut rec,
            &mut w,
            60.0 + offset,
            110.0,
            165.0,
            23.0,
            3.0,
        );
        rec.began += Duration::from_nanos(9_090_909);
        let (due, swept) = (s.vitals_due, s.vitals_swept);
        let r = run_x(&mut s, &mut rec, &mut w, 180.0, 110.0, 165.0, 23.0, 3.0);
        let tail = &r.samples[r.samples.len().saturating_sub(120)..];
        let readings: Vec<f64> = tail.iter().map(|p| p[1]).collect();
        (s.vitals_due - due, s.vitals_swept - swept, readings)
    };
    let (due, read, mut readings) = run_with(true);
    let (bare_due, bare_read, _) = run_with(false);
    let without = Rates::default().vitals_s * bare_due / bare_read.max(1) as f64;
    eprintln!("offset {offset} s: vitals {without:.2} s as a rate without the guard");
    assert_vitals_band(
        &format!("starvation guard, offset {offset} s"),
        due,
        read,
        &mut readings,
    );
}

/// The `sampling` reports' `due_vitals` and `swept_vitals` add up, with the
/// open window, to what the sampler counted since it began; reads an event
/// mark asked for are in `rows_vitals` and not in `swept_vitals`.
#[test]
fn the_vitals_rate_keys_add_up_and_leave_out_marked_reads() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(500, 0, 0);
    let mut r = run_x(&mut s, &mut rec, &mut w, 30.0, 110.0, 165.0, 23.0, 3.0);
    let (rows_before, swept_before) = (r.tier_rows[Tier::Vitals.index()], r.vitals_swept);
    // 40 rows a second marked for a read of their life, for 30 s.
    let (mut due, mut swept) = (r.vitals_due, r.vitals_swept);
    let mut rows = rows_before;
    for i in 0..30u64 {
        for k in 0..40u64 {
            s.mark(Some((1001 + (i * 40 + k) % 500) as f64));
        }
        rec.began += Duration::from_nanos(9_090_909);
        r = run_x(&mut s, &mut rec, &mut w, 1.0, 110.0, 165.0, 23.0, 3.0);
        due += r.vitals_due;
        swept += r.vitals_swept;
        rows += r.tier_rows[Tier::Vitals.index()];
    }
    let open = (s.window.vitals_due, s.window.vitals_swept);
    assert!(
        (due + open.0 - s.vitals_due).abs() < 1e-6,
        "due: reports {due}, open {}, counted {}",
        open.0,
        s.vitals_due
    );
    assert_eq!(swept + open.1, s.vitals_swept, "swept");
    let open_rows = s.window.spend.tier_rows[Tier::Vitals.index()];
    let marked = (rows + open_rows - rows_before) - (s.vitals_swept - swept_before);
    eprintln!(
        "1,200 marks: {marked} marked reads, {} swept",
        s.vitals_swept - swept_before
    );
    assert!(
        (1000..=1200).contains(&marked),
        "{marked} reads in rows_vitals and not in swept_vitals for 1,200 marks"
    );
}

/// The starvation guard's vitals band at the other start offsets.
#[test]
fn the_starvation_guard_keeps_the_vitals_period_in_its_band_at_offsets() {
    for offset in &BAND_OFFSETS_S[1..] {
        guard_band_at(*offset);
    }
}

/// A sampler in a pump that began at `t0` with a budget of 10 µs, and a
/// batch of `tier` open when `open`.
fn mid_pump(t0: Instant, open: bool) -> (Sampler, Rec) {
    let mut s = Sampler::new(Rates::default(), 0.07);
    s.sampling = true;
    s.pump_start = Some(t0);
    s.budget.budget = 10.0;
    s.close_us = 2.0;
    if open {
        s.batch.tier = Some(Tier::Vitals);
        s.batch.started = Some(t0);
        s.batches = 1;
    }
    (s, Rec::new(0.003, 1e6 / 110.0))
}

/// The pump's last close counts in its spend, and teaches the close's cost.
#[test]
fn the_last_close_is_in_the_overrun_and_teaches_close_us() {
    let t0 = Instant::now();
    let (mut s, mut rec) = mid_pump(t0, true);
    let reads = std::cell::Cell::new(0u32);
    s.end_pump(&mut rec, || {
        reads.set(reads.get() + 1);
        // 20 µs to the end of the rows, then the close takes 8 µs.
        t0 + Duration::from_micros(if reads.get() == 1 { 20 } else { 28 })
    });
    assert!((s.overrun_max - 18.0).abs() < 1e-6, "{}", s.overrun_max);
    assert!(s.close_us > 2.0 && s.close_us < 8.0, "{}", s.close_us);
}

/// A frame that ends with a batch open times no close, so it teaches none.
#[test]
fn an_untimed_close_teaches_nothing() {
    let t0 = Instant::now();
    let (mut s, mut rec) = mid_pump(t0, true);
    rec.began = t0;
    s.end_frame(&mut rec, t0 + Duration::from_micros(20));
    assert_eq!(s.close_us, 2.0);
    assert_eq!(s.close_dev_us, 0.0);
}

/// A pump of checks and no row is a check pump; one that also swept rows is
/// a row frame, with the checks' time in its overrun.
#[test]
fn check_pumps_are_counted_apart_from_row_frames() {
    let t0 = Instant::now();
    let end = || t0 + Duration::from_micros(25);
    let (mut s, mut rec) = mid_pump(t0, false);
    s.checked = true;
    s.end_pump(&mut rec, end);
    assert_eq!((s.check_pumps, s.row_frames), (1, 0));
    assert!((s.check_overrun - 15.0).abs() < 1e-6, "{}", s.check_overrun);
    assert_eq!(s.overrun_max, 0.0);
    let (mut s, mut rec) = mid_pump(t0, true);
    s.checked = true;
    s.end_pump(&mut rec, end);
    assert_eq!((s.check_pumps, s.row_frames), (0, 1));
    assert!((s.overrun_max - 15.0).abs() < 1e-6, "{}", s.overrun_max);
    assert_eq!(s.check_overrun, 0.0);
}

/// Run `secs` more seconds after a gap of `gap_s` seconds with no frame (a
/// stall), returning the run.
fn run_after(s: &mut Sampler, rec: &mut Rec, w: &mut World, gap_s: f64, secs: f64) -> Run {
    rec.began += Duration::from_nanos(9_090_909) + Duration::from_secs_f64(gap_s);
    run_x(s, rec, w, secs, 110.0, 165.0, 23.0, 3.0)
}

/// Vitals rows a second at 2,000 rows with 50 subscribed units: the 50 each
/// 5 s period, and a twelfth of the other 1,950 each period.
const VITALS_ROWS_S: f64 = (50.0 + 1950.0 / 12.0) / 5.0;

/// What a 2,000-row cycle with a stall and an enumeration did to vitals.
struct Cycle {
    /// Vitals rows read from the start of the stall to the end of the
    /// window, and the window's real seconds, stall included.
    vitals_rows: f64,
    window_s: f64,
    /// The most vitals rows a second in any 10 s after the stall began.
    peak_rows_s: f64,
    /// The longest positions period, and the subscribed period, seen after
    /// the stall began.
    worst_positions: f64,
    sub_period: f64,
    sub_before: f64,
    /// Vitals period and slow-sweep period over the last 30 s.
    vitals_tail: f64,
    slow_end: f64,
    over_250: usize,
    forgiven_us: f64,
}

/// A mission at 2,000 rows with 50 subscribed units, warm for 90 s; then a
/// stall of `stall_s` real seconds with no frame, `enumeration` due at its
/// end, and 110 s more of frames. The enumeration step costs 60 µs, well under
/// the slice cap.
fn cycle(stall_s: f64, enumeration: bool) -> Cycle {
    cycle_capped(stall_s, enumeration, false)
}

/// As [`cycle`], with vitals' credit capped at one sweep's rows when
/// `one_sweep` holds.
fn cycle_capped(stall_s: f64, enumeration: bool, one_sweep: bool) -> Cycle {
    let mut s = Sampler::new(Rates::default(), 0.07);
    s.vitals_cap_one_sweep = one_sweep;
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(1960, 40, 20);
    w.batch_us = 20.0;
    w.birth_us = Some(37.0);
    w.enum_step_us = Some(60.0);
    w.close_us = 6.0;
    s.set_campaign(1);
    for i in 1..=50u64 {
        let o = w.objects.get_mut(&(1000 + i)).unwrap();
        o.name = unit_name(i);
    }
    run_x(&mut s, &mut rec, &mut w, 1.0, 110.0, 165.0, 23.0, 3.0);
    s.subscribe(1.0, false, &(1..=50).collect::<Vec<_>>());
    run_after(&mut s, &mut rec, &mut w, 0.0, 89.0);
    // Births go before the enumeration, so the fill's 2,000 births at 37 µs
    // each can outlast the first 90 s: the baseline comes after them.
    for _ in 0..30 {
        if w.births.is_empty() {
            break;
        }
        run_after(&mut s, &mut rec, &mut w, 0.0, 10.0);
    }
    assert!(w.births.is_empty(), "the fill did not resolve");
    let sub_before = s.subscribed_period();
    if enumeration {
        s.enum_due = true;
    }
    let mut c = Cycle {
        vitals_rows: 0.0,
        window_s: stall_s,
        peak_rows_s: 0.0,
        worst_positions: 0.0,
        sub_period: 0.0,
        sub_before,
        vitals_tail: 0.0,
        slow_end: 0.0,
        over_250: 0,
        forgiven_us: 0.0,
    };
    let mut gap = stall_s;
    for chunk in 0..11 {
        let r = run_after(&mut s, &mut rec, &mut w, gap, 10.0);
        gap = 0.0;
        let rows = r.tier_rows[Tier::Vitals.index()] as f64;
        c.vitals_rows += rows;
        c.window_s += 10.0;
        c.peak_rows_s = c.peak_rows_s.max(rows / 10.0);
        // The first 10 s after a stall show the stall itself, and the
        // enumeration's hold behind it, as the positions' achieved period:
        // skip them.
        let skip = if stall_s > 0.0 && chunk == 0 { 10 } else { 0 };
        c.worst_positions = c.worst_positions.max(
            r.samples
                .iter()
                .skip(skip)
                .map(|p| p[0])
                .fold(0.0, f64::max),
        );
        c.sub_period = c.sub_period.max(s.subscribed_period());
        c.over_250 += r.over_250;
        c.forgiven_us += r.forgiven_us;
        if chunk >= 8 {
            c.vitals_tail += tail_mean(&r.samples, 1, 10) / 3.0;
        }
    }
    c.slow_end = s.slow_period;
    c
}

/// Vitals repays above its rate and leaves the tiers above it where they
/// were. The two caps' worst positions periods differ by 0.06 to 0.23 s in
/// both directions (the repayment changes which frame a sweep ends in), and
/// only a slower period is a harm, so the check is that it is no more than
/// 0.2 s above the same cycle run with vitals capped at one sweep's rows
/// (`vitals_cap_one_sweep`); the 2.5 s bound it replaces let 0.5 s through.
fn assert_positions_unchanged(c: &Cycle, stall_s: f64, enumeration: bool) {
    let baseline = cycle_capped(stall_s, enumeration, true).worst_positions;
    assert!(
        c.worst_positions <= baseline + 0.2,
        "positions {} s, {baseline} s with the one-sweep cap",
        c.worst_positions
    );
}

/// The subscribed rows hold their 1 s period while vitals repays: the tier
/// ranks above it. The period is held to the 1 s the cycle subscribes at,
/// within 0.06 s, and to the same cycle with no stall and no enumeration,
/// within the same 0.06 s: a slowdown that vitals' repayment causes passes
/// neither. The reading as the fill ends is no baseline: that sweep catches
/// up on rows the births held, and it reads 0.83 to 0.99 s by how fast the
/// row costs are learned.
fn assert_subscribed_holds(c: &Cycle) {
    let steady = cycle(0.0, false).sub_period;
    assert!(
        (c.sub_period - 1.0).abs() <= 0.06 && c.sub_period <= steady + 0.06,
        "subscribed {} s against 1 s and {steady} s with no stall or enumeration (read {} s \
         as the fill ended)",
        c.sub_period,
        c.sub_before
    );
}

/// With 5 rows most vitals passes find nothing due. The reported periods stay
/// at the sweeps' real ones, not at a pump interval.
#[test]
fn empty_passes_do_not_report_a_short_period() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(5, 0, 0);
    let r = run(&mut s, &mut rec, &mut w, 60.0, 110.0, 200.0);
    for tier in [0, 1] {
        let lowest = r.samples[20..]
            .iter()
            .map(|p| p[tier])
            .fold(f64::MAX, f64::min);
        assert!(lowest >= 0.5, "tier {tier} period {lowest} s");
    }
}

/// A 20 s stall at 2,000 rows (LIVE, S11: DCS stalls of this size left
/// vitals rows owed that the one-sweep cap forgave). Vitals' credit holds
/// one full slow cycle, so the rows owed are read in the next seconds above
/// the tier's rate, and what the window reads is what its length owes.
///
/// Thresholds. The window is 130 s: 20 stalled, 110 running. The tier owes
/// 42.5 rows a second, 5,525 in the window; with the full-cycle cap it reads
/// 5,526. The floor is 99 % of the rows owed. With the one-sweep cap the
/// window reads 4,659 (84 %), 4,546 with an enumeration too (82 %) and 4,531
/// with an enumeration alone (97 %): the floor fails all three. The peak shows repayment: more
/// than twice the rate (85 rows a second) in some 10 s. The slow sweep ends
/// within 5 % of its 60 s target.
#[test]
fn after_a_stall_vitals_repays_its_rows_and_the_slow_sweep_returns_to_target() {
    let c = cycle(20.0, false);
    let owed = VITALS_ROWS_S * c.window_s;
    eprintln!(
        "stall: {:.0} rows of {owed:.0} owed, peak {:.1} a second, slow sweep {:.1} s, \
         vitals tail {:.2} s, positions worst {:.2} s",
        c.vitals_rows, c.peak_rows_s, c.slow_end, c.vitals_tail, c.worst_positions
    );
    assert!(
        c.vitals_rows >= 0.99 * owed,
        "{} of {owed} rows",
        c.vitals_rows
    );
    assert!(c.peak_rows_s > 85.0, "no repayment: peak {}", c.peak_rows_s);
    assert!(
        (57.0..=63.0).contains(&c.slow_end),
        "slow sweep {} s",
        c.slow_end
    );
    // After repayment ends the vitals period is back in its band.
    assert!(
        (4.5..6.5).contains(&c.vitals_tail),
        "vitals {} s",
        c.vitals_tail
    );
    // Positions and the subscribed period do not move while vitals repays:
    // the tier ranks below them.
    assert_positions_unchanged(&c, 20.0, false);
    assert_subscribed_holds(&c);
    assert_eq!(c.over_250, 0, "frames past the slice cap");
    assert_eq!(c.forgiven_us, 0.0, "debt forgiven");
}

/// An enumeration of 2,000 rows holds vitals under it for seconds. The
/// floor is as in the stall test. The stall and the enumeration delay
/// positions' sweeps with either cap; the cap moves that delay by no more than
/// 0.2 s.
#[test]
fn after_an_enumeration_vitals_repays_its_rows() {
    let c = cycle(0.0, true);
    let owed = VITALS_ROWS_S * c.window_s;
    eprintln!(
        "enumeration: {:.0} rows of {owed:.0}, peak {:.1} a second, slow sweep {:.1} s, \
         positions worst {:.2} s",
        c.vitals_rows, c.peak_rows_s, c.slow_end, c.worst_positions
    );
    assert!(
        c.vitals_rows >= 0.99 * owed,
        "{} of {owed} rows",
        c.vitals_rows
    );
    assert!(
        (57.0..=63.0).contains(&c.slow_end),
        "slow sweep {} s",
        c.slow_end
    );
    assert!(
        (4.5..6.5).contains(&c.vitals_tail),
        "vitals {} s",
        c.vitals_tail
    );
    assert_positions_unchanged(&c, 0.0, true);
    assert_subscribed_holds(&c);
    assert_eq!(c.over_250, 0, "frames past the slice cap");
}

/// A stall and an enumeration in one 60 s cycle: the rows owed pass one
/// sweep's cap many times over (a 20 s stall owes 850 rows, the enumeration
/// holds vitals for several seconds more), and the full-cycle cap holds them
/// all. Floor and peak as in the stall test.
#[test]
fn a_stall_and_an_enumeration_in_one_cycle_are_repaid() {
    let c = cycle(20.0, true);
    let owed = VITALS_ROWS_S * c.window_s;
    eprintln!(
        "both: {:.0} rows of {owed:.0}, peak {:.1} a second, slow sweep {:.1} s, \
         vitals tail {:.2} s, positions worst {:.2} s",
        c.vitals_rows, c.peak_rows_s, c.slow_end, c.vitals_tail, c.worst_positions
    );
    assert!(
        c.vitals_rows >= 0.99 * owed,
        "{} of {owed} rows",
        c.vitals_rows
    );
    assert!(c.peak_rows_s > 85.0, "no repayment: peak {}", c.peak_rows_s);
    assert!(
        (57.0..=63.0).contains(&c.slow_end),
        "slow sweep {} s",
        c.slow_end
    );
    assert!(
        (4.5..6.5).contains(&c.vitals_tail),
        "vitals {} s",
        c.vitals_tail
    );
    assert_positions_unchanged(&c, 20.0, true);
    assert_subscribed_holds(&c);
    assert_eq!(c.over_250, 0, "frames past the slice cap");
}

/// At k = 0.1 with births pending and a balance too short for maintenance,
/// the pump has no step to plan and the rows owed (each resolved birth leaves
/// a life mark) cost more than the scaled budget: it paid the call and
/// planned nothing, on 9 pumps in 10 (LIVE, S11: 50 births pending for over
/// 2 minutes, about 8 such pumps a second). The gate now holds such a pump
/// back until the budget pays for a step. The births still resolve, one at a
/// time, as the balance allows.
///
/// Thresholds. 50 births at 37 µs (57 µs measured), 20 µs a batch, 120 s,
/// 110 frames a second. Without the gate's maintenance check the run has about
/// 320 empty pumps of 340 in each 10 s while births wait, 1,300 in the first
/// 40 s; with it, 36 of 1,565 pumps in all (the births' first seconds, before
/// the balance is measured). The bound is 5 % of the pumps, 78, and every
/// birth resolves in the 120 s.
#[cfg(feature = "faults")]
#[test]
fn at_a_tenth_pending_births_cause_no_empty_pumps_and_still_resolve() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let mut w = world(0, 0, 0);
    w.batch_us = 20.0;
    w.birth_us = Some(37.0);
    w.close_us = 6.0;
    s.set_scale(0.1).unwrap();
    // The warm-up's own idle pumps are reported with the next window: let
    // them out first.
    run_x(&mut s, &mut rec, &mut w, 20.0, 110.0, 165.0, 23.0, 3.0);
    rec.began += Duration::from_nanos(9_090_909);
    run_x(&mut s, &mut rec, &mut w, 1.0, 110.0, 165.0, 23.0, 3.0);
    for i in 1..=50 {
        w.spawn(5000 + i, object_kind::UNIT, format!("b{i}"), 5.0);
    }
    // Each 10 s: the pumps that planned nothing, and the births left.
    let (mut empty, mut pumps, mut frames) = (0, 0, 0);
    for _ in 0..12 {
        rec.began += Duration::from_nanos(9_090_909);
        let r = run_x(&mut s, &mut rec, &mut w, 10.0, 110.0, 165.0, 23.0, 3.0);
        empty += r.empty_pumps;
        pumps += r.pumps;
        frames += r.frames;
    }
    let (empty, pumps, frames) = (empty, pumps, frames);
    eprintln!(
        "k = 0.1, 50 births: {} empty pumps of {} pumps in {} frames, {} rows",
        empty,
        pumps,
        frames,
        s.len()
    );
    assert!(
        empty as f64 <= 0.05 * pumps as f64,
        "{empty} empty pumps of {pumps} pumps in {frames} frames"
    );
    assert_eq!(s.len(), 50, "births resolved");
}

#[path = "sampler_sweep_tests.rs"]
mod sweep;

#[path = "sampler_fill_tests.rs"]
mod fill;

#[path = "sampler_bind_tests.rs"]
mod bind;

/// One 110 Hz frame of `frame_us` microseconds, with `excused_us` of it
/// commanded work; returns the sampler's debt, credit and window agent time.
fn frame_with_excuse(frame_us: u64, excused_us: u64) -> (f64, f64, f64) {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let rec = &mut Rec::new(0.003, 1e6 / 110.0);
    let t0 = rec.began;
    for f in 0..50u64 {
        let t = t0 + Duration::from_micros(9091 * f);
        rec.began = t;
        s.decide(rec, t);
        s.end_frame(rec, t + Duration::from_micros(2));
    }
    let t = t0 + Duration::from_micros(9091 * 50);
    rec.began = t;
    s.decide(rec, t);
    s.excuse_commanded(Duration::from_micros(excused_us));
    let before = s.window.agent_us;
    s.end_frame(rec, t + Duration::from_micros(frame_us));
    (s.budget.debt, s.credit_us(), s.window.agent_us - before)
}

/// Commanded work is out of the debt, the credit and the window's agent
/// time: a frame with a slow command matches one without it, and an excuse
/// past the frame's time clamps the agent time at zero.
#[test]
fn commanded_time_is_out_of_the_debt_the_credit_and_the_share() {
    let plain = frame_with_excuse(500, 0);
    let commanded = frame_with_excuse(2000, 1500);
    assert!(
        (plain.0 - commanded.0).abs() < 1e-6,
        "debt {plain:?} {commanded:?}"
    );
    assert!(
        (plain.1 - commanded.1).abs() < 1e-6,
        "credit {plain:?} {commanded:?}"
    );
    assert!(
        (plain.2 - commanded.2).abs() < 1e-6,
        "agent time {plain:?} {commanded:?}"
    );
    let slow = frame_with_excuse(2000, 0);
    assert!(
        slow.0 > plain.0 && slow.2 > plain.2,
        "an unexcused frame costs"
    );
    let over = frame_with_excuse(2000, 3000);
    let none = frame_with_excuse(0, 0);
    assert_eq!(over.2, 0.0);
    assert!((over.0 - none.0).abs() < 1e-6 && (over.1 - none.1).abs() < 1e-6);
}

/// What a frame that began `elapsed_us` before `t` and holds `excused_us` of
/// commanded work gets: the rows its sweep reads, the frames the gate counts
/// as starved, and the budget `begin` fixes.
fn commanded_frame(elapsed_us: u64, excused_us: u64) -> (usize, u64, f64) {
    let (mut s, mut rec, w) = table(500);
    let t = rec.began + Duration::from_secs(10);
    rec.began = t - Duration::from_micros(elapsed_us);
    rec.syscall = false;
    s.accrue(t);
    s.last_sweep = Some(t - Duration::from_secs(1));
    s.sweep_fund = 1e5;
    s.budget.debt = -CREDIT_CAP_US;
    s.slice(&rec, t);
    s.excuse_commanded(Duration::from_micros(excused_us));
    s.tiers[Tier::Positions.index()].credit = 100.0;
    let reads = std::cell::Cell::new(0usize);
    let objects = &w.objects;
    s.sweep(
        &mut rec,
        t,
        &mut |o| {
            reads.set(reads.get() + 1);
            Ok(objects.get(&o).map(|o| o.pos))
        },
        || t,
    );
    s.gate(&rec, t);
    s.begin(&rec, t);
    (reads.get(), s.starved, s.budget.budget)
}

/// Commanded work is out of the fixed time that sizes the sweep, the gate's
/// starved count and the pump's budget: a frame whose elapsed time is all
/// commanded work gets what a frame with none gets.
#[test]
fn commanded_time_is_out_of_the_fixed_part_of_the_sweep_the_gate_and_the_plan() {
    let plain = commanded_frame(0, 0);
    let commanded = commanded_frame(4000, 4000);
    let slow = commanded_frame(4000, 0);
    assert!(
        plain.0 > 0 && plain.2 > 0.0,
        "the plain frame samples: {plain:?}"
    );
    assert_eq!(commanded.0, plain.0, "sweep {plain:?} {commanded:?}");
    assert_eq!(commanded.1, plain.1, "gate {plain:?} {commanded:?}");
    assert!(
        (commanded.2 - plain.2).abs() < 1e-6,
        "plan {plain:?} {commanded:?}"
    );
    assert!(
        slow.0 < plain.0,
        "an unexcused frame reads fewer rows: {slow:?}"
    );
    assert!(slow.1 > plain.1, "an unexcused frame is starved: {slow:?}");
    assert!(
        slow.2 < plain.2,
        "an unexcused frame has less budget: {slow:?}"
    );
}

/// A pending-destroy object resolves in a pump's existence checks, so the set
/// makes a pump worth its call even with no row owed.
#[test]
fn a_pending_destroy_makes_a_pump_worth_its_call() {
    let (mut s, mut rec, _w) = table(0);
    let t = rec.began + Duration::from_secs(10);
    s.accrue(t);
    s.last_pump = Some(t);
    let soon = t + Duration::from_millis(10);
    assert!(!s.pump_worth(soon));
    s.destroyed(&mut rec, &[900_001]);
    assert!(s.pump_worth(soon));
    s.alive(&mut rec, 900_001, false);
    assert!(!s.pump_worth(soon));
}

/// What [`enum_rank_run`] saw.
struct RankRun {
    /// Each 10 s window's largest and median per-row positions gap, s.
    windows: Vec<(f64, f64)>,
    /// The sampler's report windows from the fill on, as [`Run::windows`].
    pump_windows: Vec<(f64, u64, f64, f64, u64)>,
    /// Each enumeration's begin and end, seconds from the start.
    spans: Vec<(f64, Option<f64>)>,
    /// Each resolved birth's wait from its spawn to its row, s, at 1 s
    /// resolution, and the births still waiting at the end.
    births: Vec<f64>,
    waiting: usize,
    /// Each resolved birth's spawn, s from the measure's start, and wait.
    birth_log: Vec<(f64, f64)>,
    /// The second in which the injected stall happened, if one was asked
    /// for and a dear step took it.
    stall_s: Option<f64>,
    /// Births' and the enumeration's time their balance forgave, µs.
    maintenance_forgiven_us: f64,
    /// Moving units the sweep never read in the measure.
    unread: usize,
    /// The longest a row read in the measure went unread at its end, s.
    open_max: f64,
    /// The measure's length, s, and its frames.
    secs: f64,
    frames: u64,
    /// The mean agent share, and the debt the cap forgave, µs.
    share: f64,
    forgiven_us: f64,
    /// Frames the sweep owed rows and read none, by why.
    waits: [u64; 5],
}

/// 2,000 rows with the LIVE costs of the enumeration-rank ruling
/// (2026-11-15): `coalition.getGroups` steps of 687 and 1,140 µs in turn,
/// a birth 37 µs, the call 23 µs, a pump batch's fixed part 20 µs, a
/// position row 0.21 µs. Every unit moves, so every row is read on every
/// position sweep. After the fill, `secs` seconds at scale `k`, in
/// 1 s steps, each with its one system-call frame; five units are born
/// every 5 s, some of them while an enumeration runs.
fn enum_rank_run(k: f64, secs: f64, fps: f64, stall: bool) -> RankRun {
    enum_rank_run_with(k, secs, fps, stall, 23.0)
}

/// [`enum_rank_run`] with the cross-state call costing `call_us`.
fn enum_rank_run_with(k: f64, secs: f64, fps: f64, stall: bool, call_us: f64) -> RankRun {
    let mut pump_windows = Vec::new();
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / fps);
    let mut w = world(1960, 40, 20);
    w.sweep = Some((15.0, 0.21));
    w.batch_us = 20.0;
    w.enum_step_us = Some(687.0);
    w.enum_step_alt = Some(1140.0);
    w.birth_us = Some(37.0);
    w.close_us = 6.0;
    // The fill: 2,000 births, which go before the enumeration, at 37 µs
    // each. The measure starts once they have resolved.
    pump_windows.extend(run_x(&mut s, &mut rec, &mut w, 60.0, fps, 165.0, call_us, 3.0).windows);
    for _ in 0..240 {
        if w.births.is_empty() {
            break;
        }
        rec.began += Duration::from_secs_f64(1.0 / fps);
        pump_windows.extend(run_x(&mut s, &mut rec, &mut w, 1.0, fps, 165.0, call_us, 3.0).windows);
    }
    assert!(w.births.is_empty(), "the fill did not resolve");
    // The fill's tail, the new rows' first life reads and their checks, is
    // the fill's own window (S11 judges it apart): 10 s more before the
    // measure. At 110 fps it reads one gap of 1.26 s about 4 s after the
    // last birth.
    rec.began += Duration::from_secs_f64(1.0 / fps);
    pump_windows.extend(run_x(&mut s, &mut rec, &mut w, 10.0, fps, 165.0, call_us, 3.0).windows);
    if k != 1.0 {
        #[cfg(feature = "faults")]
        s.set_scale(k).unwrap();
        #[cfg(not(feature = "faults"))]
        panic!("a scale below 1 needs the faults feature");
    }
    w.reads = Some(Reads::default());
    w.enum_spans.clear();
    w.waits = [0; 5];
    let start = rec.began + Duration::from_secs_f64(1.0 / fps);
    let since = |t: Instant| t.saturating_duration_since(start).as_secs_f64();
    let mut waiting: Vec<(u64, f64)> = Vec::new();
    let (mut births, mut birth_log) = (Vec::new(), Vec::new());
    let mut next = 50_000u64;
    let (mut share, mut forgiven_us, mut maintenance_forgiven_us) = (0.0, 0.0, 0.0);
    let mut stall_s = None;
    let steps = secs as usize;
    for i in 0..steps {
        rec.began += Duration::from_secs_f64(1.0 / fps);
        let at = i as f64;
        // The stall goes into the first dear step from 10 s on.
        if stall && i == 10 {
            w.enum_stall = Some(30_000.0);
        }
        if i % 5 == 2 {
            for _ in 0..5 {
                next += 1;
                w.spawn(next, object_kind::UNIT, format!("b{next}"), 5.0);
                s.birth_waits();
                waiting.push((next, at));
            }
        }
        let armed = w.enum_stall.is_some();
        let r = run_x(&mut s, &mut rec, &mut w, 1.0, fps, 165.0, call_us, 3.0);
        pump_windows.extend(r.windows.iter().copied());
        if armed && w.enum_stall.is_none() {
            stall_s = Some(at);
        }
        share += r.share / steps as f64;
        forgiven_us += r.forgiven_us;
        maintenance_forgiven_us += r.maintenance_forgiven_us;
        let now = at + 1.0;
        waiting.retain(|&(object, born)| {
            let done = s.slot_of(object).is_some();
            if done {
                births.push(now - born);
                birth_log.push((born, now - born));
            }
            !done
        });
    }
    let reads = w.reads.take().unwrap();
    let mut buckets: Vec<Vec<f64>> = vec![Vec::new(); (secs / 10.0).ceil() as usize];
    for (t, gap, _) in reads.gaps {
        if let Some(b) = buckets.get_mut((since(t) / 10.0) as usize) {
            b.push(gap);
        }
    }
    // A row not read again by the end has an open gap, so a hold at the end
    // of the run counts too. It joins the largest gap only: cut off by the
    // end, it would pull the last window's median down.
    let end = rec.began + Duration::from_secs_f64(1.0 / fps);
    let open_max = reads
        .last
        .values()
        .map(|&last| end.saturating_duration_since(last).as_secs_f64())
        .fold(0.0f64, f64::max);
    let unread = w
        .objects
        .iter()
        .filter(|(o, x)| {
            x.kind == object_kind::UNIT && x.speed > 0.0 && !reads.last.contains_key(o)
        })
        .count();
    let windows = buckets
        .into_iter()
        .map(|mut g| {
            g.sort_by(f64::total_cmp);
            let max = g.last().copied().unwrap_or(f64::INFINITY);
            let median = g.get(g.len() / 2).copied().unwrap_or(f64::INFINITY);
            (max, median)
        })
        .collect();
    RankRun {
        windows,
        pump_windows,
        spans: w
            .enum_spans
            .iter()
            .map(|&(b, e)| (since(b), e.map(since)))
            .collect(),
        births,
        waiting: waiting.len(),
        birth_log,
        stall_s,
        maintenance_forgiven_us,
        unread,
        open_max,
        secs,
        frames: (secs * fps) as u64,
        share,
        forgiven_us,
        waits: w.waits,
    }
}

/// What the enumeration-rank ruling's pass at k = 1 finds wrong in a run.
fn rank_failures(r: &RankRun) -> Vec<String> {
    let mut bad = Vec::new();
    for (i, &(max, median)) in r.windows.iter().enumerate() {
        if max > 1.25 || median > 1.05 {
            bad.push(format!(
                "window {i}: largest gap {max:.2} s, median {median:.2} s"
            ));
        }
    }
    if r.unread > 0 {
        bad.push(format!("{} moving units never read", r.unread));
    }
    if r.open_max > 1.25 {
        bad.push(format!("a row unread for {:.2} s at the end", r.open_max));
    }
    if r.spans.len() < 2 {
        bad.push(format!("enumerations {:?}", r.spans));
    }
    // An enumeration still running at the end is late once it has run a
    // period; one before the last must have ended.
    for (i, &(b, e)) in r.spans.iter().enumerate() {
        if e.is_none() && (i + 1 < r.spans.len() || r.secs - b > 60.0) {
            bad.push(format!("enumeration {i} did not end: {:?}", r.spans));
        }
    }
    let longest = r
        .spans
        .iter()
        .filter_map(|&(b, e)| e.map(|e| e - b))
        .fold(0.0f64, f64::max);
    for pair in r.spans.windows(2) {
        let ((b0, _), (b1, e1)) = (pair[0], pair[1]);
        // Within the period plus its own duration of the last one's
        // `ENUM_BEGIN`, and a second for the run's 1 s steps.
        if let Some(e1) = e1
            && e1 - b0 > 60.0 + (e1 - b1) + 1.0
        {
            bad.push(format!("enumeration ended late: {:?}", r.spans));
        }
    }
    // The 3a bound: one enumeration period plus that enumeration's duration.
    let worst = r.births.iter().copied().fold(0.0f64, f64::max);
    if worst > 60.0 + longest || r.waiting > 0 {
        bad.push(format!(
            "a birth waited {worst:.1} s; {} still wait",
            r.waiting
        ));
    }
    // The sweep never waits on births or the enumeration. What debt it
    // still waits on is the row tiers' own: the sweep's and the call of a
    // pump that read rows. It stays under 1 % of frames (43 of 19,800 at
    // 110 fps in the run of record).
    let debt = r.waits[SweepWait::Debt as usize];
    if debt * 100 > r.frames {
        bad.push(format!(
            "the sweep waited on debt on {debt} of {} frames",
            r.frames
        ));
    }
    // The owner's mean is real agent time; a stall the balance forgave is
    // DCS's time inside a step, so it is left out of the mean here.
    let mean = r.share - r.maintenance_forgiven_us / (r.secs * 1e6);
    if mean > 0.003 {
        bad.push(format!("share {mean} without forgiven time"));
    }
    // With the LIVE costs and no stall the balance forgives nothing.
    if r.stall_s.is_none() && r.maintenance_forgiven_us != 0.0 {
        bad.push(format!(
            "the balance forgave {} µs with no stall",
            r.maintenance_forgiven_us
        ));
    }
    if r.forgiven_us != 0.0 {
        bad.push(format!("forgiven {} µs", r.forgiven_us));
    }
    bad
}

/// The enumeration-rank ruling (2026-11-15), at the whole budget: the
/// positions sweep keeps its period while the enumeration runs, and births
/// resolve within one enumeration period plus its duration. Before the
/// births' and the enumeration's own account it failed: each dear step's
/// debt held the sweep under its minimum batch, and positions read up to
/// 1.48 s apart during each enumeration at 110 and 56 fps. It did not show
/// the live 6-27 s stall with no position row.
#[test]
fn positions_keep_their_period_while_a_2000_object_enumeration_runs() {
    let mut bad = Vec::new();
    for fps in [110.0, 56.0, 25.0] {
        let r = enum_rank_run(1.0, 180.0, fps, false);
        let worst = r.births.iter().copied().fold(0.0f64, f64::max);
        eprintln!(
            "{fps} fps: windows {:?}\nspans {:?}\nwaits {:?}; worst birth {worst:.1} s",
            r.windows, r.spans, r.waits
        );
        bad.extend(
            rank_failures(&r)
                .into_iter()
                .map(|b| format!("{fps} fps: {b}")),
        );
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Each reason the sweep reads no row reaches `sweep_wait` and the
/// window's counts, and a frame that owes nothing records none.
#[test]
fn every_sweep_wait_is_recorded_and_counted() {
    let frame = |set: &dyn Fn(&mut Sampler)| {
        let (mut s, mut rec, _w) = table(500);
        let t = rec.began + Duration::from_secs(10);
        rec.began = t;
        rec.syscall = false;
        s.accrue(t);
        set(&mut s);
        s.slice(&rec, t);
        // Not late: the minimum batch applies.
        s.last_sweep = Some(t);
        s.sweep(&mut rec, t, &mut |_| Ok(Some([1.0, 0.0, 0.0])), || t);
        (s.sweep_wait(), s.sweep_waits)
    };
    let owed = |s: &mut Sampler| s.tiers[Tier::Positions.index()].credit = 500.0;
    // Nothing owed: no reason, whatever else holds.
    let (why, counts) = frame(&|s| s.tiers[Tier::Positions.index()].credit = 0.0);
    assert_eq!((why, counts), (None, [0; 5]));
    let (why, counts) = frame(&|s| {
        s.tiers[Tier::Positions.index()].credit = 0.0;
        s.sub_attitude = true;
        s.sub_slots = vec![0, 1, 2];
        s.tiers[Tier::Subscribed.index()].credit = 3.0;
    });
    assert_eq!(
        (why, counts),
        (None, [0; 5]),
        "the subscribed pump, nothing owed"
    );
    type Set<'a> = &'a dyn Fn(&mut Sampler);
    let cases: [(SweepWait, Set); 6] = [
        (SweepWait::Subscribed, &|s| {
            owed(s);
            s.sub_attitude = true;
            s.sub_slots = vec![0, 1, 2];
            s.tiers[Tier::Subscribed.index()].credit = 3.0;
        }),
        // A row of 1 µs: the frame's 27 µs buy fewer than 64.
        (SweepWait::MinBatch, &|s| {
            owed(s);
            s.sweep_row_us = 1.0;
        }),
        // A fixed part no saving reaches.
        (SweepWait::Fund, &|s| {
            owed(s);
            s.sweep_batch_us = 1000.0;
        }),
        // Rows of 20 µs: the savings buy five, the slice less the repayment
        // none, the whole slice one.
        (SweepWait::Debt, &|s| {
            owed(s);
            s.sweep_row_us = 20.0;
            s.sweep_fund = 100.0;
            s.budget.debt = 1000.0;
        }),
        // Rows of 30 µs and no debt: the savings buy three, the slice none.
        (SweepWait::Slice, &|s| {
            owed(s);
            s.sweep_row_us = 30.0;
            s.sweep_fund = 100.0;
        }),
        // Rows of 60 µs in debt: the slice would pay none even without the
        // repayment, so the debt is not to blame.
        (SweepWait::Slice, &|s| {
            owed(s);
            s.sweep_row_us = 60.0;
            s.sweep_fund = 100.0;
            s.budget.debt = 1000.0;
        }),
    ];
    // A slice held under a row by its cap reads as the savings: they stop at
    // what a frame can reach, which the same cap bounds.
    let (why, _) = frame(&|s| {
        owed(s);
        s.sweep_row_us = 25.0;
        s.sweep_fund = 100.0;
        s.budget.debt = 1000.0;
        s.close_us = 230.0;
    });
    assert_eq!(why, Some(SweepWait::Fund), "capped slice");
    for (want, set) in cases {
        let (why, counts) = frame(set);
        assert_eq!(why, Some(want));
        let mut expect = [0; 5];
        expect[want as usize] = 1;
        assert_eq!(counts, expect, "{want:?}");
    }
}

/// Births go before a running enumeration (the enumeration-rank ruling):
/// with both waiting and the balance paying a batch, the pump's first batch
/// is births; with no birth waiting, it is the enumeration.
#[test]
fn births_go_before_a_running_enumeration() {
    let first = |births: usize| {
        let (mut s, mut rec, _w) = table(50);
        let t = rec.began + Duration::from_secs(10);
        rec.began = t;
        rec.syscall = false;
        s.accrue(t);
        s.enumeration = Some(1);
        s.set_pending(births, 0);
        s.maintenance_us = 250.0;
        s.slice(&rec, t);
        assert!(s.begin(&rec, t).sample);
        let mut slots = Vec::new();
        s.plan(&mut rec, || t, &mut slots).map(|p| p.tier)
    };
    assert_eq!(first(5), Some(Tier::Births));
    assert_eq!(first(0), Some(Tier::Enumeration));
}

/// The births' and the enumeration's balance pays their own time, below
/// the −1,000 µs floor if need be, down to the debt's bound; past it the
/// time is forgiven and counted. None of it reaches the row tiers' debt.
/// The floor stops the scale's surcharge.
#[test]
fn the_balance_pays_its_own_time_past_the_floor_and_down_to_its_bound() {
    let (mut s, rec, _w) = table(50);
    let t = rec.began + Duration::from_secs(10);
    let mut rec = rec;
    rec.began = t;
    rec.syscall = false;
    s.slice(&rec, t);
    s.budget.debt = 0.0;
    // A step of 1,140 µs from a balance of 69 µs.
    s.maintenance_us = 69.0;
    s.maintenance_paid = 0.0;
    s.pay_maintenance(1140.0, 1140.0);
    assert!(
        (s.maintenance_us + 1071.0).abs() < 1e-9,
        "{}",
        s.maintenance_us
    );
    assert_eq!(s.maintenance_paid, 1140.0);
    // The frame took the step's time: none of it is the row tiers' debt.
    let end = t + Duration::from_micros(1140);
    s.end_frame(&mut rec, end);
    assert_eq!(s.debt_us(), 0.0, "the step reached the debt");
    // The scale's surcharge stops at the floor; the time itself does not.
    s.maintenance_us = -900.0;
    s.pay_maintenance(50.0, 300.0);
    assert_eq!(s.maintenance_us, -1000.0);
    s.maintenance_us = -990.0;
    s.pay_maintenance(50.0, 300.0);
    assert_eq!(s.maintenance_us, -1040.0);
    // A stall of 30 ms inside a step: the balance stops at the debt's
    // bound, one second's budget, and the rest is forgiven.
    s.maintenance_us = 0.0;
    s.pay_maintenance(30_000.0, 30_000.0);
    assert_eq!(s.maintenance_us, -3000.0);
    assert_eq!(s.window.maintenance_forgiven_us, 27_000.0);
    // Under an `overhead_share` of 0.1 % the bound is the floor's 1,000 µs.
    rec.share = 0.0005;
    s.slice(&rec, end);
    s.maintenance_us = 0.0;
    s.pay_maintenance(5_000.0, 5_000.0);
    assert_eq!(s.maintenance_us, -1000.0);
}

/// A maintenance-only pump's call is charged to the balance without the
/// commanded work inside it, once: work the driver also excused out of the
/// call is not taken off twice, and work it only counted as commanded, as
/// a settled handler, is taken off.
#[test]
fn commanded_work_inside_a_maintenance_pump_call_is_left_out_once() {
    let call = |excused: bool| {
        let (mut s, mut rec, _w) = table(50);
        let t = rec.began + Duration::from_secs(10);
        rec.began = t;
        rec.syscall = false;
        s.slice(&rec, t);
        s.gate(&rec, t);
        // 23 µs of call and 40 µs of a handler before the pump.
        let handler = Duration::from_micros(40);
        s.excuse_commanded(handler);
        if excused {
            s.excuse(handler);
        }
        s.begin(&rec, t + Duration::from_micros(63));
        s.pump_call_us
    };
    assert!((call(true) - 23.0).abs() < 1e-6, "{}", call(true));
    assert!((call(false) - 23.0).abs() < 1e-6, "{}", call(false));
}

/// At a scale below 1 the gate weighs the births' step when births wait,
/// even while an enumeration runs (spec/faults.md): with births cheap and
/// the enumeration dear, a pump that the budget pays only for a birth is
/// worth its call.
#[cfg(feature = "faults")]
#[test]
fn below_scale_one_the_gate_weighs_the_births_step_first() {
    let gate = |births: usize| {
        let (mut s, mut rec, _w) = table(50);
        let t = rec.began + Duration::from_secs(10);
        rec.began = t;
        rec.syscall = false;
        s.set_direct(false);
        s.set_scale(0.1).unwrap();
        s.enumeration = Some(1);
        s.set_pending(births, 0);
        s.maintenance_us = 250.0;
        s.tiers[Tier::Births.index()].cost = 1.0;
        s.tiers[Tier::Enumeration.index()].cost = 1000.0;
        (s.xcall_us, s.batch_us, s.close_us, s.close_dev_us) = (0.0, 0.0, 0.0, 0.0);
        s.budget.debt = 100.0;
        s.slice(&rec, t);
        s.gate(&rec, t)
    };
    assert!(gate(5), "births wait: the birth's step is weighed");
    assert!(!gate(0), "no birth: the enumeration's step is weighed");
}

/// A 30 ms stall inside one `coalition.getGroups` step during an
/// enumeration, at k = 1 with the LIVE costs (coordinator's condition on the
/// balance's bound): the balance stops at its bound, one second's budget, and
/// forgives the rest; births resume within the time the balance takes to
/// earn that bound back, about 2.4 s at 110 fps (3,000 µs at
/// 0.5 × (27.3 − 1.5 − 3) µs a frame), so no birth born from 5 s before the
/// stall to 10 s after it waits over 4 s (the bound, the run's 1 s steps and
/// half a second); positions keep their ceiling and median.
#[test]
fn a_stall_inside_an_enumeration_step_is_forgiven_and_births_resume() {
    let mut bad = Vec::new();
    for fps in [110.0, 56.0, 25.0] {
        let r = enum_rank_run(1.0, 120.0, fps, true);
        let Some(at) = r.stall_s else {
            panic!(
                "{fps} fps: no dear step took the stall; spans {:?}",
                r.spans
            );
        };
        let near = r
            .birth_log
            .iter()
            .filter(|(born, _)| (at - 5.0..=at + 10.0).contains(born))
            .map(|&(_, wait)| wait)
            .fold(0.0f64, f64::max);
        eprintln!(
            "{fps} fps: stall at {at} s, forgave {:.0} µs, worst birth near it {near} s",
            r.maintenance_forgiven_us
        );
        if !(26_000.0..=30_000.0).contains(&r.maintenance_forgiven_us) {
            bad.push(format!(
                "{fps} fps: the balance forgave {} µs",
                r.maintenance_forgiven_us
            ));
        }
        if near > 4.0 {
            bad.push(format!("{fps} fps: a birth near the stall waited {near} s"));
        }
        bad.extend(
            rank_failures(&r)
                .into_iter()
                .map(|b| format!("{fps} fps: {b}")),
        );
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// What [`no_row_run`] saw.
struct NoRowRun {
    /// Each 10 s window's agent share and the balance's forgiven time, µs.
    windows: Vec<(f64, f64)>,
    /// The sampler's report windows from the fill on, as [`Run::windows`].
    pump_windows: Vec<(f64, u64, f64, f64, u64)>,
    /// Each enumeration's begin and end, seconds from the measure's start.
    spans: Vec<(f64, Option<f64>)>,
    /// The lowest balance seen at the end of a 1 s step, µs, printed only:
    /// the balance stops at −`L`, and `maintenance_forgiven_us` 0 is what
    /// shows it never reached it.
    lowest_us: f64,
    /// 1 s steps that ended with a row tier owing rows.
    owed_steps: usize,
    /// The second in which the injected stall happened, if one was asked for.
    stall_s: Option<f64>,
}

/// 2,000 statics and no unit or airbase, with the LIVE costs of
/// [`enum_rank_run`]: `coalition.getGroups` steps of 687 and 1,140 µs in
/// turn, or of `step_us` each when set, a birth 37 µs, the call 23 µs, a
/// batch's fixed part 20 µs. The vitals and warehouse periods
/// are out of reach, so no row tier owes rows: at the default 5 s, 2,000
/// statics owe vitals on nearly every frame (145 of 150 steps ended owing
/// them), which hides the case. The fill resolves the 2,000 births; then
/// `secs` seconds at k = 1 in 1 s steps, judged in 10 s windows.
fn no_row_run(fps: f64, secs: f64, step_us: Option<f64>, stall: bool) -> NoRowRun {
    no_row_run_with(fps, secs, step_us, stall, 23.0)
}

/// [`no_row_run`] with the cross-state call costing `call_us`.
fn no_row_run_with(
    fps: f64,
    secs: f64,
    step_us: Option<f64>,
    stall: bool,
    call_us: f64,
) -> NoRowRun {
    let mut pump_windows = Vec::new();
    let rates = Rates {
        vitals_s: 1e9,
        warehouse_s: 1e9,
        ..Rates::default()
    };
    let mut s = Sampler::new(rates, 0.07);
    let mut rec = Rec::new(0.003, 1e6 / fps);
    let mut w = world(0, 2000, 0);
    w.sweep = Some((15.0, 0.21));
    w.batch_us = 20.0;
    w.enum_step_us = Some(step_us.unwrap_or(687.0));
    w.enum_step_alt = Some(step_us.unwrap_or(1140.0));
    w.birth_us = Some(37.0);
    w.close_us = 6.0;
    let r = run_x(&mut s, &mut rec, &mut w, 60.0, fps, 165.0, call_us, 3.0);
    pump_windows.extend(r.windows.iter().copied());
    for _ in 0..240 {
        if w.births.is_empty() {
            break;
        }
        rec.began += Duration::from_secs_f64(1.0 / fps);
        let r = run_x(&mut s, &mut rec, &mut w, 1.0, fps, 165.0, call_us, 3.0);
        pump_windows.extend(r.windows.iter().copied());
    }
    assert!(w.births.is_empty(), "the fill did not resolve");
    w.enum_spans.clear();
    let start = rec.began + Duration::from_secs_f64(1.0 / fps);
    let since = |t: Instant| t.saturating_duration_since(start).as_secs_f64();
    let mut windows = Vec::new();
    // The reports come at the sampler's own 10 s windows, which these do
    // not match: the forgiven time is the reports' sum and the open
    // window's count, taken at each window's end.
    let (mut share, mut reported, mut before) = (0.0, 0.0, 0.0);
    let (mut lowest_us, mut owed_steps, mut stall_s) = (f64::INFINITY, 0, None);
    for i in 0..secs as usize {
        rec.began += Duration::from_secs_f64(1.0 / fps);
        if stall && i == 10 {
            w.enum_stall = Some(30_000.0);
        }
        let armed = w.enum_stall.is_some();
        let r = run_x(&mut s, &mut rec, &mut w, 1.0, fps, 165.0, call_us, 3.0);
        pump_windows.extend(r.windows.iter().copied());
        if armed && w.enum_stall.is_none() {
            stall_s = Some(i as f64);
        }
        share += r.share / 10.0;
        reported += r.maintenance_forgiven_us;
        lowest_us = lowest_us.min(s.maintenance_us);
        owed_steps += usize::from(s.rows_owed());
        if i % 10 == 9 {
            let total = reported + s.window.maintenance_forgiven_us;
            windows.push((share, total - before));
            (share, before) = (0.0, total);
        }
    }
    NoRowRun {
        pump_windows,
        windows,
        spans: w
            .enum_spans
            .iter()
            .map(|&(b, e)| (since(b), e.map(since)))
            .collect(),
        lowest_us,
        owed_steps,
        stall_s,
    }
}

/// The no-row-owed runs' length, s: at 56 fps with 2,000 µs steps the
/// second enumeration ends about 152 s in, and the check needs a finished
/// pair of them.
const NO_ROW_SECS: f64 = 210.0;

/// What the no-row-owed ruling's pass finds wrong in a run.
fn no_row_failures(r: &NoRowRun) -> Vec<String> {
    let mut bad = Vec::new();
    // The stall window is judged apart.
    let stall_w = r.stall_s.map(|s| (s / 10.0) as usize);
    for (i, &(share, forgiven)) in r.windows.iter().enumerate() {
        // The tolerance is the carry across a window's edges: a window may
        // spend the balance the one before it earned, at most its 250 µs
        // cap, and the 150 µs credit the debt keeps: 400 µs in 10 s is
        // 0.004 %, 1.3 % of the 0.3 % target. 2 % is the bound the other
        // share tests here use.
        let mean = share - forgiven / 10e6;
        if mean > 0.003 * 1.02 {
            bad.push(format!("window {i}: share {mean} without forgiven time"));
        }
        if Some(i) == stall_w {
            // The stall is DCS's time; the balance forgives what passes its
            // bound and nothing in any other window.
            if !(20_000.0..=30_000.0).contains(&forgiven) {
                bad.push(format!("window {i}: the stall forgave {forgiven} µs"));
            }
        } else {
            if forgiven != 0.0 {
                bad.push(format!("window {i}: the balance forgave {forgiven} µs"));
            }
            if share > 0.003 * 1.02 {
                bad.push(format!("window {i}: share {share}"));
            }
        }
    }
    // The case holds only while no row is owed.
    if r.owed_steps > 0 {
        bad.push(format!("{} steps ended owing rows", r.owed_steps));
    }
    if r.spans.len() < 2 {
        bad.push(format!("enumerations {:?}", r.spans));
    }
    for (i, &(_, e)) in r.spans.iter().enumerate() {
        if e.is_none() && i + 1 < r.spans.len() {
            bad.push(format!("enumeration {i} did not end: {:?}", r.spans));
        }
    }
    // Each ends within the period plus its own duration of the last one's
    // `ENUM_BEGIN`, and a second for the run's 1 s steps: its end less its
    // duration, its begin, is at most 61 s after the last one's. At least one
    // such pair has ended, so the check judges a finished enumeration.
    let mut judged = 0;
    for pair in r.spans.windows(2) {
        let ((b0, _), (b1, e1)) = (pair[0], pair[1]);
        if let Some(e1) = e1 {
            judged += 1;
            if e1 - b0 > 60.0 + (e1 - b1) + 1.0 {
                bad.push(format!("enumeration ended late: {:?}", r.spans));
            }
        }
    }
    if judged == 0 {
        bad.push(format!("no finished enumeration to judge: {:?}", r.spans));
    }
    bad
}

/// The no-row-owed rulings (2026-11-15): with no row tier owing rows, births
/// and the enumeration take a batch only while their balance is at or above
/// 0 (`maintenance_pays`), so every 10 s window keeps `overhead_share`, the
/// balance forgives nothing and the enumeration keeps its period, at the
/// LIVE costs and with 2,000 µs maintenance pumps, at 110 and 56 fps.
#[test]
fn maintenance_with_no_row_owed_keeps_the_share() {
    let mut bad = Vec::new();
    for fps in [110.0, 56.0] {
        for step in [None, Some(2000.0)] {
            let r = no_row_run(fps, NO_ROW_SECS, step, false);
            eprintln!(
                "{fps} fps, step {step:?}: windows {:?}\nspans {:?}; lowest {:.0} µs; owed steps {}",
                r.windows, r.spans, r.lowest_us, r.owed_steps
            );
            bad.extend(
                no_row_failures(&r)
                    .into_iter()
                    .map(|b| format!("{fps} fps, step {step:?}: {b}")),
            );
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// A 30 ms stall inside one enumeration step with no row owed: the balance
/// forgives what passes its bound in the stall's window only.
#[test]
fn a_stall_with_no_row_owed_is_forgiven_in_its_window_only() {
    let mut bad = Vec::new();
    for fps in [110.0, 56.0] {
        let r = no_row_run(fps, NO_ROW_SECS, None, true);
        eprintln!(
            "{fps} fps: stall at {:?} s; windows {:?}\nspans {:?}",
            r.stall_s, r.windows, r.spans
        );
        if r.stall_s.is_none() {
            bad.push(format!("{fps} fps: no dear step took the stall"));
        }
        bad.extend(
            no_row_failures(&r)
                .into_iter()
                .map(|b| format!("{fps} fps: {b}")),
        );
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// The sampler's host time for two minutes of the attitude case at 2,000
/// rows (110 fps, k = 1), the best of five runs, to compare two trees:
/// `cargo test --release -p nanoprobe-agent-link --no-default-features --lib
/// -- --ignored --nocapture host_time`.
#[test]
#[ignore = "a benchmark, run by hand"]
fn host_time_of_the_attitude_case() {
    let mut best = f64::MAX;
    for _ in 0..5 {
        let mut s = Sampler::new(Rates::default(), 0.07);
        let mut rec = Rec::new(0.003, 1e6 / 110.0);
        let mut w = world(1960, 40, 20);
        w.sweep = Some((15.0, 0.6));
        halt_four_in_five(&mut w);
        w.batch_us = 20.0;
        w.enum_step_us = Some(687.0);
        w.close_us = 6.0;
        s.set_campaign(1);
        for i in 1..=20u64 {
            w.objects.get_mut(&(1000 + i)).unwrap().name = unit_name(i);
        }
        run_x(&mut s, &mut rec, &mut w, 1.0, 110.0, 165.0, 23.0, 3.0);
        s.subscribe(1.0, true, &(1..=20).collect::<Vec<_>>());
        let t = std::time::Instant::now();
        run_x(&mut s, &mut rec, &mut w, 120.0, 110.0, 165.0, 23.0, 3.0);
        best = best.min(t.elapsed().as_secs_f64());
    }
    eprintln!(
        "host time: {:.1} ms for 13,200 frames, {:.2} µs a frame",
        best * 1e3,
        best * 1e6 / 13_200.0
    );
}

/// The pump bound of the 2026-11-15 ruling on live row costs, in every
/// report window: pumps a second at most 5 + W / (3 × the measured call),
/// W the pumps' batch time a second. Every pump past 5 a second carries at
/// least three calls' worth of work. Each window is its seconds, pumps,
/// `pump_work_us` and `xcall_seen_us`; there must be one.
fn assert_pump_windows(what: &str, windows: &[(f64, u64, f64, f64, u64)]) -> (f64, f64) {
    assert!(!windows.is_empty(), "{what}: no report windows");
    assert_few_empty_pumps(what, windows);
    let (worst, over) = pump_windows(windows);
    assert!(over.is_empty(), "{what}: over the pump bound: {over:?}");
    worst
}

/// At most 1 % of the pumps over `windows` planned no row (the ruling on
/// live row costs keeps the 2026-11-14 bound).
fn assert_few_empty_pumps(what: &str, windows: &[(f64, u64, f64, f64, u64)]) {
    let pumps: u64 = windows.iter().map(|w| w.1).sum();
    let empty: u64 = windows.iter().map(|w| w.4).sum();
    assert!(
        empty * 100 <= pumps,
        "{what}: {empty} of {pumps} pumps planned no row"
    );
}

/// Each window's pumps a second and its bound; returns the window nearest
/// its bound (rate, bound) and every window past it, (rate, bound, pump work
/// in µs, seconds).
#[allow(clippy::type_complexity, reason = "test-only figures")]
fn pump_windows(windows: &[(f64, u64, f64, f64, u64)]) -> ((f64, f64), Vec<(f64, f64, f64, f64)>) {
    let mut worst: Option<(f64, f64)> = None;
    let mut over = Vec::new();
    for &(window_s, pumps, work_us, call_us, _) in windows {
        let rate = pumps as f64 / window_s;
        let bound = 5.0 + work_us / window_s / (3.0 * call_us.max(1.0));
        if rate > bound {
            over.push((rate, bound, work_us, window_s));
        }
        if worst.is_none_or(|(r, b)| rate - bound > r - b) {
            worst = Some((rate, bound));
        }
    }
    (worst.unwrap_or_default(), over)
}

/// The live tenth part at k = 1, by its live costs (LIVE, bundles of the
/// enum-rank and maint-fix runs, 2026-11-15): twenty rows subscribed with
/// their attitude at 32 µs a row, a 35 µs call, 100 frames a second, and
/// enumerations of 2,000 objects with a 687 µs `coalition.getGroups` step
/// in every 100 items.
fn attitude_live(offset: f64) {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e4);
    let mut w = world(1960, 40, 20);
    w.sweep = Some((15.0, 1.0));
    halt_four_in_five(&mut w);
    w.batch_us = 8.0;
    w.enum_step_us = Some(687.0);
    w.close_us = 2.0;
    w.tier_us[Tier::Subscribed.index()] = Some(32.0);
    w.tier_us[Tier::Vitals.index()] = Some(1.3);
    s.set_campaign(1);
    for i in 1..=20u64 {
        let o = w.objects.get_mut(&(1000 + i)).unwrap();
        o.name = unit_name(i);
    }
    run_x(&mut s, &mut rec, &mut w, 1.0, 100.0, 190.0, 35.0, 3.0);
    s.subscribe(1.0, true, &(1..=20).collect::<Vec<_>>());
    rec.began += Duration::from_nanos(10_000_000);
    run_x(
        &mut s,
        &mut rec,
        &mut w,
        60.0 + offset,
        100.0,
        190.0,
        35.0,
        3.0,
    );
    rec.began += Duration::from_nanos(10_000_000);
    let what = format!("live attitude costs, offset {offset} s");
    let (due, swept) = (s.vitals_due, s.vitals_swept);
    let (mut pumps, mut share, mut sub_rows, mut pos) = (0, 0.0f64, 0u64, 0.0);
    let (mut empty, mut reports) = (0u64, Vec::new());
    let (mut readings, mut warehouse) = (Vec::new(), 0.0f64);
    let mut steps = w.enum_steps;
    // Sweep waits for the subscribed pump in 5 s steps with no enumeration:
    // the hold still works where it is meant to.
    let mut held_outside = 0;
    w.reads = Some(Reads::default());
    let start = rec.began;
    for _ in 0..24 {
        let spans = w.enum_spans.len();
        let quiet = s.enumeration().is_none();
        w.waits = [0; 5];
        let r = run_x(&mut s, &mut rec, &mut w, 5.0, 100.0, 190.0, 35.0, 3.0);
        rec.began += Duration::from_nanos(10_000_000);
        if quiet && s.enumeration().is_none() && w.enum_spans.len() == spans {
            held_outside += w.waits[SweepWait::Subscribed as usize];
        }
        pumps += r.pumps;
        empty += r.empty_pumps;
        reports.extend(r.windows.iter().copied());
        share += r.share / 24.0;
        sub_rows += r.tier_rows[Tier::Subscribed.index()];
        pos += rec.periods[0] / 24.0;
        readings.push(rec.periods[1]);
        warehouse = r.samples.iter().map(|p| p[2]).fold(warehouse, f64::max);
        // A frame passes 250 µs only with a dear enumeration step in it:
        // one `coalition.getGroups`, a single DCS call ("Tiers").
        let dear = w.enum_steps - steps;
        steps = w.enum_steps;
        assert!(
            r.over_250 as u64 <= dear,
            "{what}: {} frames over 250 µs with {dear} dear steps",
            r.over_250
        );
    }
    // Enum-rank item 4: in every 10 s window the moving rows' largest gap
    // between two position reads is at most 1.25 s and the median 1.05 s.
    // A window in which an enumeration ended is held to 2 s instead: the
    // subscribed rows fall behind during an enumeration, and once it ends
    // the sweep waits for their pump again, for about 0.7 s at these costs
    // (1.6-1.7 s gaps, an open item of the live-cost ruling).
    let ends: Vec<usize> = w
        .enum_spans
        .iter()
        .filter_map(|&(_, e)| e)
        .filter(|&e| e > start)
        .map(|e| (e.saturating_duration_since(start).as_secs_f64() / 10.0) as usize)
        .collect();
    let reads = w.reads.take().unwrap();
    let mut windows: Vec<Vec<f64>> = vec![Vec::new(); 12];
    for (t, gap, object) in reads.gaps {
        let moving = w.objects.get(&object).is_some_and(|o| o.speed > 0.0);
        let i = (t.saturating_duration_since(start).as_secs_f64() / 10.0) as usize;
        if let (true, Some(b)) = (moving, windows.get_mut(i)) {
            b.push(gap);
        }
    }
    for (i, mut g) in windows.into_iter().enumerate() {
        g.sort_by(f64::total_cmp);
        let max = g.last().copied().unwrap_or(f64::INFINITY);
        let median = g.get(g.len() / 2).copied().unwrap_or(f64::INFINITY);
        // The gap that ends a window may have begun in the one before.
        let ended = ends.contains(&i) || ends.contains(&i.wrapping_sub(1));
        let limit = if ended { 2.0 } else { 1.25 };
        assert!(
            max <= limit && median <= 1.05,
            "{what}: window {i}, largest gap {max:.2} s, median {median:.2} s"
        );
    }
    // A vitals pass can wait for an enumeration, and a reading shows the
    // wait ("Achieved period"): up to 25 s here, where the subscribed rows
    // and the enumeration share the pumps and an enumeration takes 15-16 s.
    // The band is judged as a rate; the readings' bound is six vitals
    // periods, so a pass that waits for two enumerations, over 60 s, still
    // fails.
    let rate = assert_vitals_band_within(
        &what,
        s.vitals_due - due,
        s.vitals_swept - swept,
        &mut readings,
        6.0 * Rates::default().vitals_s,
    );
    // The subscribed period from rows a second: 20 rows over 120 s. A
    // partial batch at either end of the measure moves it by one batch,
    // about 0.2 % of the rows, so the band's upper edge allows 0.5 %.
    let sub = 20.0 * 120.0 / sub_rows.max(1) as f64;
    eprintln!(
        "{what}: {:.2} pumps a second, vitals {rate:.2} s, subscribed {sub:.3} s, \
         positions {pos:.2} s, warehouses at most {warehouse:.1} s, share {share:.5}, \
         subscribed holds outside enumerations {held_outside}, empty pumps {empty}",
        pumps as f64 / 120.0
    );
    assert!(
        (0.995..=1.206).contains(&sub),
        "{what}: subscribed period {sub}"
    );
    assert!((0.9..=1.2).contains(&pos), "{what}: positions {pos}");
    let target = Rates::default().warehouse_s;
    assert!(
        warehouse <= 2.0 * target,
        "{what}: warehouses {warehouse} s"
    );
    assert!(share <= 0.003, "{what}: share {share}");
    assert!(
        held_outside > 0,
        "{what}: no subscribed hold outside enumerations"
    );
    // A report every 10 s: 11 or 12 in 120 s.
    assert!(
        reports.len() >= 11,
        "{what}: {} report windows",
        reports.len()
    );
    // The bound, and at most 1 % of the pumps planning no row.
    assert_pump_windows(&what, &reports);
}

/// The tenth part at k = 1 with live costs (2026-11-15 ruling on live row
/// costs): with subscribed attitude rows at 32 µs the pump comes about eight
/// times a second, within the pump bound, and every tier holds its target;
/// the mark's fixed clock keeps vitals in its band.
#[test]
fn with_live_attitude_costs_every_tier_holds_and_the_pump_bound_holds() {
    for offset in BAND_OFFSETS_S {
        attitude_live(offset);
    }
}

/// The pump bound at live costs (2026-11-15 ruling on live row costs) with
/// the 35 µs call: the 2,000-birth fill and the enumerations after it
/// ([`enum_rank_run`]), maintenance with no row owed ([`no_row_run`]), and
/// the 2,000-object enumeration at 10 µs an item.
#[test]
fn at_live_costs_the_fill_the_enumeration_and_no_row_owed_keep_the_pump_bound() {
    for fps in [56.0, 110.0] {
        let r = enum_rank_run_with(1.0, 120.0, fps, false, 35.0);
        // During the fill at 110 frames a second a window can pass the
        // bound by under 0.5 % (15.69 against 15.67): a birth batch planned
        // for fewer rows than three calls' worth, when few rows are owed.
        // An open item of the live-cost ruling; held at 2 % here.
        assert!(
            !r.pump_windows.is_empty(),
            "fill and enumerations: no report windows"
        );
        assert_few_empty_pumps(
            &format!("fill and enumerations, {fps} fps"),
            &r.pump_windows,
        );
        let ((rate, bound), over) = pump_windows(&r.pump_windows);
        eprintln!(
            "fill and enumerations, {fps} fps: nearest its bound {rate:.2} pumps a second, \
             bound {bound:.2}; over it {over:.2?}"
        );
        for &(rate, bound, _, _) in &over {
            assert!(
                rate <= 1.02 * bound,
                "fill and enumerations, {fps} fps: {rate:.2} pumps a second, bound {bound:.2}"
            );
        }
        let r = no_row_run_with(fps, NO_ROW_SECS, None, false, 35.0);
        let (rate, bound) =
            assert_pump_windows(&format!("no row owed, {fps} fps"), &r.pump_windows);
        eprintln!(
            "no row owed, {fps} fps: nearest its bound {rate:.2} pumps a second, bound {bound:.2}"
        );
    }
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 100.0);
    let mut w = world(1960, 40, 20);
    w.sweep = Some((1.5, 0.7));
    w.batch_us = 7.0;
    w.close_us = 3.0;
    w.enum_item_us = Some(10.0);
    w.enum_step_us = Some(570.0);
    halt_four_in_five(&mut w);
    let mut windows = run_x(&mut s, &mut rec, &mut w, 120.0, 100.0, 185.0, 35.0, 2.2).windows;
    windows.extend(run_x(&mut s, &mut rec, &mut w, 240.0, 100.0, 185.0, 35.0, 2.2).windows);
    let (rate, bound) = assert_pump_windows("2,000-object enumeration", &windows);
    eprintln!(
        "2,000-object enumeration: nearest its bound {rate:.2} pumps a second, bound {bound:.2}"
    );
}

/// At a tenth of the slice with live costs (2026-11-15 ruling on live row
/// costs, item 3): the subscribed rows with attitude at 32 µs a row and the
/// 35 µs call keep reading rows across an enumeration, and keep at least the
/// positions' ratio of their k = 1 rows a second. The lone-row rule bounds
/// their absolute keep, which is printed: a tenth of the budget is under two
/// such rows.
#[cfg(feature = "faults")]
#[test]
fn at_a_tenth_with_live_attitude_costs_subscribed_rows_keep_the_rank() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e4);
    let mut w = world(1960, 40, 20);
    w.sweep = Some((15.0, 1.0));
    halt_four_in_five(&mut w);
    w.batch_us = 8.0;
    w.enum_step_us = Some(687.0);
    w.close_us = 2.0;
    w.tier_us[Tier::Subscribed.index()] = Some(32.0);
    w.tier_us[Tier::Vitals.index()] = Some(1.3);
    s.set_campaign(1);
    for i in 1..=20u64 {
        let o = w.objects.get_mut(&(1000 + i)).unwrap();
        o.name = unit_name(i);
    }
    run_x(&mut s, &mut rec, &mut w, 1.0, 100.0, 190.0, 35.0, 3.0);
    s.subscribe(1.0, true, &(1..=20).collect::<Vec<_>>());
    rec.began += Duration::from_nanos(10_000_000);
    run_x(&mut s, &mut rec, &mut w, 60.0, 100.0, 190.0, 35.0, 3.0);
    rec.began += Duration::from_nanos(10_000_000);
    let full = run_x(&mut s, &mut rec, &mut w, 120.0, 100.0, 190.0, 35.0, 3.0);
    s.set_scale(0.1).unwrap();
    rec.began += Duration::from_nanos(10_000_000);
    // In 10 s steps over 300 s, in which an enumeration runs.
    let (mut pos, mut sub, mut quiet, mut enumerating) = (0u64, 0u64, 0usize, 0usize);
    let (mut pumps, mut empty) = (0u64, 0u64);
    for _ in 0..30 {
        enumerating += usize::from(s.enumeration().is_some());
        let r = run_x(&mut s, &mut rec, &mut w, 10.0, 100.0, 190.0, 35.0, 3.0);
        rec.began += Duration::from_nanos(10_000_000);
        pos += r.tier_rows[Tier::Positions.index()];
        pumps += r.pumps as u64;
        empty += r.empty_pumps;
        let rows = r.tier_rows[Tier::Subscribed.index()];
        sub += rows;
        quiet += usize::from(rows == 0);
    }
    assert!(enumerating > 0, "no enumeration ran at a tenth");
    let ratio = |tenth: u64, full: u64| tenth as f64 / 300.0 / (full as f64 / 120.0);
    let pos = ratio(pos, full.tier_rows[Tier::Positions.index()]);
    let sub = ratio(sub, full.tier_rows[Tier::Subscribed.index()]);
    eprintln!(
        "at a tenth with live costs: subscribed keep {sub:.2}, positions {pos:.2}; \
         an enumeration ran in {enumerating} of 30 steps; {:.2} pumps a second, {empty} \
         planned no row",
        pumps as f64 / 300.0
    );
    assert_eq!(quiet, 0, "10 s steps in which no subscribed row was read");
    assert!(sub >= pos, "subscribed keep {sub}, positions {pos}");
}

/// The mark of a tier a pump could not afford (2026-11-15 ruling on live
/// row costs, item 1): it keeps the time it was first set, a later mark does
/// not restart it, it keeps the tier out of the pump's worth for the pump's
/// wait from then, and a planned row of the tier clears it.
#[test]
fn an_unaffordable_mark_lasts_the_pumps_wait_from_when_it_was_first_set() {
    let (mut s, rec, _w) = table(10);
    let t0 = rec.began + Duration::from_secs(10);
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    s.mark_unaffordable(Tier::Vitals, t0);
    // Pumps at 0.3 s and 0.6 s mark it again: the mark keeps t0.
    s.mark_unaffordable(Tier::Vitals, at(300));
    s.mark_unaffordable(Tier::Vitals, at(600));
    assert_eq!(s.unaffordable[Tier::Vitals.index()], Some(t0));
    assert!(s.marked_out(Tier::Vitals, at(900)));
    assert!(!s.marked_out(Tier::Vitals, at(1000)));
    assert!(
        !s.marked_out(Tier::Warehouses, at(900)),
        "another tier is not marked"
    );
    // In the pump's worth: vitals owes 100 rows at 1.3 µs, past three 35 µs
    // calls, and nothing else is owed; the last pump came at 0.6 s, so the
    // pump's 1 s wait is not what lets it in.
    s.tiers[Tier::Vitals.index()].credit = 100.0;
    s.tiers[Tier::Vitals.index()].cost = 1.3;
    s.xcall_seen = 35.0;
    s.last_pump = Some(at(600));
    assert!(!s.pump_worth(at(900)), "marked out until 1 s after t0");
    assert!(s.pump_worth(at(1000)), "back in the sum 1 s after t0");
    // A pump that again cannot afford it does not restart the expired mark.
    s.mark_unaffordable(Tier::Vitals, at(1200));
    assert_eq!(s.unaffordable[Tier::Vitals.index()], Some(t0));
    s.last_pump = Some(at(1200));
    assert!(s.pump_worth(at(1300)));
    // A planned row clears it, and the next mark takes its own time.
    s.tiers[Tier::Vitals.index()].credit = 5.0;
    s.tiers[Tier::Vitals.index()].cost = 1.0;
    s.sampling = true;
    let mut slots = Vec::new();
    let mut link = rec;
    link.began = at(1200);
    s.slice(&link, at(1200));
    s.begin(&link, at(1200));
    let plan = s.plan(&mut link, || at(1200), &mut slots);
    assert_eq!(plan.map(|p| p.tier), Some(Tier::Vitals));
    assert_eq!(s.unaffordable[Tier::Vitals.index()], None);
    s.mark_unaffordable(Tier::Vitals, at(1500));
    assert_eq!(s.unaffordable[Tier::Vitals.index()], Some(at(1500)));
}

/// A pump not wanted for the subscribed rows read with their attitude
/// reads none of them; one wanted for them reads them first (ruling on
/// live row costs, item 1).
#[test]
fn a_pump_not_wanted_for_the_attitude_rows_reads_none_of_them() {
    let plan_with = |credit: f64| {
        let (mut s, mut rec, _w) = table(10);
        let t = rec.began + Duration::from_secs(10);
        rec.began = t;
        rec.syscall = false;
        s.sub_attitude = true;
        s.sub_slots = (0..10).collect();
        s.tiers[Tier::Subscribed.index()].cost = 32.0;
        s.tiers[Tier::Subscribed.index()].credit = credit;
        s.tiers[Tier::Vitals.index()].credit = 5.0;
        s.tiers[Tier::Vitals.index()].cost = 1.0;
        s.xcall_seen = 35.0;
        s.slice(&rec, t);
        s.begin(&rec, t);
        let mut slots = Vec::new();
        let first = s.plan(&mut rec, || t, &mut slots).map(|p| p.tier);
        (s.sub_wanted(), first)
    };
    // Two rows owed, under a batch's worth (four at 32 µs against a 35 µs
    // call): the pump plans vitals, not the subscribed rows.
    let (wanted, first) = plan_with(2.0);
    assert!(!wanted);
    assert_eq!(first, Some(Tier::Vitals));
    // A batch's worth: the subscribed rows go first.
    let (wanted, first) = plan_with(4.0);
    assert!(wanted);
    assert_eq!(first, Some(Tier::Subscribed));
}

/// While births wait, or an enumeration is due or running, the sweep does
/// not wait for the subscribed rows' pump (ruling on positions held during
/// an enumeration, 2026-11-15); otherwise it does.
#[test]
fn the_sweep_waits_for_the_attitude_pump_only_without_births_or_an_enumeration() {
    let frame = |set: &dyn Fn(&mut Sampler)| {
        let (mut s, mut rec, _w) = table(500);
        let t = rec.began + Duration::from_secs(10);
        rec.began = t;
        rec.syscall = false;
        s.accrue(t);
        s.tiers[Tier::Positions.index()].credit = 500.0;
        s.sub_attitude = true;
        s.sub_slots = vec![0, 1, 2];
        s.tiers[Tier::Subscribed.index()].credit = 3.0;
        // Savings and a cheap row: a sweep that is not held reads.
        s.sweep_row_us = 0.2;
        s.sweep_fund = 100.0;
        set(&mut s);
        s.slice(&rec, t);
        s.last_sweep = Some(t);
        let read = std::cell::Cell::new(0);
        s.sweep(
            &mut rec,
            t,
            &mut |_| {
                read.set(read.get() + 1);
                Ok(Some([1.0, 0.0, 0.0]))
            },
            || t,
        );
        (s.sweep_wait(), read.get())
    };
    let (why, read) = frame(&|_| {});
    assert_eq!((why, read), (Some(SweepWait::Subscribed), 0), "held");
    for (what, set) in [
        (
            "births wait",
            &(|s: &mut Sampler| s.births = 1) as &dyn Fn(&mut Sampler),
        ),
        ("an enumeration is due", &|s: &mut Sampler| {
            s.enum_due = true
        }),
        ("an enumeration runs", &|s: &mut Sampler| {
            s.enumeration = Some(1)
        }),
    ] {
        let (why, read) = frame(set);
        assert_ne!(why, Some(SweepWait::Subscribed), "{what}");
        assert!(read > 0, "{what}: the sweep read no row");
    }
}

/// A frame hands its commanded work to the link, for the frame tail, and
/// the next frame starts from none.
#[test]
fn a_frame_hands_its_commanded_work_to_the_link() {
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(0.003, 1e6 / 110.0);
    let t = Instant::now();
    rec.began = t;
    s.excuse_commanded(Duration::from_micros(300));
    s.end_frame(&mut rec, t + Duration::from_micros(400));
    assert!((rec.commanded - 300.0).abs() < 1e-9, "{}", rec.commanded);
    rec.began = t + Duration::from_millis(9);
    s.end_frame(
        &mut rec,
        t + Duration::from_millis(9) + Duration::from_micros(20),
    );
    assert_eq!(rec.commanded, 0.0);
}

/// At a share of 0.05 and 100 frames a second the slice's cap (244 µs), not
/// the gate's `reach` (about 500 µs), bounds what a frame has for the pump.
/// With the call at 54 µs and a batch's fixed part at 31 µs, as on the Linux
/// CI runner's sweep test, three of each pass that cap. Births that arrive
/// once the sampler has learned those costs must still get a pump within
/// 1,000 frames.
#[test]
fn births_get_a_pump_when_three_calls_and_batches_pass_the_slice_cap() {
    second_spawn(60, 54.0, 31.0, 10.0, Some(Regime::Lock));
}

/// The starvation band below the lock: with the call at 45 µs, three calls
/// and batches fit the cap only on frames with little fixed work. Every
/// birth of the second spawn still resolves within 1,000 frames.
#[test]
fn births_get_a_pump_in_the_starvation_band_below_the_lock() {
    second_spawn(60, 45.0, 31.0, 10.0, Some(Regime::Band));
}

/// Many positions owed while births wait: the host's sweep takes near half
/// the cap for them, in rows read and savings held, and the cap binds the
/// gate. The call's estimate then decays below its measured 54 µs, and the
/// gate's floor on the measured call decides when a pump opens. Every birth
/// still resolves, no frame passes 250 µs and the share holds.
#[test]
fn births_get_a_pump_beside_a_sweep_that_takes_half_the_cap() {
    let (s, after) = second_spawn(1000, 54.0, 31.0, 60.0, None);
    let cap = s.slice_cap();
    let figures = format!(
        "the sweep took {:.1} µs of a {cap:.1} µs cap on average, its savings {:.1} µs; \
         the call read as low as {:.2} µs, {:.2} µs at a pump for births, and ends at \
         {:.2} µs, measured {:.2} µs",
        after.sweep_hold_us,
        after.reserve_us,
        after.least_xcall_us,
        after.least_open_xcall_us,
        s.xcall_us,
        s.xcall_seen
    );
    assert!(after.sweep_hold_us >= 0.4 * cap, "{figures}");
    // Pumps for births open with the estimate decayed below the measured
    // call: the floor, not three calls, is what they pay.
    assert!(
        after.least_open_xcall_us < 0.75 * s.xcall_seen,
        "no pump with the estimate decayed: {figures}"
    );
}

/// A slow host beside a sweep that takes half the cap while births wait:
/// the call at 62 µs and a batch's fixed part at 60 µs put the gate's floor
/// above the half of the cap that the sweep leaves, so no frame leaves the
/// floor while the sweep takes its share. After a gate that shut for lack of
/// room, the next sweep holds room for the pump, and every birth resolves.
/// The floor stays within 0.8 of the cap, so no pump goes under the clamp.
#[test]
fn births_get_a_pump_on_a_slow_host_beside_a_sweep_that_takes_half_the_cap() {
    let (s, after) = second_spawn(1000, 62.0, 60.0, 300.0, None);
    let cap = s.slice_cap();
    let need = s.pump_need();
    let figures = format!(
        "the floor {need:.1} µs, the cap {cap:.1} µs, the sweep held {:.1} µs on average, \
         pumps {}",
        after.sweep_hold_us, after.pumps
    );
    // The regime: the floor passes what the sweep's half of the cap leaves.
    assert!(need > 0.5 * (cap - 2.0), "not the regime: {figures}");
    let clamped: u64 = after.reports.iter().map(|r| r.clamped_pumps).sum();
    assert_eq!(clamped, 0, "pumps under the clamp: {figures}");
}

/// A run for the gate's properties: the host's sweep at the CI runner's
/// costs, the call at `call_us`, a batch's fixed part at `batch_us`;
/// `births` new units at 20 s; with `checks`, a HIT each second from 20 to
/// 45 s; with `enumeration`, statics and airbases enumerated every so many
/// seconds at so many µs a step; with `attitude`, twenty units subscribed
/// with their attitude from the first second.
#[derive(Clone, Debug)]
struct WaitCase {
    share: f64,
    fps: f64,
    units: u64,
    call_us: f64,
    batch_us: f64,
    births: u64,
    checks: bool,
    enumeration: Option<(f64, f64)>,
    attitude: bool,
}

fn wait_case() -> impl Strategy<Value = WaitCase> {
    let quarter = SLICE_CAP_US / 4.0;
    (
        (
            prop_oneof![
                Just(0.001),
                Just(0.003),
                Just(0.01),
                Just(0.05),
                Just(0.1),
                Just(0.3)
            ],
            20.0f64..250.0,
            30u64..2000,
        ),
        (5.0..quarter, 0.0..quarter),
        (
            prop_oneof![Just(0u64), 1u64..300],
            any::<bool>(),
            proptest::option::of((5.0f64..60.0, prop_oneof![Just(10.0), Just(687.0)])),
            any::<bool>(),
        ),
    )
        .prop_map(
            |(
                (share, fps, units),
                (call_us, batch_us),
                (births, checks, enumeration, attitude),
            )| {
                WaitCase {
                    share,
                    fps,
                    units,
                    call_us,
                    batch_us,
                    births,
                    checks,
                    enumeration,
                    attitude,
                }
            },
        )
}

/// One second of a [`wait_run`].
#[derive(Clone, Copy, Debug)]
struct WaitSecond {
    /// Positions the host's sweep read.
    swept: u64,
    pumps: usize,
    /// At the second's end: births pending, and whether an urgent check
    /// waits.
    births: usize,
    urgent: bool,
    /// Frames on which the sweep owed rows and read none, by why, in
    /// [`SweepWait`]'s order.
    waits: [u64; 5],
}

/// One run of a [`WaitCase`] for 50 s. Returns the sampler, its frames, and
/// its seconds.
fn wait_run(c: &WaitCase) -> (Sampler, WaitFrames, Vec<WaitSecond>) {
    wait_run_for(c, false, 50)
}

/// A [`wait_run`] for `seconds`, under release 0.0's gate and planner with
/// `main` (`Sampler::main_rule`).
fn wait_run_for(
    c: &WaitCase,
    main: bool,
    seconds_run: u64,
) -> (Sampler, WaitFrames, Vec<WaitSecond>) {
    let rates = Rates {
        enumeration_s: c.enumeration.map_or(3600.0, |(period, _)| period),
        ..Rates::default()
    };
    let mut s = Sampler::new(rates, 0.07);
    s.main_rule = main;
    let mut rec = Rec::new(c.share, 1e6 / c.fps);
    let (statics, airbases) = if c.enumeration.is_some() {
        (40, 5)
    } else {
        (0, 0)
    };
    let mut w = world(c.units, statics, airbases);
    w.sweep = Some((19.5, 14.7));
    w.batch_us = c.batch_us;
    w.close_us = 2.2;
    w.enum_step_us = c.enumeration.map(|(_, step)| step);
    w.tier_us[Tier::Subscribed.index()] = Some(32.0);
    let subscribed = c.units.min(20);
    if c.attitude {
        s.set_campaign(1);
        for i in 1..=subscribed {
            w.objects.get_mut(&(1000 + i)).unwrap().name = unit_name(i);
        }
    }
    let mut f = WaitFrames::default();
    let mut seconds = Vec::new();
    for i in 0..seconds_run {
        if i == 1 && c.attitude {
            s.subscribe(1.0, true, &(1..=subscribed).collect::<Vec<_>>());
        }
        if i == 20 {
            for n in c.units + 1..=c.units + c.births {
                w.spawn(1000 + n, object_kind::UNIT, format!("u{n}"), 5.0);
                s.birth_waits();
            }
        }
        if c.checks && (20..45).contains(&i) {
            s.watch(Some((1001 + i % c.units) as f64));
        }
        if i > 0 {
            rec.began += Duration::from_nanos((1e9 / c.fps) as u64);
        }
        let (swept, waits) = (w.swept, w.waits);
        let r = run_x(&mut s, &mut rec, &mut w, 1.0, c.fps, 46.0, c.call_us, 2.0);
        f.frames += r.frames;
        f.over += r.over_250_other;
        f.clamped += r.over_250_clamped;
        f.unmeasured += r.over_250_unmeasured;
        f.longest_us = f.longest_us.max(r.longest_us);
        seconds.push(WaitSecond {
            swept: w.swept - swept,
            pumps: r.pumps,
            births: w.births.len(),
            urgent: r.urgent_waiting,
            waits: std::array::from_fn(|k| w.waits[k] - waits[k]),
        });
    }
    (s, f, seconds)
}

/// The frames of a [`wait_run`]: all of them; those over 250 µs that were
/// neither the first pump before any call was measured, nor a pump under the
/// clamp, nor a batch for a tier not yet measured, nor a frame with a dear
/// enumeration step; those under the clamp; those with a batch for a tier not
/// yet measured; and the longest, µs.
#[derive(Debug, Default)]
struct WaitFrames {
    frames: usize,
    over: usize,
    clamped: usize,
    unmeasured: usize,
    longest_us: f64,
}

/// The gate's properties over `SURVEY_N` seeded cases (default 200), each
/// failure counted by kind with its first case; with `SURVEY_OUT`, every
/// case's kinds and figures go to that file; with `SURVEY_MAIN`, under
/// release 0.0's gate and planner (`Sampler::main_rule`). Run by hand, in
/// release:
/// `SURVEY_N=2000 cargo test -p nanoprobe-agent-link --lib --release
/// survey_the_gate -- --ignored --nocapture`.
#[test]
#[ignore = "a survey, run by hand"]
fn survey_the_gate() {
    use proptest::strategy::ValueTree;
    let n: usize = std::env::var("SURVEY_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(200);
    let main = std::env::var_os("SURVEY_MAIN").is_some();
    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
        rng_seed: proptest::test_runner::RngSeed::Fixed(20_261_120),
        ..ProptestConfig::default()
    });
    let mut kinds: std::collections::BTreeMap<&'static str, (usize, String)> = Default::default();
    let mut out = String::new();
    for i in 0..n {
        let c = wait_case().new_tree(&mut runner).unwrap().current();
        let (failures, figures) = wait_failures_under(&c, main);
        out.push_str(&format!("{i}\t{failures:?}\t{figures}\n"));
        for k in failures {
            let e = kinds
                .entry(k)
                .or_insert((0, figures.chars().take(700).collect()));
            e.0 += 1;
        }
    }
    if let Ok(path) = std::env::var("SURVEY_OUT") {
        std::fs::write(path, out).unwrap();
    }
    eprintln!("cases {n}");
    for (k, (count, example)) in kinds {
        eprintln!("{k}: {count}\n  {example}");
    }
}

/// The gate's properties on one [`wait_run`], as the kinds of failure found
/// and the run's figures: no pump waits for good, the sweep keeps reading,
/// and frames pass 250 µs only where they may.
fn wait_failures(c: &WaitCase) -> (Vec<&'static str>, String) {
    wait_failures_under(c, false)
}

/// [`wait_failures`], under release 0.0's gate and planner with `main`.
fn wait_failures_under(c: &WaitCase, main: bool) -> (Vec<&'static str>, String) {
    let (s, f, seconds) = wait_run_for(c, main, 50);
    // The table holds the statics an enumeration adds too: the figure is
    // its objects, against the units and births the case has.
    let figures = format!(
        "{c:?}: objects {}, units and births {}, frames {f:?}, floor {:.1} µs, fixed part \
         {:.1} µs, vitals row {:.1} µs, seconds 5 to 50 {:?}",
        s.len(),
        c.units + c.births,
        s.pump_need(),
        s.batch_us,
        s.tiers[Tier::Vitals.index()].cost,
        &seconds[5..]
    );
    let mut failures = Vec::new();
    // Births: every one resolves by the end, or the last 10 s cleared at a
    // rate that resolves the rest within 120 s. Where the births tier is
    // slow it may not be done in 30 s: at a share of 0.003, 75 frames a
    // second, 861 units, the call 13.9 µs and a batch's fixed part 51.6 µs,
    // 1 of 60 was pending at 30 s, where main's rule left 109 (host model);
    // at 0.003 and 206 frames a second a roster of 1,443 units resolves at
    // about 13 a second and is done by 90 s. A trickle of a few births in
    // 10 s with a thousand pending is a near-lock (case 1247: 1,212 pending,
    // about 2 every 8 s).
    let (then, last) = (seconds[39].births, seconds[49].births);
    if !(last == 0 || then.saturating_sub(last) * 12 >= last) {
        failures.push("births wait");
    }
    // Checks came until 45 s; the queue is empty by the end.
    if seconds[49].urgent {
        failures.push("an urgent check still waits");
    }
    // While births or checks wait, a pump comes in any 5 s running.
    if seconds[20..50].windows(5).any(|window| {
        window.iter().any(|w| w.births > 0 || w.urgent) && window.iter().all(|w| w.pumps == 0)
    }) {
        failures.push("5 s with no pump while work waited");
    }
    // The sweep reads positions in every 5 s running. A window in which it
    // waited mostly for the pump for the subscribed rows read with their
    // attitude (`SweepWait::Subscribed`, more than half of its waiting
    // frames) is the attitude-row hold, an open item shared with main,
    // counted apart. Not all of them: in the second the hold ends, the sweep
    // still waits a few dozen frames to save for its first batch
    // (`SweepWait::MinBatch`, `SweepWait::Slice`; host model, share 0.003,
    // 207 frames a second, 47 units: 162 frames for the pump, 44 saving).
    let held = |window: &[WaitSecond]| {
        let sub: u64 = window
            .iter()
            .map(|w| w.waits[SweepWait::Subscribed as usize])
            .sum();
        let all: u64 = window.iter().flat_map(|w| w.waits).sum();
        2 * sub > all
    };
    for window in seconds[5..50].windows(5) {
        if window.iter().all(|w| w.swept == 0) {
            if held(window) {
                if !failures.contains(&"5 s with no sweep, the attitude-row hold") {
                    failures.push("5 s with no sweep, the attitude-row hold");
                }
            } else {
                failures.push("5 s with no sweep");
                break;
            }
        }
    }
    // Outside the first pump, the clamp, a tier's first batch before its
    // cost is measured and a dear enumeration step (all first measurements
    // or counted apart), a frame passes 250 µs only when a pump's rows run
    // past its slice, as they do
    // under main's rule (host model: one frame at 252.8 µs under both rules
    // at a share of 0.003, 30 frames a second, the call at 62.5 µs). A
    // tenth of the owner's 1 % holds those few.
    if f.over as f64 > 0.001 * f.frames as f64 {
        failures.push("frames over 250 µs outside the clamp");
    }
    (failures, figures)
}

/// Survey case 1965 (seed 20261120): share 0.1, 109 frames a second, twenty
/// subscribed units at 32 µs a row, a batch's fixed part 11.1 µs, an
/// enumeration and no births. The subscribed tier's first batch, in the
/// second second, has one row and no two clock reads, while the row tiers
/// have not learned their fixed part: its cost is its time less the births'
/// and the enumeration's part, which the enumeration's batches taught by
/// then. Counted with their batch's first step, that part read 14.1 µs, the
/// row 29.0 µs, and the next batch planned six rows that ran its frame to
/// 258.7 µs. The planner's part leaves the first steps out; the gate's floor
/// keeps them, as a pump for births or the enumeration pays one at least.
/// The part is read after the first second, before the subscribed tier's
/// first batch: later, enumeration batches whose first clock read holds a
/// dear step every hundred items raise it (about 25 µs by 50 s).
#[test]
fn a_row_tiers_first_cost_leaves_out_the_enumerations_first_step() {
    let c = WaitCase {
        share: 0.1,
        fps: 108.764_721_371_082_17,
        units: 1494,
        call_us: 49.530_090_018_003_655,
        batch_us: 11.071_609_195_592_956,
        births: 0,
        checks: false,
        enumeration: Some((21.698_525_962_427_16, 10.0)),
        attitude: true,
    };
    let (early, _, _) = wait_run_for(&c, false, 1);
    let figures = format!(
        "after 1 s: the part without the first step {:.2} µs, with it {:.2} µs, \
         the case's real part {:.2} µs",
        early.maintenance_part_us, early.maintenance_batch_us, c.batch_us
    );
    assert!(
        (early.maintenance_part_us - c.batch_us).abs() <= 1.0,
        "{figures}"
    );
    assert!(early.maintenance_batch_us - c.batch_us > 2.0, "{figures}");
    let (_, f, _) = wait_run(&c);
    assert_eq!(f.over, 0, "frames {f:?}, {figures}");
}

/// Survey case 1216 (seed 20261120): share 0.1, 41 frames a second, an
/// urgent check each second from 20 to 45 s, an enumeration, and no row
/// batch between the checks. Each check's pump decayed the row tiers' fixed
/// part, which no batch then relearned: 46.4 µs fell to 36.1 µs, and the
/// enumeration's batches, planned with it, ran eight frames to 253.6 µs. A
/// pump with no row batch leaves the part as it is.
#[test]
fn a_pump_with_no_row_batch_leaves_the_fixed_part_as_it_is() {
    let c = WaitCase {
        share: 0.1,
        fps: 40.548_794_835_962_88,
        units: 680,
        call_us: 61.017_347_121_368_175,
        batch_us: 46.425_714_407_106_334,
        births: 0,
        checks: true,
        enumeration: Some((45.716_158_888_280_23, 10.0)),
        attitude: false,
    };
    let (s, f, _) = wait_run(&c);
    let figures = format!(
        "frames {f:?}, the row tiers' fixed part {:.2} µs against {:.2} µs",
        s.batch_us, c.batch_us
    );
    assert_eq!(f.over, 0, "{figures}");
    assert!(s.batch_us >= 0.95 * c.batch_us, "{figures}");
}

/// Survey case 1331 (seed 20261120): share 0.05, 49 frames a second, an
/// enumeration whose every hundredth item costs 10 µs more. The enumeration
/// plans at its mean item cost, so a batch that holds that step ran up to
/// 3.1 µs past its deadline: four frames to 253.1 µs. A batch of births or
/// the enumeration that falls behind its plan stops at its next clock read.
#[test]
fn an_enumeration_batch_behind_its_plan_stops_at_its_next_clock_read() {
    let c = WaitCase {
        share: 0.05,
        fps: 49.380_053_913_973_526,
        units: 190,
        call_us: 54.980_001_521_586_37,
        batch_us: 24.296_602_187_447_544,
        births: 0,
        checks: true,
        enumeration: Some((12.010_013_710_824_817, 10.0)),
        attitude: false,
    };
    let (_, f, seconds) = wait_run(&c);
    assert_eq!(f.over, 0, "frames {f:?}");
    // The enumeration still keeps its period: every 12 s it reads all 235
    // objects, as before the stop (`wait_failures` passes).
    assert!(wait_failures(&c).0.is_empty(), "{:?}", &seconds[15..]);
}

/// Survey case 313 (seed 20261120): share 0.003, 234 frames a second, 455
/// units resolved as births, the call 59.1 µs, a batch's fixed part 59.5 µs,
/// the host's sweep at 14.7 µs a row. After the gate shut for room the hold
/// left the sweep about 5 µs, its savings filled that at once, and its
/// forced row (34 µs) ran on every frame with no debt: the debt took each
/// frame's 12.8 µs, credit never built, and no pump came after the sixth
/// second, with 427 births pending at 120 s. While the gate shuts for room
/// the sweep forces a row only when it is late, and every birth resolves.
#[test]
fn a_starved_sweep_forces_no_row_beside_a_waiting_pump_until_it_is_late() {
    let c = WaitCase {
        share: 0.003,
        fps: 234.032_401_852_414_58,
        units: 455,
        call_us: 59.075_221_196_516_96,
        batch_us: 59.473_399_743_357_724,
        births: 0,
        checks: false,
        enumeration: Some((43.390_864_473_656_45, 10.0)),
        attitude: false,
    };
    let (s, f, seconds) = wait_run_for(&c, false, 60);
    let figures = format!(
        "frames {f:?}, units {} of {}, seconds 0 to 60 {:?}",
        s.len(),
        c.units,
        seconds
            .iter()
            .map(|w| (w.pumps, w.births, w.swept))
            .collect::<Vec<_>>()
    );
    assert_eq!(seconds[59].births, 0, "{figures}");
    // No 5 s without a pump while births wait, and the sweep reads in
    // every 5 s.
    for window in seconds[1..].windows(5) {
        assert!(
            window.iter().any(|w| w.pumps > 0) || window.iter().all(|w| w.births == 0),
            "{figures}"
        );
        assert!(window.iter().any(|w| w.swept > 0), "{figures}");
    }
    assert_eq!(f.over, 0, "{figures}");
}

/// Survey case 314 (seed 20261120): share 0.05, 232 frames a second, 1,934
/// units resolved as births, the call 46.4 µs, a batch's fixed part
/// 60.4 µs. A births batch's first step holds its fixed part and one birth,
/// 63.4 µs, past the quarter of the cap that marks a dear step. Counted as
/// dear, the fixed part left the births' estimate, which fell to 9 µs while
/// the first births resolved, and the planner gave births batches rows
/// their budget could not pay: 58 frames of up to 278 µs. Survey case 118:
/// share 0.01, 194 frames a second, a batch's fixed part 60.8 µs, an
/// enumeration every 14 s whose first item of a hundred costs 687 µs; with
/// the first steps counted as dear, the births' and the enumeration's part
/// read 0, the row tiers fell back to it, and 230 frames passed 250 µs. A
/// first step is dear only past half the cap, and no frame passes 250 µs
/// outside the first measurements.
#[test]
fn a_births_batch_whose_first_step_passes_a_quarter_of_the_cap_keeps_its_fixed_part() {
    let cases = [
        WaitCase {
            share: 0.05,
            fps: 231.828_399_050_055_65,
            units: 1934,
            call_us: 46.392_692_377_790_965,
            batch_us: 60.357_948_808_895_4,
            births: 0,
            checks: false,
            enumeration: None,
            attitude: false,
        },
        WaitCase {
            share: 0.01,
            fps: 194.027_237_881_717_64,
            units: 929,
            call_us: 17.301_538_710_016_56,
            batch_us: 60.833_922_005_391_2,
            births: 0,
            checks: false,
            enumeration: Some((13.920_944_952_507_812, 687.0)),
            attitude: true,
        },
    ];
    for c in cases {
        let (s, f, _) = wait_run(&c);
        let figures = format!(
            "{c:?}: frames {f:?}, births' fixed part at the end {:.1} µs against {:.1} µs",
            s.maintenance_batch_us, c.batch_us
        );
        assert_eq!(f.over, 0, "{figures}");
    }
}

/// Survey case 174 (seed 20261120): share 0.3, 244 frames a second, the call
/// 44.7 µs, a batch's fixed part 61.7 µs, twenty subscribed units read with
/// their attitude at 32 µs a row. Their batches had one row, so no batch took
/// two clock reads: the row tiers' fixed part stayed at 0, and each batch
/// counted its fixed part as its row (93.7 µs a row). The lone-row rule then
/// took that row "dearer than the budget" with 20 µs left: 89 frames to
/// 321 µs. A batch without two clock reads learns the fixed part from the
/// rows' known cost.
#[test]
fn a_row_batch_with_one_clock_read_learns_its_fixed_part_from_the_rows_cost() {
    let c = WaitCase {
        share: 0.3,
        fps: 243.643_777_647_614_48,
        units: 1050,
        call_us: 44.731_627_847_610_36,
        batch_us: 61.723_427_930_834_625,
        births: 10,
        checks: true,
        enumeration: None,
        attitude: true,
    };
    let (s, f, _) = wait_run(&c);
    let cost = s.tiers[Tier::Subscribed.index()].cost;
    let figures = format!(
        "frames {f:?}, the row tiers' fixed part {:.1} µs against {:.1} µs, a subscribed \
         row {cost:.1} µs against 32 µs",
        s.batch_us, c.batch_us
    );
    assert!(s.batch_us >= 0.9 * c.batch_us, "{figures}");
    assert!(cost <= 1.1 * 32.0, "{figures}");
    // One frame in 12,000 passes 250 µs as a pump's rows run past its slice,
    // within the survey's tenth of the owner's 1 % (`wait_failures`).
    assert!(f.over as f64 <= 0.001 * f.frames as f64, "{figures}");
    // Survey case 974: share 0.05, 171 frames a second, a batch's fixed part
    // 39.4 µs, vitals batches of one row; their part decayed to 28 µs
    // unrelearned, and 47 frames passed 250 µs.
    let c = WaitCase {
        share: 0.05,
        fps: 170.666_906_642_009_7,
        units: 880,
        call_us: 53.300_897_921_360_59,
        batch_us: 39.369_518_832_946_035,
        births: 0,
        checks: false,
        enumeration: Some((12.833_796_211_432_428, 687.0)),
        attitude: false,
    };
    let (s, f, _) = wait_run(&c);
    let figures = format!(
        "frames {f:?}, the row tiers' fixed part {:.1} µs against {:.1} µs",
        s.batch_us, c.batch_us
    );
    assert!(f.over as f64 <= 0.001 * f.frames as f64, "{figures}");
}

/// Survey case 1675 (seed 20261120): share 0.1, 190 frames a second, the
/// call 62.5 µs, a batch's fixed part 61.4 µs, 291 births and a HIT a
/// second. A pump for an urgent check spends the sweep's savings on the
/// checks, and births keep them. With the births' fixed part past what was
/// left for them, the frame's first batch took the births the whole budget
/// `B` paid, 23 of them: 25 frames to 307 µs. It takes one.
#[test]
fn a_first_batch_past_what_is_left_takes_one_row() {
    let c = WaitCase {
        share: 0.1,
        fps: 190.129_167_138_097_05,
        units: 1662,
        call_us: 62.464_279_105_177_404,
        batch_us: 61.433_783_182_119_99,
        births: 291,
        checks: true,
        enumeration: None,
        attitude: true,
    };
    let (failures, figures) = wait_failures(&c);
    assert!(failures.is_empty(), "{failures:?}: {figures}");
}

/// Survey case 1132 (seed 20261120): share 0.05, 32 frames a second, the
/// call 54.9 µs, a batch's fixed part 62.3 µs, twenty subscribed units at
/// 32 µs a row. Every pump learned the fixed part at a tenth and decayed it
/// by a hundredth, which held it near 0.91 of the real part (56.1 µs), and
/// plans to the deadline passed 250 µs: 10 frames to 251.5 µs. A pump whose
/// batch measured the part does not decay it.
#[test]
fn a_pump_that_measured_the_fixed_part_does_not_decay_it() {
    let c = WaitCase {
        share: 0.05,
        fps: 31.675_692_149_674_298,
        units: 1554,
        call_us: 54.866_578_789_530_56,
        batch_us: 62.340_083_724_172_22,
        births: 0,
        checks: true,
        enumeration: None,
        attitude: true,
    };
    let (s, f, _) = wait_run(&c);
    let figures = format!(
        "frames {f:?}, the row tiers' fixed part {:.1} µs against {:.1} µs",
        s.batch_us, c.batch_us
    );
    assert!(s.batch_us >= 0.97 * c.batch_us, "{figures}");
    assert_eq!(f.over, 0, "{figures}");
}

/// Survey case 944 (seed 20261120): share 0.1, 195 frames a second, the call
/// 42.1 µs, a batch's fixed part 50.8 µs, 55 births, twenty subscribed units
/// read with their attitude. Vitals' first batch, one row with no second
/// clock read, counted its whole time as its row: 45.8 µs, against 0.2. Its
/// batches then held one row, so none timed a row, and their split by that
/// cost held the row tiers' fixed part at 5.1 µs, against 50.8; births
/// planned with it ran 65 frames to 266 µs before the estimates recovered. A
/// first batch's row leaves out the fixed part the planner plans with, and
/// the estimates end where they belong.
#[test]
fn a_tiers_first_row_cost_leaves_out_the_fixed_part() {
    let c = WaitCase {
        share: 0.1,
        fps: 194.821_025_621_308_54,
        units: 973,
        call_us: 42.080_081_254_060_49,
        batch_us: 50.756_388_056_270_175,
        births: 55,
        checks: false,
        enumeration: None,
        attitude: true,
    };
    let (s, f, _) = wait_run(&c);
    let vitals = s.tiers[Tier::Vitals.index()].cost;
    let figures = format!(
        "frames {f:?}, the row tiers' fixed part {:.1} µs against {:.1} µs, a vitals row \
         {vitals:.2} µs against 0.2 µs",
        s.batch_us, c.batch_us
    );
    assert_eq!(f.over, 0, "{figures}");
    assert!(
        (s.batch_us - c.batch_us).abs() <= 0.1 * c.batch_us,
        "{figures}"
    );
    assert!(vitals <= 0.5, "{figures}");
}

/// Survey case 338 (seed 20261120): share 0.05, 88 frames a second, the call
/// 52.2 µs, a batch's fixed part 33.8 µs, twenty subscribed units read with
/// their attitude at 32 µs a row. The subscribed rows' first estimate came in
/// a few µs low (29.3 µs), and weighed at a tenth a batch it took dozens of
/// batches to recover: plans of several rows passed their deadline
/// meanwhile, 7 frames to 252 µs. A row tier's cost averages its first ten
/// measures, and the frames over 250 µs stay within the survey's tenth of
/// the owner's 1 % (`wait_failures`).
#[test]
fn a_row_tiers_first_measures_weigh_alike() {
    let c = WaitCase {
        share: 0.05,
        fps: 87.892_828_737_123_45,
        units: 679,
        call_us: 52.240_450_320_340_9,
        batch_us: 33.794_517_750_486_25,
        births: 0,
        checks: true,
        enumeration: None,
        attitude: true,
    };
    let (_, f, _) = wait_run(&c);
    assert!(f.over as f64 <= 0.001 * f.frames as f64, "frames {f:?}");
}

/// [`wait_failures`] as a property, at shares of 0.003 and above. At 0.001
/// the budget starves births and checks under main's rule too (survey seed
/// 20261120: 161 of 2,000 cases with births waiting under this rule, all at
/// 0.001; 919 under main's rule, 615 of them at higher shares): an open item,
/// not this property's. Nor is a sweep that waits 5 s mostly (more than half
/// its waiting frames) for the pump of the subscribed rows read with their
/// attitude (`SweepWait::Subscribed`): the attitude-row hold, an open item
/// shared with main. A 5 s without a sweep for any other reason fails.
fn wait_properties(c: &WaitCase) -> Result<(), TestCaseError> {
    prop_assume!(c.share >= 0.003);
    let (mut failures, figures) = wait_failures(c);
    failures.retain(|&k| k != "5 s with no sweep, the attitude-row hold");
    prop_assert!(failures.is_empty(), "{:?}: {}", failures, figures);
    Ok(())
}

proptest! {
    // A fixed seed, so a run here is the run recorded.
    #![proptest_config(ProptestConfig {
        cases: 64,
        rng_seed: proptest::test_runner::RngSeed::Fixed(20_261_120),
        ..ProptestConfig::default()
    })]

    /// Whatever the costs, the share from 0.003, the frame rate, the births,
    /// the checks, the enumeration and the attitude rows: a pump that waits
    /// comes, the sweep keeps reading, and a frame passes 250 µs only on the
    /// first pump before any call is measured, a pump under the clamp, a
    /// tier's first batch before its cost is measured, a dear enumeration
    /// step, or a pump's own rows (see [`wait_properties`]).
    #[test]
    fn a_waiting_pump_comes_and_frames_pass_250_only_under_the_clamp(c in wait_case()) {
        wait_properties(&c)?;
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 4000,
        rng_seed: proptest::test_runner::RngSeed::Fixed(20_261_120),
        ..ProptestConfig::default()
    })]

    /// [`a_waiting_pump_comes_and_frames_pass_250_only_under_the_clamp`] on
    /// 4,000 cases, run by hand: `cargo test -p nanoprobe-agent-link --lib
    /// --release wide_ -- --ignored`.
    #[test]
    #[ignore = "4,000 cases, run by hand"]
    fn wide_a_waiting_pump_comes(c in wait_case()) {
        wait_properties(&c)?;
    }
}

/// Where the costs learned put a run, checked right after learning.
#[derive(Clone, Copy, Debug)]
enum Regime {
    /// Three calls and batches pass the cap: no frame can leave them.
    Lock,
    /// Three calls and batches fit the cap, but not beside the frame's mean
    /// fixed work and the sweep's savings.
    Band,
}

/// Two spawns at a share of 0.05 and 100 frames a second, with the Linux CI
/// runner's costs, the call at `call_us` and a batch's fixed part at
/// `batch_us`: `units` births to learn on for `learn_s` seconds, then 60
/// more. The learned costs put the run in `regime`. Every birth of the
/// second spawn resolves within 1,000 frames, no frame's agent time passes
/// 250 µs, and the share stays within the configured share and the time
/// forgiven. Returns the sampler and the second run.
fn second_spawn(
    units: u64,
    call_us: f64,
    batch_us: f64,
    learn_s: f64,
    regime: Option<Regime>,
) -> (Sampler, Run) {
    const SHARE: f64 = 0.05;
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(SHARE, 1e4);
    let mut w = world(units, 0, 0);
    // The CI runner's figures: the sweep's batch and row, a batch's fixed
    // part, a close, the system-call frame.
    w.sweep = Some((19.5, 14.7));
    w.batch_us = batch_us;
    w.close_us = 2.2;
    let learn = run_x(&mut s, &mut rec, &mut w, learn_s, 100.0, 46.0, call_us, 2.0);
    let case = format!("{units} units, call {call_us} µs");
    assert_eq!(
        s.len(),
        units as usize,
        "{case}: the first {units} births did not resolve"
    );
    if let Some(Regime::Lock) = regime {
        // The estimates the CI runner's agent held when its gate shut, from
        // the `sampling` report in the log of the Linux CI run of
        // `lua/tests/sampling.lua` (PRIOR: `xcall_us` 53.59, `batch_us` 30.60).
        // Learning reaches them only under a gate that never decays the
        // call, so the run starts from them.
        s.xcall_us = 53.59;
        s.batch_us = 30.60;
    }
    let (x, b) = (s.xcall_us, s.batch_us);
    let cap = s.slice_cap();
    if let Some(Regime::Lock) = regime {
        assert!(
            3.0 * (x + b) > cap,
            "{case}: not locked: 3 × (call {x:.2} + batch {b:.2}) = {:.1} µs, cap {cap:.1} µs",
            3.0 * (x + b)
        );
    }
    // 60 more births, as a second spawn.
    for i in units + 1..=units + 60 {
        w.spawn(1000 + i, object_kind::UNIT, format!("u{i}"), 5.0);
        s.birth_waits();
    }
    rec.began += Duration::from_millis(10);
    let after = run_x(&mut s, &mut rec, &mut w, 10.0, 100.0, 46.0, call_us, 2.0);
    // The frame's work before the gate while the second spawn's births
    // waited: the link's 2 µs, the sweep and its savings, as a mean.
    let held = 2.0 + after.sweep_hold_us;
    if let Some(Regime::Band) = regime {
        assert!(
            3.0 * (x + b) <= cap && 3.0 * (x + b) > cap - held,
            "{case}: not in the band: 3 × (call {x:.2} + batch {b:.2}) = {:.1} µs, cap \
             {cap:.1} µs, fixed work and savings {held:.1} µs",
            3.0 * (x + b)
        );
    }
    assert!(
        w.births.is_empty(),
        "{case}: {} of 60 births pending after 1,000 frames; pumps {} while learning, {} \
         after; call {x:.2} then {:.2} µs, batch {b:.2} then {:.2} µs, 3 × (call + batch) \
         {:.1} µs against a slice of {:.1} µs, fixed work and savings {held:.1} µs",
        w.births.len(),
        learn.pumps,
        after.pumps,
        s.xcall_us,
        s.batch_us,
        3.0 * (s.xcall_us + s.batch_us),
        s.slice_us(),
    );
    for (what, r, secs) in [
        ("learning", &learn, learn_s),
        ("second spawn", &after, 10.0),
    ] {
        // Only first measurements may pass 250 µs: the first pump, before
        // any call is measured (the gate's floor is 0 until then), and a
        // tier's first batch before its cost is measured, once a tier
        // (counted apart, as in `wait_failures`: with 1,000 units learning,
        // the enumeration's first batch ran one frame to 261.7 µs).
        assert!(
            r.over_250 == r.over_250_cold + r.over_250_unmeasured
                && r.over_250_cold <= 1
                && r.over_250_unmeasured <= 7,
            "{case}, {what}: frames over 250 µs {}, {} of them before the call was \
             measured, {} in a tier's first batch, the longest {:.1} µs",
            r.over_250,
            r.over_250_cold,
            r.over_250_unmeasured,
            r.longest_us
        );
        let forgiven = (r.forgiven_us + r.maintenance_forgiven_us) / (secs * 1e6);
        assert!(
            r.share <= SHARE + forgiven,
            "{case}, {what}: share {} against {SHARE} and {forgiven} forgiven",
            r.share
        );
    }
    (s, after)
}

/// With full credit and the slice at its cap, the gate opens whenever three
/// calls fit its reach, whatever a batch's fixed part: it never asks for
/// more than a frame can have. Where they do not, the gate is three calls
/// and the call's estimate decays once in the frame.
#[test]
fn on_full_credit_at_the_cap_the_gate_opens_whenever_three_calls_fit_its_reach() {
    let mut rec = Rec::new(0.05, 1e4);
    rec.syscall = false;
    let t = rec.began;
    // Cases where three calls and batches pass what the frame has left:
    // the uncapped reach shut the gate on them.
    let (mut past_left, mut decayed) = (0, 0);
    for fixed in [0.0, 20.0, 60.0, 120.0, 200.0] {
        for x in [5.0, 20.0, 40.0, 54.0, SLICE_CAP_US / 4.0] {
            for b in [0.0, 10.0, 31.0, SLICE_CAP_US / 4.0] {
                let mut s = Sampler::new(Rates::default(), 0.07);
                s.budget.debt = -CREDIT_CAP_US;
                s.xcall_us = x;
                s.batch_us = b;
                s.slice(&rec, t);
                let cap = s.slice_cap();
                assert_eq!(s.slice_us(), cap, "the slice is not at its cap");
                let reach = 0.8 * (cap - fixed);
                let left = cap - fixed;
                let now = t + Duration::from_nanos((fixed * 1000.0) as u64);
                let case = format!(
                    "fixed {fixed} µs, call {x} µs, batch {b} µs, reach {reach:.1} µs, \
                     left {left:.1} µs"
                );
                if 3.0 * x > reach {
                    // The gate is three calls, and the estimate decays once.
                    decayed += 1;
                    assert_eq!(s.gate(&rec, now), 3.0 * x <= left, "{case}");
                    assert_eq!(s.xcall_us, x * 0.99, "{case}: the call's estimate");
                    s.gate(&rec, now);
                    assert_eq!(s.xcall_us, x * 0.99, "{case}: a second decay");
                    continue;
                }
                past_left += usize::from(3.0 * (x + b) > left);
                assert!(s.gate(&rec, now), "{case}: the gate is shut");
                assert_eq!(s.xcall_us, x, "{case}: the call's estimate decayed");
            }
        }
    }
    assert!(past_left > 0, "no case passes what the frame has left");
    assert!(decayed > 0, "no case decays the call's estimate");
}

/// Wherever the allowance less the system calls, with full credit, stays
/// within the slice's cap, the gate decides as the rule with an uncapped
/// reach did, and the call's estimate decays alike.
#[test]
fn within_the_cap_the_gate_decides_as_the_uncapped_rule() {
    let mut opened = [0usize; 2];
    for (share, fps) in [(0.003, 110.0), (0.003, 60.0), (0.003, 33.0), (0.01, 110.0)] {
        for syscall_per_s in [0.0, 165.0, 2000.0] {
            for debt in [-CREDIT_CAP_US, -40.0, 0.0, 30.0] {
                for reserve in [None, Some(0.0), Some(20.0), Some(60.0)] {
                    for fixed in [0.0, 10.0, 40.0, 80.0] {
                        for x in [5.0, 23.0, 40.0, SLICE_CAP_US / 4.0] {
                            for b in [0.0, 7.0, 20.0, 31.0] {
                                let mut rec = Rec::new(share, 1e6 / fps);
                                rec.syscall = false;
                                let t = rec.began;
                                let mut s = Sampler::new(Rates::default(), 0.07);
                                s.budget.syscall_per_s = syscall_per_s;
                                s.budget.debt = debt;
                                if let Some(fund) = reserve {
                                    // The host sweeps, a birth waits so the
                                    // pump is worth its call, and the sweep
                                    // holds `fund` back.
                                    s.set_direct(true);
                                    s.birth_waits();
                                    s.sweep_fund = fund;
                                }
                                s.xcall_us = x;
                                s.batch_us = b;
                                s.slice(&rec, t);
                                let cap = s.slice_cap();
                                let top = s.budget.allowance - s.budget.charge + CREDIT_CAP_US;
                                assert!(top <= cap, "share {share} at {fps} fps passes the cap");
                                let now = t + Duration::from_nanos((fixed * 1000.0) as u64);
                                let worth = reserve.is_none() || s.pump_worth(now);
                                let reserved = s.reserved();
                                let reach = 0.8 * (top - fixed - reserved);
                                let gate =
                                    (3.0 * (x + b)).min(reach).max(3.0 * x).max(MIN_BUDGET_US);
                                let left = s.slice_us() - fixed - reserved;
                                let want = worth && left >= gate;
                                let want_x = if worth && 3.0 * x > reach {
                                    x * 0.99
                                } else {
                                    x
                                };
                                let case = format!(
                                    "share {share}, {fps} fps, system calls {syscall_per_s} µs/s, \
                                     debt {debt}, reserve {reserve:?}, fixed {fixed}, call {x}, \
                                     batch {b}"
                                );
                                assert_eq!(s.gate(&rec, now), want, "{case}");
                                assert_eq!(s.xcall_us, want_x, "{case}: the call's estimate");
                                opened[usize::from(want)] += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(
        opened[0] > 0 && opened[1] > 0,
        "shut {}, open {}",
        opened[0],
        opened[1]
    );
}

/// Normal play at the default share and the live server's frame rate: the
/// call's estimate at its steady state below the measured call, live costs
/// of the call and a batch's fixed part (PRIOR: the agent's `sampling`
/// reports on a Linux dedicated server, DCS 2.9.31.29434 under Wine 10.0,
/// 2026-11-14 to 2026-11-18: the call's estimate 19.7 to 49.0 µs, a batch's
/// fixed part up to 37.0 µs), the frame's fixed work, the sweep's savings
/// up to what a frame holds with births waiting (half) and without, and the
/// call's estimate decayed to a half and a quarter of its steady state. The
/// gate decides as main's rule, with its uncapped reach and no floor, except
/// that it stays shut where the frame leaves less than the floor: a pump
/// main's rule opens there cannot pay one measured call, a batch's fixed
/// part and its close. With the steady estimate, savings up to 60 µs and
/// fixed work up to 10 µs, the floor binds in no case.
#[test]
fn in_normal_play_the_gate_decides_as_mains_rule() {
    let mut opened = [0usize; 2];
    let (mut held, mut held_steady) = (0usize, 0usize);
    for fps in [112.0, 100.0, 60.0] {
        for syscall_per_s in [0.0, 165.0] {
            for debt in [-CREDIT_CAP_US, -40.0, 0.0, 30.0] {
                for reserve in [
                    None,
                    Some(0.0),
                    Some(20.0),
                    Some(60.0),
                    Some(86.0),
                    Some(170.0),
                ] {
                    for fixed in [0.0, 3.0, 10.0, 40.0, 86.0] {
                        for x in [19.7, 25.0, 35.0, 49.0] {
                            for (b, decay) in [0.0, 8.0, 20.0, 37.0]
                                .into_iter()
                                .flat_map(|b| [(b, 1.0), (b, 0.5), (b, 0.25)])
                            {
                                let mut rec = Rec::new(0.003, 1e6 / fps);
                                rec.syscall = false;
                                let t = rec.began;
                                let mut s = Sampler::new(Rates::default(), 0.07);
                                s.budget.syscall_per_s = syscall_per_s;
                                s.budget.debt = debt;
                                if let Some(fund) = reserve {
                                    s.set_direct(true);
                                    s.birth_waits();
                                    s.sweep_fund = fund;
                                }
                                // Each pump moves the estimate a tenth of the
                                // way to the call and decays it 1 %: it
                                // settles at 0.099 / 0.109 of the measured
                                // call.
                                s.xcall_seen = x;
                                s.xcall_us = x * 0.099 / 0.109 * decay;
                                s.batch_us = b;
                                s.close_us = 2.2;
                                s.close_dev_us = 0.5;
                                let xu = s.xcall_us;
                                s.slice(&rec, t);
                                let now = t + Duration::from_nanos((fixed * 1000.0) as u64);
                                let worth = reserve.is_none() || s.pump_worth(now);
                                let reserved = s.reserved();
                                let top = s.budget.allowance - s.budget.charge + CREDIT_CAP_US;
                                assert!(top <= s.slice_cap(), "{fps} fps passes the cap");
                                let reach = 0.8 * (top - fixed - reserved);
                                let gate =
                                    (3.0 * (xu + b)).min(reach).max(3.0 * xu).max(MIN_BUDGET_US);
                                let left = s.slice_us() - fixed - reserved;
                                let main = worth && left >= gate;
                                let floor = x + b + 2.2 + 2.0 * 0.5;
                                let want = main && left >= floor;
                                let case = format!(
                                    "{fps} fps, system calls {syscall_per_s} µs/s, debt {debt}, \
                                     reserve {reserve:?}, fixed {fixed}, call {x}, batch {b}, \
                                     decay {decay}"
                                );
                                assert_eq!(s.gate(&rec, now), want, "{case}");
                                opened[usize::from(want)] += 1;
                                if main && !want {
                                    held += 1;
                                    let steady = decay == 1.0
                                        && reserve.unwrap_or(0.0) <= 60.0
                                        && fixed <= 10.0;
                                    held_steady += usize::from(steady);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(
        opened[0] > 0 && opened[1] > 0,
        "shut {}, open {}",
        opened[0],
        opened[1]
    );
    // The grid reaches frames where the floor holds the gate, and none of
    // them has the steady estimate with small savings and fixed work.
    assert!(held > 0, "the floor held no case");
    assert_eq!(held_steady, 0, "the floor held {held_steady} steady cases");
}

/// Normal play, run: 1,200 units with four in five halted, the host's sweep,
/// the default share at 112 frames a second, 60 births at 10 s and a HIT
/// each second, for 60 s, at three costs of the call and a batch's fixed
/// part: about the live median, and the live extremes of each with the
/// largest batch (PRIOR, as for `in_normal_play_the_gate_decides_as_mains_rule`:
/// call plus batch median 37.4 µs). The rows each tier read under main come
/// from this test with main's planner (every batch led by the row tiers'
/// fixed part, 0 until learned); at 20/37 µs that alone gives main's
/// figures (1,881 pumps, the share 0.002962).
///
/// The owner's targets hold at each cost: the share, no frame over 250 µs,
/// every birth and check served. No tier is read less than under main's
/// planner: vitals, the enumeration and the positions the pumps read. Main at
/// 20/37 µs pumps 1,880 times and reads 436 of the 2,253 vitals rows owed;
/// this rule pumps 249 times and reads 2,220, and its urgent checks wait
/// longer (25 frames against 7, under a quarter of a second at 112 frames a
/// second). The other bounds are the measured figures with a margin: pumps
/// and sweeps within a tenth, the longest urgent wait a fifth above the
/// measured, vitals at least nine tenths of the measured. Main's planner
/// read one enumeration row at 20/37 µs, so its figure bounds nothing there:
/// the enumeration completes, all 1,200 objects, at every cost.
#[test]
fn normal_play_holds_the_owners_targets_and_reads_every_tier_as_main_does() {
    // Call and batch, µs; measured pumps, sweeps, longest urgent wait
    // (frames) and vitals rows; main's vitals, enumeration and pumped
    // position rows.
    let cases = [
        (
            (25.0, 12.0),
            (192.0, 472.0, 5usize, 2254.0),
            (2253, 1200, 25047),
        ),
        (
            (54.0, 37.0),
            (297.0, 514.0, 21, 2181.0),
            (2159, 1200, 23283),
        ),
        ((20.0, 37.0), (249.0, 466.0, 25, 2220.0), (436, 1, 12446)),
    ];
    let tenth = |got: f64, want: f64| (got - want).abs() <= 0.1 * want;
    for ((call, batch), (pumps, sweeps, wait, read), (vitals, enumeration, positions)) in cases {
        let p = normal_play(call, batch);
        let worst = p.waits.iter().copied().max().unwrap_or(0);
        let figures = format!("call {call} µs, batch {batch} µs: {p:?}, longest wait {worst}");
        assert!(
            p.tier_rows[Tier::Vitals.index()] as f64 >= 0.9 * read,
            "vitals below nine tenths of {read}: {figures}"
        );
        assert_eq!(
            p.tier_rows[Tier::Enumeration.index()],
            1200,
            "the enumeration: {figures}"
        );
        assert_eq!(p.units, 1260, "births pending: {figures}");
        assert_eq!(p.over, 0, "{figures}");
        assert!(p.longest <= SLICE_CAP_US, "{figures}");
        assert!(p.share <= 0.003 + p.forgiven, "{figures}");
        assert_eq!(p.waits.len(), 59, "urgent checks: {figures}");
        assert!(
            p.tier_rows[Tier::Vitals.index()] >= vitals,
            "vitals: {figures}"
        );
        assert!(
            p.tier_rows[Tier::Enumeration.index()] >= enumeration,
            "enumeration: {figures}"
        );
        assert!(
            p.tier_rows[Tier::Positions.index()] >= positions,
            "positions: {figures}"
        );
        assert!(tenth(p.pumps as f64, pumps), "pumps: {figures}");
        assert!(tenth(p.sweeps as f64, sweeps), "sweeps: {figures}");
        assert!(
            worst as f64 <= 1.2 * wait as f64,
            "urgent checks: {figures}"
        );
    }
}

/// The figures of one normal-play run.
#[derive(Debug)]
struct Play {
    pumps: usize,
    /// The rows the pumps read, by tier.
    tier_rows: [u64; 7],
    sweeps: u64,
    over: usize,
    longest: f64,
    share: f64,
    forgiven: f64,
    units: usize,
    waits: Vec<usize>,
}

/// Normal play at the default share and 112 frames a second, the call at
/// `call_us` and a batch's fixed part at `batch_us`.
fn normal_play(call_us: f64, batch_us: f64) -> Play {
    const SHARE: f64 = 0.003;
    const FPS: f64 = 112.0;
    let mut s = Sampler::new(Rates::default(), 0.07);
    let mut rec = Rec::new(SHARE, 1e6 / FPS);
    let mut w = world(1200, 0, 0);
    halt_four_in_five(&mut w);
    w.sweep = Some((15.0, 1.0));
    w.batch_us = batch_us;
    w.close_us = 2.0;
    w.tier_us[Tier::Vitals.index()] = Some(1.3);
    let (mut pumps, mut sweeps, mut over, mut longest) = (0usize, 0u64, 0usize, 0.0f64);
    let mut tier_rows = [0u64; 7];
    let (mut agent, mut forgiven) = (0.0, 0.0);
    let mut waits = Vec::new();
    for i in 0..60u64 {
        if i == 10 {
            for n in 1201..=1260 {
                w.spawn(1000 + n, object_kind::UNIT, format!("u{n}"), 5.0);
                s.birth_waits();
            }
        }
        if i > 0 {
            s.watch(Some((1001 + i) as f64));
            rec.began += Duration::from_nanos((1e9 / FPS) as u64);
        }
        let r = run_x(&mut s, &mut rec, &mut w, 1.0, FPS, 165.0, call_us, 3.0);
        pumps += r.pumps;
        for (sum, rows) in tier_rows.iter_mut().zip(r.tier_rows) {
            *sum += rows;
        }
        sweeps += r.sweeps;
        over += r.over_250;
        longest = longest.max(r.longest_us);
        agent += r.share;
        forgiven += (r.forgiven_us + r.maintenance_forgiven_us) / 1e6;
        waits.extend(r.urgent_waits);
    }
    Play {
        pumps,
        tier_rows,
        sweeps,
        over,
        longest,
        share: agent / 60.0,
        forgiven: forgiven / 60.0,
        units: s.len(),
        waits,
    }
}

/// The cap binds and the host's sweep takes nearly all of it: 2,000 units
/// owe positions, no birth or enumeration waits, so the sweep's part is 1.
/// A HIT each second makes an urgent check, so the pump is worth its call.
/// No frame's agent time passes 250 µs, and each check gets its pump within
/// a tenth of a second: while it waits the sweep leaves the pump room.
#[test]
fn an_urgent_check_beside_a_sweep_that_takes_the_cap_passes_no_frame_over_250() {
    const SHARE: f64 = 0.05;
    let rates = Rates {
        enumeration_s: 3600.0,
        ..Rates::default()
    };
    let mut s = Sampler::new(rates, 0.07);
    let mut rec = Rec::new(SHARE, 1e4);
    let mut w = world(2000, 0, 0);
    // The CI runner's figures, as in `second_spawn`.
    w.sweep = Some((19.5, 14.7));
    w.batch_us = 31.0;
    w.close_us = 2.2;
    run_x(&mut s, &mut rec, &mut w, 120.0, 100.0, 46.0, 54.0, 2.0);
    assert_eq!(s.len(), 2000, "the births did not resolve");
    assert!(s.behind(), "the sweep is not behind");
    // The regime: with nothing above the positions waiting, the sweep plans
    // nearly the whole cap less the link's 2 µs.
    let cap = s.slice_cap();
    assert!(
        s.sweep_need >= 0.95 * (cap - 2.0),
        "the sweep plans {:.1} µs of a {cap:.1} µs cap",
        s.sweep_need
    );
    let (mut over, mut longest, mut pumps) = (0, 0.0f64, 0);
    let mut least_x = s.xcall_us;
    // The most frames a check waited for its pump, and the checks still
    // waiting at the next HIT.
    let (mut worst, mut missed) = (0usize, 0u32);
    for i in 0..40u64 {
        // After 30 s, rows read faster than the sweep's estimate, so a sweep
        // leaves part of the cap: rows vary from frame to frame live.
        if i == 30 {
            w.sweep = Some((19.5, 10.0));
        }
        s.watch(Some((1001 + i) as f64));
        assert!(!s.urgent.is_empty(), "the HIT queued no urgent check");
        rec.began += Duration::from_millis(10);
        let r = run_x(&mut s, &mut rec, &mut w, 1.0, 100.0, 46.0, 54.0, 2.0);
        over += r.over_250;
        longest = longest.max(r.longest_us);
        pumps += r.pumps;
        least_x = least_x.min(s.xcall_us);
        worst = worst.max(r.urgent_waits.iter().copied().max().unwrap_or(0));
        missed += u32::from(r.urgent_waiting);
        assert!(
            s.births == 0 && !s.higher_waits(),
            "a tier above the positions waits"
        );
    }
    let figures = format!(
        "frames over 250 µs {over}, the longest {longest:.1} µs, pumps {pumps}, call as low \
         as {least_x:.2} µs, last {:.2} µs, measured {:.2} µs; checks not pumped within the \
         second {missed}, the longest wait {worst} frames",
        s.xcall_us, s.xcall_seen
    );
    eprintln!("{figures}");
    assert_eq!(over, 0, "{figures}");
    // Ten frames, a tenth of a second: room for the system-call frame and a
    // few frames while the sweep's savings and the credit refill at share
    // 0.05. A check that waits a whole second would meet the next HIT.
    assert!(missed == 0 && worst <= 10, "{figures}");
}

/// The cap binds and the frame's own work before the gate leaves less than
/// one measured call, a batch's fixed part and its close: 190 µs of it on
/// every frame for 3 s while an urgent check waits. The call's estimate
/// decays until three of it fit what the frame has left, but the gate's
/// floor keeps the pump shut, so no frame passes 250 µs. Once the frames are
/// light again the check gets its pump within a tenth of a second.
#[test]
fn heavy_fixed_work_beside_an_urgent_check_passes_no_frame_over_250() {
    const SHARE: f64 = 0.05;
    const HEAVY_US: f64 = 190.0;
    let rates = Rates {
        enumeration_s: 3600.0,
        ..Rates::default()
    };
    let mut s = Sampler::new(rates, 0.07);
    let mut rec = Rec::new(SHARE, 1e4);
    let mut w = world(200, 0, 0);
    // The CI runner's figures, as in `second_spawn`.
    w.sweep = Some((19.5, 14.7));
    w.batch_us = 31.0;
    w.close_us = 2.2;
    run_x(&mut s, &mut rec, &mut w, 20.0, 100.0, 46.0, 54.0, 2.0);
    assert_eq!(s.len(), 200, "the births did not resolve");
    s.watch(Some(1001.0));
    assert!(!s.urgent.is_empty(), "the HIT queued no urgent check");
    rec.began += Duration::from_millis(10);
    let heavy = run_x(&mut s, &mut rec, &mut w, 3.0, 100.0, 46.0, 54.0, HEAVY_US);
    let left = heavy.most_left_us;
    let floor = s.xcall_seen + s.batch_us + s.close_us + 2.0 * s.close_dev_us;
    let figures = format!(
        "frames over 250 µs {}, the longest {:.1} µs, pumps {}; the frame leaves at most \
         {left:.1} µs, the floor {floor:.1} µs, three calls as low as {:.1} µs",
        heavy.over_250,
        heavy.longest_us,
        heavy.pumps,
        3.0 * heavy.least_xcall_us
    );
    eprintln!("{figures}");
    // The regime: the decayed estimate alone would open the gate, and only
    // the floor holds it.
    assert!(
        3.0 * heavy.least_xcall_us < left && floor > left,
        "not the regime: {figures}"
    );
    assert_eq!(heavy.over_250, 0, "{figures}");
    assert!(heavy.urgent_waiting, "the check got a pump: {figures}");
    rec.began += Duration::from_millis(10);
    let light = run_x(&mut s, &mut rec, &mut w, 1.0, 100.0, 46.0, 54.0, 2.0);
    let wait = light.urgent_waits.first().copied();
    assert_eq!(
        light.over_250, 0,
        "light frames over 250 µs, the longest {:.1} µs",
        light.longest_us
    );
    // A tenth of a second, as for the urgent check beside a sweep.
    assert!(
        !light.urgent_waiting && wait.is_some_and(|f| f <= 10),
        "the check waited {wait:?} frames once the frames were light"
    );
}

/// The floor's clamp: at a share of 0.001, 200 frames a second and 2,000 µs
/// a second of system calls, the most a frame can have is about 145 µs, and
/// a measured call and batch of 60 µs each with their close need 123 µs,
/// past 0.8 of it. The call's estimate has decayed to 30 µs, as it does while
/// three of it pass `reach`. With full credit and 25 µs of fixed work the
/// frame leaves 120 µs, at least 0.8 of the most and below that need: the
/// gate opens and counts the pump as clamped.
#[test]
fn the_gate_opens_under_the_clamp_and_counts_it() {
    let c = GateCase {
        share: 0.001,
        fps: 200.0,
        syscall_per_s: 2000.0,
        debt: -CREDIT_CAP_US,
        fixed: 25.0,
        x: 30.0,
        seen: 60.0,
        batch: 60.0,
        close: 2.0,
        dev: 0.5,
        reserve: None,
        sub_row: None,
    };
    let (mut s, rec) = c.sampler();
    s.slice(&rec, rec.began);
    let top = s.top();
    let left = c.left(&s);
    let floor = c.floor(&s);
    let figures = format!(
        "floor {floor:.1} µs, 0.8 of the most {:.1} µs, left {left:.1} µs",
        0.8 * top
    );
    assert!(
        floor > 0.8 * top && left >= 0.8 * top && left < floor,
        "{figures}"
    );
    let now = rec.began + Duration::from_nanos((c.fixed * 1000.0) as u64);
    assert!(s.gate(&rec, now), "{figures}");
    assert_eq!(s.clamped_pumps, 1, "{figures}");
}

/// A warehouse batch is one row without two clock reads, so it teaches the
/// row tiers' shared fixed part from its time less the tier's mean row cost.
/// Each airbase's stock makes its read cost differ: here 20 to 100 µs over
/// five airbases, read every 5 s beside an enumeration, the host's sweep and
/// twenty subscribed units. A one-row batch corrects its tier's cost only
/// downward, so the warehouses' cost settles at the cheapest airbase and
/// each dearer read puts its excess into the shared part: measured, it rose
/// to 42.8 µs against the real 40 µs. That side is safe, as the planner then
/// plans fewer rows; the bound is the measured drift with a margin. The
/// warehouse estimate at the cheapest airbase is main's rule and plans a
/// dear airbase's read short: one frame in the three runs passes 250 µs (at
/// 200 frames a second), an open item shared with main.
#[test]
fn warehouse_reads_that_cost_more_at_some_airbases_leave_the_fixed_part_near_its_own() {
    for (share, fps) in [(0.05, 120.0), (0.1, 100.0), (0.1, 200.0)] {
        let rates = Rates {
            enumeration_s: 20.0,
            warehouse_s: 5.0,
            ..Rates::default()
        };
        let mut s = Sampler::new(rates, 0.07);
        let mut rec = Rec::new(share, 1e6 / fps);
        let mut w = world(300, 40, 5);
        w.base_us = Some(vec![20.0, 100.0, 40.0, 80.0, 60.0]);
        w.sweep = Some((19.5, 14.7));
        w.batch_us = 40.0;
        w.close_us = 2.2;
        w.enum_step_us = Some(10.0);
        w.tier_us[Tier::Subscribed.index()] = Some(32.0);
        s.set_campaign(1);
        for i in 1..=20 {
            w.objects.get_mut(&(1000 + i)).unwrap().name = unit_name(i);
        }
        let (mut other, mut least, mut most) = (0, f64::INFINITY, 0.0f64);
        for i in 0..60u64 {
            if i == 1 {
                s.subscribe(1.0, true, &(1..=20).collect::<Vec<_>>());
            }
            if i > 0 {
                rec.began += Duration::from_nanos((1e9 / fps) as u64);
            }
            let r = run_x(&mut s, &mut rec, &mut w, 1.0, fps, 46.0, 50.0, 2.0);
            other += r.over_250_other;
            if i >= 10 && s.batch_us > 0.0 {
                least = least.min(s.batch_us);
                most = most.max(s.batch_us);
            }
        }
        let figures = format!(
            "share {share}, {fps} fps: the shared part from 10 s {least:.1} to {most:.1} µs \
             against 40 µs, warehouse row {:.1} µs, frames over 250 µs outside first \
             measurements {other}",
            s.tiers[Tier::Warehouses.index()].cost
        );
        assert!(
            s.tiers[Tier::Warehouses.index()].cost > 0.0,
            "no warehouse read: {figures}"
        );
        assert!(least >= 38.0 && most <= 46.0, "{figures}");
        assert!(other <= 1, "{figures}");
    }
}

/// Survey cases 2872 and 3912 (seed 20261120, 4,000 cases) and the wide
/// property's shrunk case: share 0.05 or 0.01, twenty subscribed units read
/// with their attitude at 32 µs a row. Each pump for them takes its first
/// row even when it does not fit, and the floor held no row: 299 of 9,500
/// frames (2872) and 27 of 2,150 (3912) ran 2 to 6 µs past 250 µs. Where the
/// most a frame can have is within that row of the cap, the floor holds it
/// (`Sampler::forced_sub_row`): it decides 304 gates in 2872 and 23 in
/// 3912, each a frame that left the floor without the row and not with it.
#[test]
fn a_pump_for_attitude_rows_holds_its_forced_row_in_the_floor() {
    let cases = [
        (
            WaitCase {
                share: 0.05,
                fps: 191.059_127_830_578_2,
                units: 1773,
                call_us: 48.377_563_453_002_1,
                batch_us: 59.722_254_075_859_11,
                births: 0,
                checks: true,
                enumeration: Some((6.008_059_859_092_874, 687.0)),
                attitude: true,
            },
            0,
        ),
        (
            WaitCase {
                share: 0.05,
                fps: 44.398_320_229_810_45,
                units: 1595,
                call_us: 50.259_762_920_024_826,
                batch_us: 61.627_946_403_685_144,
                births: 0,
                checks: false,
                enumeration: Some((32.128_393_531_707_95, 687.0)),
                attitude: true,
            },
            0,
        ),
        // One frame in 4,950 remains: a late enumeration's guard row after
        // births filled the pump, as under main's rule (23 frames there).
        (
            WaitCase {
                share: 0.01,
                fps: 100.781_767_368_085_47,
                units: 385,
                call_us: 44.789_658_518_190_06,
                batch_us: 59.793_457_778_302_85,
                births: 71,
                checks: false,
                enumeration: Some((5.0, 10.0)),
                attitude: true,
            },
            1,
        ),
    ];
    for (c, most) in cases {
        let (s, f, _) = wait_run(&c);
        let figures = format!("{c:?}: frames {f:?}, gates the row shut {}", s.row_shuts);
        assert!(f.over <= most, "{figures}");
        assert!(s.row_shuts > 0, "{figures}");
        assert!(wait_failures(&c).0.is_empty(), "{figures}");
    }
}

/// At the default share above about 46 frames a second, the most a frame
/// can have, `A − c + 150` µs, stays more than a subscribed row below the
/// slice's cap (about 200 µs at 60 frames a second, 177 µs at 110): the
/// floor is `N`, and a pump for the attitude rows is gated as before. With
/// a frame that could reach the cap the same state would hold the row, as
/// it does at lower frame rates
/// (`at_30_frames_a_second_the_default_share_holds_the_row_as_main_plays`).
#[test]
fn at_the_default_share_the_floor_holds_no_forced_row() {
    for fps in [60.0, 110.0] {
        let c = WaitCase {
            share: 0.003,
            fps,
            units: 300,
            call_us: 25.0,
            batch_us: 12.0,
            births: 0,
            checks: false,
            enumeration: None,
            attitude: true,
        };
        let (mut s, _, _) = wait_run_for(&c, false, 10);
        // A batch's worth of subscribed rows owed and no enumeration ahead of
        // them: the pump is for them.
        s.tiers[Tier::Subscribed.index()].credit = 20.0;
        s.enumeration = None;
        s.enum_due = false;
        let (top, cap) = (s.top(), s.slice_cap());
        let row = s.tiers[Tier::Subscribed.index()].cost;
        let figures = format!("{fps} fps: top {top:.1} µs, cap {cap:.1} µs, row {row:.1} µs");
        assert!(row > 0.0 && s.subscribed_plans_first(cap), "{figures}");
        assert_eq!(s.forced_sub_row(top, cap, cap), 0.0, "{figures}");
        assert_eq!(s.forced_sub_row(cap, cap, cap), row, "{figures}");
    }
}

/// At the default share and 30 frames a second the most a frame can have is
/// the slice's cap (244 µs), so the floor holds the subscribed row
/// (`A − c ≥ cap − r_s − 150` below about 46 frames a second). Normal play
/// there, with 300 units, twenty subscribed with their attitude, 60 births,
/// a check a second and the call and a batch's fixed part at 25 and 12 µs,
/// keeps every property of [`wait_failures`], passes no frame over 250 µs,
/// and pumps and sweeps within a tenth of main's rule (measured: 347
/// pumps against 338, 4,679 positions swept against 4,787). The tenth is
/// this test's own tolerance: the run's counts move by a few percent with
/// any change to the gate, and no owner target rests on them. The row
/// decides no gate here: the gate's own term, three calls and fixed parts
/// or `reach`, stays above `N + r_s`, so normal play is unchanged because
/// the rule never acts (host model: no gate in 50 s at 30 or 40 frames a
/// second, with the call and fixed part at 25/12, 5/60, 10/40, 40/5, 60/60
/// or 15/25 µs). Where it acts, at share 0.05, see
/// `a_pump_for_attitude_rows_holds_its_forced_row_in_the_floor`.
#[test]
fn at_30_frames_a_second_the_default_share_holds_the_row_as_main_plays() {
    let c = WaitCase {
        share: 0.003,
        fps: 30.0,
        units: 300,
        call_us: 25.0,
        batch_us: 12.0,
        births: 60,
        checks: true,
        enumeration: None,
        attitude: true,
    };
    let (mut s, f, seconds) = wait_run(&c);
    let (_, main_f, main_seconds) = wait_run_for(&c, true, 50);
    let pumps = |w: &[WaitSecond]| w.iter().map(|w| w.pumps).sum::<usize>() as f64;
    let swept = |w: &[WaitSecond]| w.iter().map(|w| w.swept).sum::<u64>() as f64;
    let (failures, _) = wait_failures(&c);
    let figures = format!(
        "frames {f:?}, main {main_f:?}; pumps {} against {}, swept {} against {}; \
         failures {failures:?}",
        pumps(&seconds),
        pumps(&main_seconds),
        swept(&seconds),
        swept(&main_seconds)
    );
    assert!(failures.is_empty(), "{figures}");
    assert_eq!(f.over + f.clamped, 0, "{figures}");
    assert_eq!(s.row_shuts, 0, "{figures}");
    assert!(
        (pumps(&seconds) / pumps(&main_seconds) - 1.0).abs() <= 0.1,
        "{figures}"
    );
    assert!(
        (swept(&seconds) / swept(&main_seconds) - 1.0).abs() <= 0.1,
        "{figures}"
    );
    // The rule is live here: with the attitude rows owed, the floor holds
    // their row.
    s.tiers[Tier::Subscribed.index()].credit = 20.0;
    let (top, cap) = (s.top(), s.slice_cap());
    let row = s.tiers[Tier::Subscribed.index()].cost;
    assert_eq!(top, cap, "{figures}");
    assert!(row > 0.0, "{figures}");
    assert_eq!(s.forced_sub_row(top, cap, cap), row, "{figures}");
}

/// The attitude rows alone on a slow host under the clamp: the default share
/// at 250 frames a second with a 2,000 µs system call each second, the call
/// and a batch's fixed part at 62 µs, twenty units subscribed with their
/// attitude and nothing else waiting. The floor `N` passes 0.8 of the most a
/// frame can have; the pumps for the attitude rows still come under the
/// clamp in every 5 s, and no frame passes 250 µs outside the clamp and
/// first measurements. Main's rule gives them no pump after the first
/// second. The sweep here reads nothing after the first second: it waits for
/// the attitude rows' pump (`SweepWait::Subscribed`), the attitude-row hold,
/// an open item shared with main, so this test does not bound it.
#[test]
fn attitude_rows_alone_on_a_slow_host_get_their_pumps_under_the_clamp() {
    const FPS: f64 = 250.0;
    let mut s = Sampler::new(
        Rates {
            enumeration_s: 3600.0,
            ..Rates::default()
        },
        0.07,
    );
    let mut rec = Rec::new(0.003, 1e6 / FPS);
    let mut w = world(30, 0, 0);
    w.sweep = Some((19.5, 14.7));
    w.batch_us = 62.0;
    w.close_us = 2.2;
    w.tier_us[Tier::Subscribed.index()] = Some(32.0);
    s.set_campaign(1);
    for i in 1..=20 {
        w.objects.get_mut(&(1000 + i)).unwrap().name = unit_name(i);
    }
    let (mut clamped, mut other, mut need_over) = (0, 0, false);
    let mut seconds = Vec::new();
    for i in 0..60u64 {
        if i == 1 {
            s.subscribe(1.0, true, &(1..=20).collect::<Vec<_>>());
        }
        if i > 0 {
            rec.began += Duration::from_nanos((1e9 / FPS) as u64);
        }
        let swept = w.swept;
        let r = run_x(&mut s, &mut rec, &mut w, 1.0, FPS, 2000.0, 62.0, 2.0);
        clamped += r.reports.iter().map(|r| r.clamped_pumps).sum::<u64>();
        other += r.over_250_other;
        need_over |= s.pump_need() > 0.8 * s.top();
        seconds.push((r.pumps, w.swept - swept));
    }
    let figures = format!(
        "clamped {clamped}, frames over 250 µs outside the clamp and first measurements \
         {other}, sweep waits {:?}, seconds (pumps, swept) {seconds:?}",
        w.waits
    );
    assert!(need_over && clamped > 0, "{figures}");
    assert_eq!(other, 0, "{figures}");
    for window in seconds[5..].windows(5) {
        assert!(window.iter().any(|&(p, _)| p > 0), "{figures}");
    }
}

/// A run under the clamp: thirty units at the default share at 250 frames a
/// second with a 2,000 µs system call each second, the call and a batch's fixed part at
/// 62 µs. The most a frame can have is then about 154 µs, and one measured
/// call, a batch's fixed part and its close pass 0.8 of it. Sixty births at
/// 20 s get their pumps under the clamp: every one resolves, the clamped
/// pumps are counted, and no other frame passes 250 µs.
#[test]
fn births_get_their_pumps_under_the_clamp() {
    const FPS: f64 = 250.0;
    let mut s = Sampler::new(
        Rates {
            enumeration_s: 3600.0,
            ..Rates::default()
        },
        0.07,
    );
    let mut rec = Rec::new(0.003, 1e6 / FPS);
    let mut w = world(30, 0, 0);
    w.sweep = Some((19.5, 14.7));
    w.batch_us = 62.0;
    w.close_us = 2.2;
    let (mut clamped, mut pumps, mut over, mut other) = (0, 0, 0, 0);
    let mut need_over = false;
    for i in 0..60u64 {
        if i == 20 {
            for n in 31..=90 {
                w.spawn(1000 + n, object_kind::UNIT, format!("u{n}"), 5.0);
                s.birth_waits();
            }
        }
        if i > 0 {
            rec.began += Duration::from_nanos((1e9 / FPS) as u64);
        }
        let r = run_x(&mut s, &mut rec, &mut w, 1.0, FPS, 2000.0, 62.0, 2.0);
        clamped += r.reports.iter().map(|r| r.clamped_pumps).sum::<u64>();
        pumps += r.pumps;
        over += r.over_250;
        other += r.over_250_other;
        need_over |= s.pump_need() > 0.8 * s.top();
    }
    let figures = format!(
        "births pending {}, pumps {pumps}, clamped {clamped}, frames over 250 µs {over}, \
         outside the clamp and first measurements {other}, need {:.1} µs, 0.8 of the most \
         {:.1} µs",
        w.births.len(),
        s.pump_need(),
        0.8 * s.top()
    );
    assert!(need_over, "{figures}");
    assert!(w.births.is_empty(), "{figures}");
    assert!(clamped > 0, "{figures}");
    assert_eq!(other, 0, "{figures}");
}

/// The gate's state for the floor's properties: the costs it learned, the
/// frame's fixed work, and the sweep's savings when the host sweeps.
#[derive(Clone, Debug)]
struct GateCase {
    share: f64,
    fps: f64,
    syscall_per_s: f64,
    debt: f64,
    fixed: f64,
    x: f64,
    seen: f64,
    batch: f64,
    close: f64,
    dev: f64,
    reserve: Option<f64>,
    /// The subscribed tier's row cost, with their attitude rows owed
    /// instead of a birth.
    sub_row: Option<f64>,
}

fn gate_case() -> impl Strategy<Value = GateCase> {
    let quarter = SLICE_CAP_US / 4.0;
    (
        (
            0.001f64..0.2,
            10.0f64..200.0,
            0.0f64..2000.0,
            -CREDIT_CAP_US..300.0,
        ),
        (
            0.0f64..250.0,
            0.0..quarter,
            prop_oneof![Just(0.0), 0.1..quarter],
        ),
        (0.0..quarter, 0.0f64..20.0, 0.0f64..5.0),
        (
            proptest::option::of(0.0f64..200.0),
            proptest::option::of(1.0..quarter),
        ),
    )
        .prop_map(
            |(
                (share, fps, syscall_per_s, debt),
                (fixed, x, seen),
                (batch, close, dev),
                (reserve, sub_row),
            )| {
                GateCase {
                    share,
                    fps,
                    syscall_per_s,
                    debt,
                    fixed,
                    x,
                    seen,
                    batch,
                    close,
                    dev,
                    reserve,
                    sub_row,
                }
            },
        )
}

impl GateCase {
    /// A sampler and its link in this state; a birth waits so that a host
    /// that sweeps finds the pump worth its call and keeps its savings, or,
    /// with `sub_row`, twenty subscribed rows read with their attitude are
    /// owed, and the pump for them spends the savings.
    fn sampler(&self) -> (Sampler, Rec) {
        let mut rec = Rec::new(self.share, 1e6 / self.fps);
        rec.syscall = false;
        let mut s = Sampler::new(Rates::default(), 0.07);
        s.budget.syscall_per_s = self.syscall_per_s;
        s.budget.debt = self.debt;
        if let Some(fund) = self.reserve {
            s.set_direct(true);
            if self.sub_row.is_none() {
                s.birth_waits();
            }
            s.sweep_fund = fund;
        }
        if let Some(row) = self.sub_row {
            // The first slice's attach clears the subscription and asks for
            // an enumeration, which would take the pump's first batch.
            s.check_attach(&rec);
            s.enum_due = false;
            s.sub_attitude = true;
            s.tiers[Tier::Subscribed.index()].cost = row;
            s.tiers[Tier::Subscribed.index()].credit = 20.0;
        }
        s.xcall_us = self.x;
        s.xcall_seen = self.seen;
        s.batch_us = self.batch;
        s.close_us = self.close;
        s.close_dev_us = self.dev;
        (s, rec)
    }

    /// What a pump costs at least, `N`.
    fn need(&self) -> f64 {
        if self.seen > 0.0 {
            self.seen + self.batch + self.close + 2.0 * self.dev
        } else {
            0.0
        }
    }

    /// The gate's floor before its clamp: `N`, and the subscribed row when
    /// the pump is for them on a host that sweeps (no birth waits) and the
    /// most a frame can have is within that row of the slice's cap.
    fn floor(&self, s: &Sampler) -> f64 {
        let row = match (self.sub_row, self.reserve) {
            (Some(row), Some(_)) if s.top() >= s.slice_cap() - row => row,
            _ => 0.0,
        };
        self.need() + row
    }

    /// What the frame leaves the gate: the slice less the fixed work and
    /// the sweep's savings, which a pump for the subscribed rows may spend.
    fn left(&self, s: &Sampler) -> f64 {
        let reserved = if self.sub_row.is_some() {
            0.0
        } else {
            s.reserved()
        };
        s.slice_us() - self.fixed - reserved
    }
}

proptest! {
    // Most cases of the second property leave less than the floor and are
    // rejected, so the rejects may pass the default limit.
    #![proptest_config(ProptestConfig {
        cases: 2000,
        max_global_rejects: 100_000,
        rng_seed: proptest::test_runner::RngSeed::Fixed(20_261_120),
        ..ProptestConfig::default()
    })]

    /// The gate never opens on a frame that leaves less than the floor, the
    /// floor held to 0.8 of the most a frame can have; a pump that opens
    /// below the unclamped floor is counted as clamped.
    #[test]
    fn the_gate_never_opens_below_its_floor(c in gate_case()) {
        let (mut s, rec) = c.sampler();
        let t = rec.began;
        s.slice(&rec, t);
        let now = t + Duration::from_nanos((c.fixed * 1000.0) as u64);
        let left = c.left(&s);
        let floor = c.floor(&s).min(0.8 * s.top());
        let clamped = s.clamped_pumps;
        if s.gate(&rec, now) {
            prop_assert!(left >= floor, "left {left}, floor {floor}");
            prop_assert_eq!(
                s.clamped_pumps - clamped,
                u64::from(left < c.floor(&s)),
                "left {}, unclamped floor {}", left, c.floor(&s)
            );
        }
    }

    /// With full credit on every frame, a frame that leaves the floor and
    /// at least the gate's least budget opens the gate within 600 frames,
    /// whatever the call's estimate: it decays 1 % a frame from at most
    /// 62.5 µs while three of it pass `reach`, which is at least 0.8 of
    /// what the frame leaves. From 62.5 µs to 0.8 / 3 of 1 µs takes 543
    /// frames.
    #[test]
    fn a_frame_with_room_for_the_floor_opens_the_gate(c in gate_case()) {
        let (mut s, mut rec) = c.sampler();
        let fixed = Duration::from_nanos((c.fixed * 1000.0) as u64);
        s.budget.debt = -CREDIT_CAP_US;
        s.slice(&rec, rec.began);
        let left = c.left(&s);
        prop_assume!(left >= c.floor(&s).max(MIN_BUDGET_US));
        prop_assume!(c.reserve.is_none() || s.pump_worth(rec.began + fixed));
        let mut opened = None;
        for frame in 0..600 {
            if frame > 0 {
                rec.began += Duration::from_nanos((1e9 / c.fps) as u64);
                s.budget.debt = -CREDIT_CAP_US;
                s.slice(&rec, rec.began);
            }
            if s.gate(&rec, rec.began + fixed) {
                opened = Some(frame);
                break;
            }
        }
        prop_assert!(
            opened.is_some(),
            "shut for 600 frames: left {left}, floor {}, call's estimate now {}",
            c.floor(&s),
            s.xcall_us
        );
    }
}

/// A host that sweeps at a share of 0.05 and 100 frames a second, where the
/// most a frame can have is the slice's cap, twenty subscribed rows read
/// with their attitude owed at 32 µs a row, no debt, and a call estimate
/// decayed to 5 µs, so that only the floor shuts the gate. `N` is the
/// measured call `seen`, a batch's fixed part of 5 µs and its close, 2 µs
/// and twice 0.5 µs.
fn sub_row_case(seen: f64) -> GateCase {
    GateCase {
        share: 0.05,
        fps: 100.0,
        syscall_per_s: 0.0,
        debt: 0.0,
        fixed: 0.0,
        x: 5.0,
        seen,
        batch: 5.0,
        close: 2.0,
        dev: 0.5,
        reserve: Some(0.0),
        sub_row: Some(32.0),
    }
}

/// The gate of `s` on a frame that leaves `left` µs: whether it opened.
fn sub_row_gate(s: &mut Sampler, rec: &Rec, left: f64) -> bool {
    let fixed = s.slice_us() - left;
    s.gate(rec, rec.began + Duration::from_secs_f64(fixed / 1e6))
}

/// The forced subscribed row in the floor (coordinator ruling, 2026-11-21):
/// with `N` at 68 µs and the row at 32 µs, a frame that leaves 80 µs, at
/// least `N` and less than `N + r_s`, shuts the gate for room and the gate
/// records the row; the next sweep holds the larger of `N / 0.8` and
/// `N + r_s`, here 100 µs. A frame that leaves 110 µs opens it.
#[test]
fn the_floor_holds_the_forced_subscribed_row_and_the_hold_follows() {
    let c = sub_row_case(60.0);
    let (mut s, rec) = c.sampler();
    s.slice(&rec, rec.began);
    let (top, cap, need) = (s.top(), s.slice_cap(), c.need());
    let figures = format!("top {top:.1} µs, cap {cap:.1} µs, N {need:.1} µs");
    assert_eq!(top, cap, "{figures}");
    assert_eq!(c.floor(&s), need + 32.0, "{figures}");
    assert!(!sub_row_gate(&mut s, &rec, 80.0), "{figures}");
    assert!(s.room_shut, "{figures}");
    assert_eq!(s.room_row, 32.0, "{figures}");
    let hold = (need / 0.8).max(need + 32.0).min(top);
    assert_eq!(hold, need + 32.0, "{figures}");
    assert_eq!(s.room_hold(top), hold, "{figures}");
    // Without the forced row, the hold is `N / 0.8`, which is less.
    assert!(need / 0.8 < hold, "{figures}");
    assert!(sub_row_gate(&mut s, &rec, 110.0), "{figures}");
    assert_eq!(s.clamped_pumps, 0, "{figures}");
}

/// The clamp counts against `N + r_s`: with `N` at 168 µs and the row at
/// 32 µs, 0.8 of the most a frame can have (195.2 µs) lies between them. A
/// frame that leaves 197 µs opens the gate under the clamp and counts it.
#[test]
fn the_clamp_counts_a_pump_below_its_forced_subscribed_row() {
    let c = sub_row_case(160.0);
    let (mut s, rec) = c.sampler();
    s.slice(&rec, rec.began);
    let (top, need) = (s.top(), c.need());
    let figures = format!("top {top:.1} µs, N {need:.1} µs");
    assert!(need <= 0.8 * top && 0.8 * top < need + 32.0, "{figures}");
    assert!(sub_row_gate(&mut s, &rec, 197.0), "{figures}");
    assert_eq!(s.clamped_pumps, 1, "{figures}");
}

/// Births that take the pump's first batch leave the floor at `N`: with
/// births pending at 10 µs a birth and their balance paid, a frame that
/// leaves 80 µs leaves them a batch, and the gate opens.
#[test]
fn births_that_take_the_first_batch_hold_no_forced_row() {
    let c = sub_row_case(60.0);
    let (mut s, rec) = c.sampler();
    s.slice(&rec, rec.began);
    s.birth_waits();
    s.tiers[Tier::Births.index()].cost = 10.0;
    s.maintenance_us = 1e4;
    let (top, cap) = (s.top(), s.slice_cap());
    assert_eq!(s.forced_sub_row(top, cap, 80.0), 0.0);
    assert!(sub_row_gate(&mut s, &rec, 80.0));
}

/// Review round 3, #2: births pending and paid for, but in debt and dearer
/// than what the pump would have left, take no batch
/// (`Sampler::affordable`), so the planner forces the subscribed row first.
/// The gate asks the planner's own test (`Sampler::maintenance_rows`), and
/// the floor holds the row: a frame that leaves 80 µs, at least `N` (68 µs)
/// but less than `N + r_s`, shuts the gate. With room for a birth the floor
/// is `N` again. Counting births as first whenever they waited, the floor
/// held no row here.
#[test]
fn births_the_debt_holds_back_leave_the_forced_row_to_the_floor() {
    let mut c = sub_row_case(60.0);
    c.debt = 5.0;
    let (mut s, rec) = c.sampler();
    s.slice(&rec, rec.began);
    s.birth_waits();
    s.tiers[Tier::Births.index()].cost = 50.0;
    s.maintenance_us = 1e4;
    let (top, cap) = (s.top(), s.slice_cap());
    let figures = format!("top {top:.1} µs, cap {cap:.1} µs, debt {}", s.budget.debt);
    assert!(s.maintenance_may(Tier::Births), "{figures}");
    assert_eq!(s.forced_sub_row(top, cap, 80.0), 32.0, "{figures}");
    assert!(!sub_row_gate(&mut s, &rec, 80.0), "{figures}");
    assert_eq!(s.room_row, 32.0, "{figures}");
    // At 200 µs a birth fits what the pump would have: births go first.
    assert_eq!(s.forced_sub_row(top, cap, 200.0), 0.0, "{figures}");
}

/// Below a scale of 1 the floor holds no forced row: the pump's budget is a
/// share of what is left, and the row is not the frame's to hold.
#[cfg(feature = "faults")]
#[test]
fn below_scale_1_the_floor_holds_no_forced_row() {
    let c = sub_row_case(60.0);
    let (mut s, rec) = c.sampler();
    s.set_scale(0.5).unwrap();
    s.slice(&rec, rec.began);
    let (top, cap) = (s.top(), s.slice_cap());
    assert_eq!(s.forced_sub_row(top, cap, 80.0), 0.0);
    sub_row_gate(&mut s, &rec, 80.0);
    assert_eq!(s.room_row, 0.0);
}
