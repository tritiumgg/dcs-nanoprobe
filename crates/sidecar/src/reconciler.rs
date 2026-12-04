//! The reconciler (plan 4.4; spec/world.md, "Lifecycle"; spec/commands.md).
//!
//! Level-triggered: records are hints, the full enumeration is truth. Each
//! [`Reconciler::step`] reads what the agent wrote, folds it into the store,
//! then compares the store's desired state with what DCS holds and writes the
//! commands that close the difference. Facts (deaths) change the desired
//! state; drift (a group that should exist and does not, an order DCS has
//! not been given, an object that should be gone) is corrected.
//!
//! Every transition and every sequenced command is journalled before the
//! command that follows from it is written. The reconciler's own state,
//! the binding mirror included, is volatile: after a sidecar restart a new
//! one is built from the store ([`Reconciler::new`]), re-reads the binding
//! from the agent's enumeration, and resolves the commands it finds
//! unanswered at the agent's next `HELLO`.
//!
//! A death fact comes only from `OBJECT_GONE` with reason `DEAD`, which the
//! agent writes only for rows of its table: units and statics, never
//! scenery. `EVENT` records are hints and are counted, not read.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use nanoprobe_transport::codec::Lv;
use nanoprobe_transport::layout::{gap_class, kind, lifecycle as lc, result as rc};
use nanoprobe_transport::records::{
    Airbase, CommandHeader, CommandResult, Hello, MissionStart, Rates, Warehouse,
};

use crate::ids::{self, CampaignId, EntityId, NameKind};
use crate::intents::{self, Compiled, Intent, Target};
use crate::lifecycle::{State, Trigger};
use crate::sim::wire::{Body, Command, Input, Object, ObjectGone, Seen, gone_reason, lv, opcode};
use crate::sim::{RawRecord, SimAdapter};
use crate::stock::{Item, Stock};
mod adopt;
mod bound;
mod debris;
mod players;
mod ruins;

use crate::store::{
    Authority, CapturedMore, Entry, Flight, Group, Journalled, Kind, LeftAs, Loaded, LostPolicy,
    Outcome, Point, ReadStamp, Store, Unit, UnitState,
};

/// `S_EVENT_TAKEOFF` and `S_EVENT_LAND`, which set a unit's flight state at
/// once (spec/world.md, "Flight state"; IDs LIVE, lua/mock/api/server.txt).
const EVENT_TAKEOFF: u32 = 3;
const EVENT_LAND: u32 = 4;
/// The `event_field` codes of an event's model time and its initiator
/// (spec/records.md, "Codes: event_field").
const FIELD_TIME: u64 = 1;
const FIELD_INITIATOR: u64 = 2;

/// A `NOT_READY` hold: the revision, the lifecycle change count and the FRAME
/// count at the answer.
type NotReady = (u64, u64, u64);

/// A spawn, order, destroy, capture or extension answered `NOT_READY` is not
/// sent again until a lifecycle change, a `HELLO`, or this many FRAMEs are
/// read since the answer. A NOT_READY with no lifecycle cause (a pump that
/// never reached `command`, a shim reloaded without a LIFECYCLE record) would
/// otherwise hold until the next `HELLO`. One FRAME comes per pump, so 300 is
/// a few seconds of a running mission: slow enough that a shim that is still
/// starting is not asked every frame, quick enough that a lost cause is
/// retried.
pub const NOT_READY_HOLD_FRAMES: u64 = 300;

const HOLD_SPAWN: u8 = 0;
const HOLD_ORDER: u8 = 1;
const HOLD_DESTROY: u8 = 2;
const HOLD_CAPTURE: u8 = 3;
const HOLD_OPTION: u8 = 4;
const HOLD_BASES: u8 = 5;
const HOLD_COUNTRIES: u8 = 6;

/// Results of effects and queries kept for the API to read.
const EFFECT_RESULTS_KEPT: usize = 1024;

/// The reconciler's settings (spec/config.md, `[world]`).
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// Spawns unanswered at a time outside the restore burst, so at most
    /// this many reach DCS in one frame (spec/world.md, "Authority").
    pub materialize_per_frame: usize,
    /// The default policy for a lost group.
    pub on_lost: LostPolicy,
    /// Refused or unknown destroys of one entity before the reconciler stops
    /// sending them: a dematerializing entity goes `lost`. At least 1; a 0
    /// counts as 1.
    pub destroy_retries: u32,
    /// `removed_keep_h`, in milliseconds: how long a removed entity's rows
    /// stay before the purge may take them (spec/world.md, "Removal").
    pub removed_keep_ms: u64,
    /// `dead_keep_h`, in milliseconds: how long a dead group stays before it
    /// expires; 0 never (spec/world.md, "Expiry").
    pub dead_keep_ms: u64,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            materialize_per_frame: 1,
            on_lost: LostPolicy::Report,
            destroy_retries: 3,
            removed_keep_ms: 3_600_000,
            dead_keep_ms: 86_400_000,
        }
    }
}

/// What the reconciler counted, for tests and metrics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Records that did not decode.
    pub undecodable: u64,
    /// Records of a kind the reconciler does not read.
    pub other: u64,
    /// Results for no command the reconciler holds.
    pub stray_results: u64,
    /// Objects with a platform name of another campaign.
    pub foreign: u64,
    /// Objects with no platform name.
    pub unmanaged: u64,
    /// Enumerations used.
    pub enumerations: u64,
    /// Enumerations thrown away: a count mismatch or a gap.
    pub enumerations_discarded: u64,
    /// `EVENT` records read.
    pub events: u64,
    /// Records about an entity already `dead`. They change nothing, except
    /// that a death in DCS of the object the store knows of a dead static
    /// marks that DCS holds its ruin (spec/world.md, "Ruins").
    pub after_dead: u64,
    /// `OBJECT` and `OBJECT_GONE` records stamped with another campaign than
    /// the store's (campaign 0 included): their binding names no entity of
    /// this campaign, and they are dropped.
    pub other_campaign: u64,
    /// `OBJECT_GONE` records whose binding names no unit of the group it
    /// gives.
    pub bad_binding: u64,
    /// Death facts for a member that had left as `MISSING` or `REMOVED`.
    pub late_deaths: u64,
    /// Death facts that corrected a `REMOVED`: the agent's classifier called
    /// a kill a removal.
    pub classifier_faults: u64,
    /// Death facts for an object from before a respawn: journalled, and they
    /// mark nothing.
    pub stale_deaths: u64,
    /// `MISSING` and `REMOVED` records for an object from before a respawn.
    pub stale_leaves: u64,
    /// Units a death fact named that an `OBJECT` showed alive again.
    pub revivals: u64,
    /// Lost groups the respawn policy held back: a member left as `MISSING`
    /// or `REMOVED` and nothing explains it. One count per group each time it
    /// begins to be held.
    pub respawns_held: u64,
    /// `ENUMERATE` commands sent because the reconciler asked for whole
    /// `OBJECT` records (a `SEEN` of an object it could not resolve).
    pub enumerate_requests: u64,
    /// `OBJECT` records whose coalition differs from the one the country map
    /// gives for the object's country (spec/commands.md, `COUNTRIES`).
    pub coalition_disagreements: u64,
    /// `DAMAGE` commands sent to give a spawned unit its captured life.
    pub lives_restored: u64,
    /// Those that DCS did not apply, or that could not be sent: the unit
    /// runs at the life DCS gave it, and the next life sample says so.
    pub lives_lost: u64,
    /// `AIRBASE_OWNER` and `WAREHOUSE_SET` commands that carried a revised
    /// FARP's old owner or stock to its new airbase (spec/world.md,
    /// "Revising a static").
    pub carried: u64,
    /// `AIRBASE_OWNER` and `WAREHOUSE_SET` commands that restored an airbase's
    /// last known owner or stock after a new generation (spec/world.md,
    /// "Airbase owner and stock").
    pub restored: u64,
    /// Ruins DCS spawned: `STATIC_SPAWN`s with `dead = true` answered
    /// `APPLIED` (spec/world.md, "Ruins").
    pub ruins_spawned: u64,
    /// Ruin spawns DCS refused, or the agent rejected for good: not sent
    /// again in that generation.
    pub ruins_refused: u64,
    /// Destroys written for a live object bound to a dead static.
    pub ruins_revived: u64,
    /// Death facts dropped because their unit was purged.
    pub purged_deaths: u64,
    /// Drift destroys written for objects whose names are of entities the
    /// store does not hold (`bound.rs`).
    pub orphan_destroys: u64,
    /// Adoptions the store refused: an ID it holds as a managed entity, or
    /// no mission loaded (`adopt.rs`).
    pub adopt_refused: u64,
}

impl Counters {
    /// Add another reconciler's counts.
    pub fn add(&mut self, o: Counters) {
        self.undecodable += o.undecodable;
        self.other += o.other;
        self.stray_results += o.stray_results;
        self.foreign += o.foreign;
        self.unmanaged += o.unmanaged;
        self.enumerations += o.enumerations;
        self.enumerations_discarded += o.enumerations_discarded;
        self.events += o.events;
        self.after_dead += o.after_dead;
        self.bad_binding += o.bad_binding;
        self.other_campaign += o.other_campaign;
        self.late_deaths += o.late_deaths;
        self.classifier_faults += o.classifier_faults;
        self.stale_deaths += o.stale_deaths;
        self.stale_leaves += o.stale_leaves;
        self.revivals += o.revivals;
        self.respawns_held += o.respawns_held;
        self.enumerate_requests += o.enumerate_requests;
        self.coalition_disagreements += o.coalition_disagreements;
        self.adopt_refused += o.adopt_refused;
        self.lives_restored += o.lives_restored;
        self.lives_lost += o.lives_lost;
        self.ruins_spawned += o.ruins_spawned;
        self.ruins_refused += o.ruins_refused;
        self.ruins_revived += o.ruins_revived;
        self.purged_deaths += o.purged_deaths;
        self.orphan_destroys += o.orphan_destroys;
    }
}

/// One part of an airbase's state: its owner or its stock. Each part
/// restores and becomes play on its own (spec/world.md, "Airbase owner and
/// stock").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Part {
    /// The owner, sampled by `AIRBASE`.
    Owner,
    /// The stock, sampled by `WAREHOUSE`.
    Stock,
}

impl Part {
    /// The part an `AIRBASE_OWNER` (true) or `WAREHOUSE_SET` (false) sets.
    fn of(owner: bool) -> Part {
        if owner { Part::Owner } else { Part::Stock }
    }

    /// Whether the samples gave a value of this part.
    fn sampled(self, b: &BaseSeen) -> bool {
        match self {
            Part::Owner => b.coalition.is_some(),
            Part::Stock => b.stock.is_some(),
        }
    }
}

/// The owner or the stock an airbase is owed once, by name and part: a
/// revised FARP's old airbase's, or the last known value after a new
/// generation (spec/world.md, "Revising a static", "Airbase owner and
/// stock"). The part's samples are not play until its command was answered.
#[derive(Clone, Debug)]
struct Restore {
    /// The value to restore, in the field of its part: what the samples last
    /// said of the old airbase, or the store's last known value.
    target: BaseSeen,
    /// A revised FARP's carry, counted apart.
    carried: bool,
    /// Its commands are written.
    sent: bool,
    /// Those commands not yet answered.
    inflight: u32,
}

/// What the latest samples say about one airbase and its warehouse.
#[derive(Clone, Debug, Default)]
struct BaseSeen {
    /// The airbase's object ID: a FARP's is its static's.
    object: u64,
    coalition: Option<u32>,
    stock: Option<Stock>,
}

/// How an effect or a query the API sent ended, kept for the API to read.
#[derive(Clone, Debug)]
pub struct EffectResult {
    /// The outcome (spec/errors.md).
    pub outcome: Outcome,
    /// The agent's result, absent when it was lost or the agent never took
    /// the command.
    pub result: Option<CommandResult>,
}

/// One row of the binding mirror: a DCS object of the loaded mission and the
/// entities it is bound to (plan 4.4, "Binding").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Binding {
    /// The unit, or the static.
    pub unit: EntityId,
    /// Its group, or the static.
    pub group: EntityId,
    /// The DCS group ID, 0 for a static.
    pub dcs_group: u64,
}

/// The bind-lag diagnostic's state ([`Reconciler::measure_binds`]).
#[derive(Debug, Default)]
struct BindLags {
    /// The units of applied spawns with no `OBJECT` yet, and when their
    /// spawn's result was read.
    waiting: HashMap<EntityId, std::time::Instant>,
    /// The lags measured and not yet taken, ms.
    ms: Vec<u64>,
    /// Of those, the units whose `OBJECT` came after their spawn's result.
    late: u64,
}

/// The most units and lags the diagnostic holds.
const BIND_LAGS_MAX: usize = 65_536;

#[derive(Clone, Debug)]
struct EnumRun {
    id: u64,
    before: BTreeSet<u64>,
    found: BTreeSet<u64>,
    /// `OBJECT` records of the enumeration.
    count: u32,
    /// `SEEN` IDs of the enumeration.
    seen: u32,
    gap: bool,
    /// The step's wall-clock time when it began.
    began_ms: u64,
}

/// The reconciler.
#[derive(Debug)]
pub struct Reconciler {
    cfg: Config,
    /// The plan's work set and the campaign, agent boot, generation and
    /// theater it was built for (`bound.rs`).
    work: BTreeSet<EntityId>,
    work_key: Option<(u64, u64, u32, String)>,
    /// When the purge and the expiry next look, in the step's clock.
    next_bound_ms: u64,
    /// The step's wall-clock time when the last full enumeration used began.
    enum_used_from_ms: Option<u64>,
    /// Objects in DCS of entities the store does not hold, by the entity a
    /// destroy names, in the loaded generation (`bound.rs`).
    orphans: BTreeMap<EntityId, bound::Orphan>,
    /// The boot of the agent last attached, 0 for none since this start.
    agent_boot: u64,
    /// A `HELLO` was read and no write has failed since.
    attached: bool,
    /// The epoch in use, 0 until the first `HELLO` after a start.
    epoch: u64,
    next_seq: u64,
    lifecycle: u32,
    /// The agent boot, generation and active campaign of the last `FRAME`,
    /// replays included, which stamp the records after it.
    stamp: (u64, u32, u64),
    /// The agent boot and the wall-clock time minus the agent's real time,
    /// from its last live `FRAME`: what a sample's stamp is dated by, as
    /// the API's event stamps are.
    wall_offset: Option<(u64, f64)>,
    inflight: Inflight,
    /// The binding mirror, by DCS object ID, for the loaded mission.
    binding: HashMap<u64, Binding>,
    run: Option<EnumRun>,
    /// Objects whose `OBJECT` named a unit the store does not hold, with the
    /// unit and whether an enumeration was asked for since. A `SEEN` for one
    /// cannot resolve it. Once the store holds the unit, the first `SEEN` of
    /// the object asks for an enumeration of whole `OBJECT` records, once. An
    /// object whose unit the store never gains asks for nothing: a repeated
    /// `OBJECT` cannot resolve it.
    unresolved: BTreeMap<u64, (EntityId, bool)>,
    /// A `GAP` of events was read and no enumeration without `SEEN` IDs was
    /// used since: an enumeration with `SEEN` IDs is discarded.
    guard: bool,
    enum_wanted: bool,
    /// The order revision the agent holds per group, as far as the reconciler
    /// knows, in the loaded generation.
    order_held: HashMap<EntityId, u64>,
    /// An order revision DCS refused; not sent again until it changes. The
    /// flag says the answer was `NOT_BOUND`: DCS held none of the group.
    order_refused: HashMap<EntityId, (u64, bool)>,
    /// A test diagnostic, off unless [`Reconciler::measure_binds`] turned it
    /// on: the time from a spawn's result to each unit's `OBJECT`.
    bind_lags: Option<BindLags>,
    /// The revision of each extension the agent holds, as far as answers
    /// show, in this agent boot and campaign.
    ext_held: HashMap<String, u64>,
    /// An extension revision the agent refused: not sent again until the
    /// revision changes.
    ext_refused: HashMap<String, u64>,
    /// An extension revision the agent answered `NOT_READY`, with the
    /// lifecycle change count and the FRAME count at the answer: not sent
    /// again until the revision, a lifecycle change or the agent's `HELLO`
    /// changes, or [`NOT_READY_HOLD_FRAMES`] FRAMEs are read.
    ext_not_ready: HashMap<String, NotReady>,
    /// A spawn, order, destroy or capture of one entity the agent answered
    /// `NOT_READY` (the key's `u8` is a `HOLD_` constant), held under the same
    /// rule as extensions. A destroy or capture has revision 0.
    cmd_not_ready: HashMap<(EntityId, u8), NotReady>,
    /// FRAMEs read: the second clock of the `NOT_READY` holds.
    frames_read: u64,
    /// LIFECYCLE records read, and FRAMEs that changed the state: the clock
    /// the `NOT_READY` holds run on. `plan` sees only RUNNING and PAUSED, so
    /// a state value cannot tell a restart from no change.
    lifecycle_changes: u64,
    /// The extension each `EXTENSION_SET` in flight names, by (epoch, seq).
    ext_sent: HashMap<(u64, u64), String>,
    /// Marks, drawings, menu items and extension removals (`players.rs`).
    pins: players::PinState,
    /// Drift destroys (of an entity DCS should not hold) refused or unknown,
    /// by entity, in the loaded generation. At the limit they stop.
    drift_destroy_failures: HashMap<EntityId, u32>,
    /// A spawn the agent rejected with a code that a resend cannot fix, by
    /// spec revision and generation; not sent again until either changes.
    spawn_rejected: HashMap<EntityId, (u64, u32)>,
    /// A restored unit's life, as DCS reads it, held until the `DAMAGE` that
    /// sets it is applied: a sample or capture before then, at the life the
    /// spawn gave, does not replace it (spec/world.md, "Spawn state"). By
    /// unit, with the (epoch, seq) of that `DAMAGE`. The life is None for a
    /// unit whose life is the percentage a `PutGroup` asked for: the store
    /// keeps that percentage until the `DAMAGE` is applied.
    life_held: HashMap<EntityId, (Option<f32>, (u64, u64))>,
    /// The DCS object ID of the ruin spawned for each dead static in the
    /// loaded generation, from the spawn's `RESULT` (`ruins.rs`).
    ruin_object: HashMap<EntityId, u64>,
    /// The controller options the current spawn of each group applied.
    option_held: HashMap<EntityId, BTreeMap<u32, Lv>>,
    /// An option value DCS refused, by group and option; not sent again until
    /// the value changes or the group is spawned again.
    option_refused: HashMap<(EntityId, u32), Lv>,
    /// The group, option and value each `GROUP_OPTION` in flight names.
    opt_sent: HashMap<(u64, u64), (EntityId, u32, Lv)>,
    /// What the latest samples say, by airbase name, in the loaded
    /// generation.
    bases: BTreeMap<String, BaseSeen>,
    /// The airbase parts whose samples are play in this generation: the
    /// store's last known value follows them, and the desired value may
    /// follow them.
    play: HashSet<(String, Part)>,
    /// The desired-owner revision sent per airbase in this generation.
    owner_sent: HashMap<String, u64>,
    /// The desired-stock revision sent per airbase in this generation.
    stock_sent: HashMap<String, u64>,
    /// The airbase each `AIRBASE_OWNER` (true) or `WAREHOUSE_SET` (false) in
    /// flight names.
    base_sent: HashMap<(u64, u64), (bool, String, u32, Stock)>,
    /// Owners per airbase that `AIRBASE_OWNER` commands applied since the
    /// airbase's last sample. A sample showing one is our effect, not a fact.
    own_owner: HashMap<String, Vec<u32>>,
    /// The same for the stocks `WAREHOUSE_SET` commands applied.
    own_stock: HashMap<String, Vec<Stock>>,
    /// What the samples said of an airbase whose object went
    /// (`base_gone`), kept until a heliport's spawn of the name resolves or
    /// the generation ends: the old FARP's owner and stock, for the carry.
    gone_seen: HashMap<String, BaseSeen>,
    /// The parts of such an airbase that were play when its object went:
    /// only a part that was play or restoring is carried.
    gone_play: HashSet<(String, Part)>,
    /// The owner or stock owed once to an airbase where no desired value is
    /// set, by name and part: the last known values after a new generation,
    /// or a revised FARP's old airbase's (spec/world.md, "Airbase owner and
    /// stock", "Revising a static").
    restores: HashMap<(String, Part), Restore>,
    /// The `AIRBASE_OWNER` and `WAREHOUSE_SET` in flight that restore an
    /// airbase: one that does not apply for now goes back into `restores`.
    restore_sent: HashSet<(u64, u64)>,
    /// The airbase and delta of each `WAREHOUSE_ADJUST` in flight.
    adjust_sent: HashMap<(u64, u64), (String, Stock)>,
    /// The rates last written since the last `HELLO`.
    rates_sent: Option<Rates>,
    /// The units the players occupy, which `SUBSCRIBE` names (`players.rs`).
    subscribe_want: BTreeSet<EntityId>,
    /// The set last written since the last `HELLO`.
    subscribe_sent: Option<BTreeSet<EntityId>>,
    /// The unmanaged units players occupy, bound by the sidecar (`adopt.rs`).
    adopted: adopt::Adopted,
    /// The agent's `COUNTRIES` answer for this generation is in the store.
    countries_held: bool,
    /// Results of effects and queries, by (epoch, seq), for the API.
    effects: BTreeMap<(u64, u64), EffectResult>,
    /// Whole-map `CLEAR_DEBRIS` clears whose tiles are answering (`debris.rs`).
    debris_batches: Vec<debris::Batch>,
    /// Clears of one volume in flight, by (epoch, seq) (`debris.rs`).
    debris_single: BTreeSet<(u64, u64)>,
    /// What the reconciler saw of the mission DCS runs, for the driver to
    /// take with [`Reconciler::take_notes`].
    notes: Vec<MissionNote>,
    /// A generation seen before its mission's name: its agent boot and
    /// number, and the clock the generation before it had reached.
    unnamed: Option<(u64, u32, Option<i64>)>,
    /// The restore burst is on (spec/persistence.md, "Restore burst").
    burst: bool,
    /// `CAMPAIGN` was written since the last `HELLO`.
    campaign_sent: bool,
    /// A full enumeration was used since this reconciler started, since the
    /// last `HELLO` and since the last `GAP` of events: until then the mirror
    /// may lack objects DCS holds.
    enumerated: bool,
    /// Groups lost to failed destroys that no full enumeration begun since
    /// has ended, with the enumeration in progress at the loss, if any. DCS
    /// may still hold their objects, or a member may have left with no
    /// record: the respawn policy waits for an enumeration, whose end marks
    /// such a member missing (spec/world.md, "Respawn gate").
    lost_unread: BTreeMap<EntityId, Option<u64>>,
    /// Lost groups the respawn policy is holding back now.
    held: BTreeSet<EntityId>,
    counters: Counters,
}

/// A generation of the mission DCS runs began, and what the sidecar made of
/// it (spec/persistence.md, "No work outside the campaign's mission").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GenerationNote {
    /// The agent boot.
    pub agent_boot: u64,
    /// The generation.
    pub generation: u32,
    /// The mission file name DCS reports, empty when DCS holds none.
    pub mission: String,
    /// It is the campaign's mission.
    pub campaign: bool,
    /// A load the sidecar sent began it.
    pub by_load: bool,
    /// The campaign clock the generation before it had reached, ms since the
    /// Unix epoch, when that generation was the campaign's mission and no
    /// load was pending.
    pub clock_before: Option<i64>,
    /// The start the generation runs with, ms since the Unix epoch, as the
    /// agent reports it; `None` when unknown.
    pub start_ms: Option<i64>,
}

/// What the reconciler tells the driver of the mission DCS runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MissionNote {
    /// The agent of `agent_boot` attached: a `HELLO` that is not a resync.
    Attached {
        /// The agent boot.
        agent_boot: u64,
    },
    /// A generation of another mission began, or the campaign's mission
    /// ended: the campaign clock it had reached, ms since the Unix epoch,
    /// for the campaign record. Comes before the notes of what follows.
    ClockReached(i64),
    /// A generation began.
    Generation(GenerationNote),
}

fn classify(code: u16, opcode: u16) -> Outcome {
    match u64::from(code) {
        rc::APPLIED | rc::AT_REVISION => Outcome::Applied,
        rc::TOO_LARGE if opcode == opcode::CAPTURE => Outcome::Refused,
        rc::TOO_LARGE => Outcome::Applied,
        rc::DCS_REFUSED | rc::NOT_BOUND | rc::LUA_ERROR => Outcome::Refused,
        rc::DUPLICATE => Outcome::Unknown,
        _ => Outcome::Rejected,
    }
}

/// Whether a rejection means the command is fine and only its moment was
/// wrong: derive it again under the current epoch (spec/errors.md).
fn rejected_for_now(code: u16) -> bool {
    matches!(
        u64::from(code),
        rc::STALE_EPOCH | rc::WRONG_CAMPAIGN | rc::WRONG_GENERATION | rc::NOT_READY
    )
}

/// The commands written and not yet answered, by epoch and sequence
/// number, with an index by entity.
#[derive(Debug, Default)]
struct Inflight {
    map: BTreeMap<(u64, u64), Journalled>,
    by_entity: HashMap<EntityId, BTreeSet<(u64, u64)>>,
}

impl Inflight {
    fn insert(&mut self, c: Journalled) {
        let key = (c.epoch, c.seq);
        if let Some(old) = self.remove(&key) {
            debug_assert_eq!(old.entity, c.entity, "a sequence number used twice");
        }
        self.by_entity.entry(c.entity).or_default().insert(key);
        self.map.insert(key, c);
    }

    fn remove(&mut self, key: &(u64, u64)) -> Option<Journalled> {
        let c = self.map.remove(key)?;
        self.unindex(c.entity, *key);
        Some(c)
    }

    fn unindex(&mut self, entity: EntityId, key: (u64, u64)) {
        if let Some(keys) = self.by_entity.get_mut(&entity) {
            keys.remove(&key);
            if keys.is_empty() {
                self.by_entity.remove(&entity);
            }
        }
    }

    fn get(&self, key: &(u64, u64)) -> Option<&Journalled> {
        self.map.get(key)
    }

    fn values(&self) -> impl Iterator<Item = &Journalled> {
        self.map.values()
    }

    /// The unanswered commands of one entity.
    fn of(&self, entity: EntityId) -> impl Iterator<Item = &Journalled> {
        self.by_entity
            .get(&entity)
            .into_iter()
            .flatten()
            .filter_map(|k| self.map.get(k))
    }
}

impl Reconciler {
    /// A reconciler for a store: at the sidecar's start, or after a restart.
    pub fn new(cfg: Config, store: &Store) -> Reconciler {
        let mut inflight = Inflight::default();
        for c in store.unanswered() {
            inflight.insert(c);
        }
        Reconciler {
            cfg,
            work: BTreeSet::new(),
            work_key: None,
            next_bound_ms: 0,
            enum_used_from_ms: None,
            orphans: BTreeMap::new(),
            agent_boot: store.loaded().map_or(0, |l| l.agent_boot),
            attached: false,
            epoch: 0,
            next_seq: 1,
            lifecycle: 0,
            // Records delivered again after a restart come before the next
            // FRAME: they keep the stamp they were first read under.
            stamp: store.last_stamp().unwrap_or((0, 0, 0)),
            wall_offset: None,
            inflight,
            binding: HashMap::new(),
            run: None,
            unresolved: BTreeMap::new(),
            guard: false,
            enum_wanted: false,
            order_held: HashMap::new(),
            order_refused: HashMap::new(),
            bind_lags: None,
            ext_held: HashMap::new(),
            ext_refused: HashMap::new(),
            ext_not_ready: HashMap::new(),
            cmd_not_ready: HashMap::new(),
            lifecycle_changes: 0,
            frames_read: 0,
            ext_sent: HashMap::new(),
            pins: players::PinState::starting(store),
            drift_destroy_failures: HashMap::new(),
            spawn_rejected: HashMap::new(),
            life_held: HashMap::new(),
            ruin_object: HashMap::new(),
            option_held: HashMap::new(),
            option_refused: HashMap::new(),
            opt_sent: HashMap::new(),
            bases: BTreeMap::new(),
            play: HashSet::new(),
            owner_sent: HashMap::new(),
            stock_sent: HashMap::new(),
            base_sent: HashMap::new(),
            own_owner: HashMap::new(),
            own_stock: HashMap::new(),
            gone_seen: HashMap::new(),
            gone_play: HashSet::new(),
            restores: HashMap::new(),
            restore_sent: HashSet::new(),
            adjust_sent: HashMap::new(),
            rates_sent: None,
            subscribe_want: BTreeSet::new(),
            subscribe_sent: None,
            adopted: adopt::Adopted::default(),
            countries_held: false,
            effects: BTreeMap::new(),
            debris_batches: Vec::new(),
            debris_single: BTreeSet::new(),
            notes: Vec::new(),
            unnamed: None,
            campaign_sent: false,
            burst: false,
            enumerated: false,
            lost_unread: BTreeMap::new(),
            held: BTreeSet::new(),
            counters: Counters::default(),
        }
    }

    /// What the reconciler counted.
    pub fn counters(&self) -> Counters {
        self.counters
    }

    /// The lost groups the respawn policy is holding back: a member left as
    /// `MISSING` or `REMOVED` and nothing explains it (spec/world.md,
    /// "Respawn gate"). They stay `lost` and are reported by this set.
    pub fn held(&self) -> &BTreeSet<EntityId> {
        &self.held
    }

    /// The binding mirror, by DCS object ID.
    pub fn binding(&self) -> &HashMap<u64, Binding> {
        &self.binding
    }

    /// Turn on the bind-lag diagnostic: from here on the reconciler times
    /// each unit from its group's applied spawn to the `OBJECT` record that
    /// binds it. A test measurement, not part of the product's interface.
    pub fn measure_binds(&mut self) {
        self.bind_lags.get_or_insert_with(BindLags::default);
    }

    /// The bind lags measured since the last call, ms, in the order the
    /// units were bound; the units of applied spawns still unbound; and, of
    /// the lags, how many are of a unit whose `OBJECT` came after its
    /// spawn's result. Empty when the diagnostic is off. A unit that left
    /// DCS before its `OBJECT` came (its group destroyed, dematerialized or
    /// dead) stays in the unbound count: the count is an upper bound.
    pub fn take_bind_lags(&mut self) -> (Vec<u64>, usize, u64) {
        self.bind_lags.as_mut().map_or((Vec::new(), 0, 0), |b| {
            (
                std::mem::take(&mut b.ms),
                b.waiting.len(),
                std::mem::take(&mut b.late),
            )
        })
    }

    /// A spawn of `group` was applied: its members that are not bound yet
    /// wait for their `OBJECT` from now; one bound already has no lag.
    fn bind_lags_spawned(&mut self, store: &Store, group: EntityId) {
        let Some(b) = self.bind_lags.as_mut() else {
            return;
        };
        let Some(g) = store.group(group) else {
            return;
        };
        let now = std::time::Instant::now();
        for &m in &g.members {
            if self.binding.values().any(|r| r.unit == m) {
                b.ms.push(0);
            } else if b.waiting.len() < BIND_LAGS_MAX {
                b.waiting.insert(m, now);
            }
        }
    }

    /// An `OBJECT` bound `unit`.
    fn bind_lags_bound(&mut self, unit: EntityId) {
        if let Some(b) = self.bind_lags.as_mut()
            && let Some(since) = b.waiting.remove(&unit)
            && b.ms.len() < BIND_LAGS_MAX
        {
            b.ms.push(u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX));
            b.late += 1;
        }
    }

    /// Whether the reconciler is attached and DCS runs a mission it may
    /// command.
    pub fn ready(&self, store: &Store) -> bool {
        self.attached
            && self.epoch != 0
            && matches!(u64::from(self.lifecycle), lc::RUNNING | lc::PAUSED)
            && store
                .loaded()
                .is_some_and(|l| l.agent_boot == self.agent_boot && !l.theater.is_empty())
            && store.mission_runs()
    }

    /// Take what the reconciler saw of the mission DCS runs since the last
    /// call.
    pub fn take_notes(&mut self) -> Vec<MissionNote> {
        std::mem::take(&mut self.notes)
    }

    /// The agent boot the reconciler follows.
    pub fn agent_boot(&self) -> u64 {
        self.agent_boot
    }

    /// Sequenced commands written and not yet answered.
    pub fn inflight(&self) -> impl Iterator<Item = &Journalled> {
        self.inflight.values()
    }

    /// Read and fold in every record, then write the commands that close the
    /// difference.
    /// Then write the store in one transaction and let the step's commands
    /// through (spec/persistence.md, "Writes"). A failed write stops the
    /// sidecar through its panic path: no command of the step reaches DCS.
    pub fn step(&mut self, store: &mut Store, sim: &mut dyn SimAdapter) {
        self.step_held(store, sim);
        if let Err(e) = store.commit() {
            panic!("the store could not be written, stopping: {e}");
        }
        sim.flush();
    }

    /// [`Reconciler::step`] without the write and the flush, for a driver
    /// that writes other files in the same step first. The commands it sent
    /// stay held until the driver's flush.
    pub fn step_held(&mut self, store: &mut Store, sim: &mut dyn SimAdapter) {
        self.adopt_refresh(store);
        for r in sim.read() {
            if store.folded(&r) {
                continue;
            }
            self.record(store, &r);
            if r.agent_boot != 0 {
                store.set_last_record(r.agent_boot, r.number, self.stamp);
            }
        }
        self.plan(store, sim);
    }

    /// Fold one record into the store. The replay driver calls this directly.
    /// A record read twice is dropped by the link before it gets here
    /// (crates/sidecar/src/link.rs, `Sink::last_number`).
    pub fn record(&mut self, store: &mut Store, r: &RawRecord) {
        // A sidecar that started without its store knows no loaded
        // mission. It takes the one the stamps name, replayed stamps
        // included, and reads on in order: a record the agent queued while
        // detached belongs to the mission it was made in.
        let stamped = !matches!(
            u64::from(r.kind),
            kind::FRAME | kind::HELLO | kind::LIFECYCLE | kind::RESULT | kind::GAP
        );
        if stamped && store.loaded().is_none() && self.stamp.0 == r.agent_boot && r.agent_boot != 0
        {
            self.seen_mission(store, self.stamp.0, self.stamp.1, None);
        }
        self.fold(store, r);
    }

    fn fold(&mut self, store: &mut Store, r: &RawRecord) {
        let input = match Input::decode(r.kind, &r.payload) {
            Ok(i) => i,
            Err(_) => {
                self.counters.undecodable += 1;
                return;
            }
        };
        match input {
            Input::Frame(f) => {
                self.frames_read += 1;
                self.stamp = (r.agent_boot, f.mission_gen, f.campaign);
                // A frame of a new generation changes the loaded mission
                // before its model time becomes the store's sample time: the
                // clock the old generation reached reads the old time.
                if f.replay == 0 {
                    self.seen_mission(store, r.agent_boot, f.mission_gen, None);
                }
                // A queued frame of another boot or generation than the
                // loaded one is not the loaded mission's time.
                if store
                    .loaded()
                    .is_none_or(|l| (l.agent_boot, l.mission_gen) == (r.agent_boot, f.mission_gen))
                {
                    store.set_sample_time(f.model_time);
                }
                let now_s = store.now_ms() as f64 / 1000.0;
                if f.replay == 0 && f.real_time.is_finite() {
                    self.wall_offset = Some((r.agent_boot, now_s - f.real_time));
                }
                let wall_s = match self.wall_offset {
                    Some((boot, o)) if boot == r.agent_boot => o + f.real_time,
                    _ => now_s,
                };
                store.set_frame_stamp(ReadStamp {
                    wall_s,
                    model_time: f.model_time,
                    mission_gen: f.mission_gen,
                    frame: f.frame,
                    agent_boot: r.agent_boot,
                });
                if f.replay == 0 && (r.agent_boot == self.agent_boot || self.agent_boot == 0) {
                    if self.lifecycle != f.lifecycle {
                        self.lifecycle_changes += 1;
                    }
                    self.lifecycle = f.lifecycle;
                }
            }
            Input::Hello(h) => {
                // The samples before a HELLO make no segment with those after.
                store.break_samples();
                self.hello(store, r.agent_boot, &h, r.resync)
            }
            Input::Lifecycle(l) => {
                self.lifecycle_changes += 1;
                if r.agent_boot == self.agent_boot || self.agent_boot == 0 {
                    self.lifecycle = l.state;
                }
                self.seen_mission(
                    store,
                    r.agent_boot,
                    l.mission_gen,
                    Some((&l.theater, &l.mission, l.start)),
                );
            }
            Input::Result(res) => self.result(store, &res),
            Input::Gap(g) => {
                if u64::from(g.class) == gap_class::EVENTS {
                    self.enum_wanted = true;
                    self.guard = true;
                    // The lost records may be OBJECT rows: the mirror may
                    // lack objects DCS holds until the next enumeration.
                    self.enumerated = false;
                    if let Some(run) = &mut self.run {
                        run.gap = true;
                    }
                }
            }
            Input::Object(o) => {
                if self.current(store, r.agent_boot) {
                    self.object(store, &o);
                    self.adopt_object(store, &o);
                }
            }
            Input::ObjectGone(g) => {
                if self.current(store, r.agent_boot) {
                    self.base_gone(g.object);
                    // An adopted unit's row, or one the store holds as
                    // adopted before its `OBJECT` was read back: its
                    // adoption ends, and no managed rule reads it.
                    let adopted = self.adopted_object(g.object)
                        || (g.entity != 0 && store.is_adopted(EntityId(g.entity)));
                    if !adopted {
                        self.gone(store, g, false);
                    } else if self.stamp.2 == store.campaign().0 {
                        self.adopt_gone(store, g.object, g.entity, g.reason);
                    } else {
                        self.counters.other_campaign += 1;
                    }
                }
            }
            Input::Seen(s) => {
                if self.current(store, r.agent_boot) {
                    self.seen(store, &s);
                    self.adopt_seen(&s);
                }
            }
            Input::EnumBegin(e) => {
                if self.current(store, r.agent_boot) {
                    self.run = Some(EnumRun {
                        id: e.enumeration,
                        before: self.binding.keys().copied().collect(),
                        found: BTreeSet::new(),
                        count: 0,
                        seen: 0,
                        // An enumeration made under another campaign says
                        // nothing of this campaign's objects.
                        gap: self.stamp.2 != store.campaign().0,
                        began_ms: store.now_ms(),
                    });
                }
            }
            Input::EnumEnd(e) => {
                if self.current(store, r.agent_boot) {
                    self.enum_end(store, e.enumeration, e.objects, e.seen);
                }
            }
            Input::Positions(rows) => {
                if self.current(store, r.agent_boot) {
                    for p in rows {
                        let at = Point {
                            x: p.x,
                            y: p.y,
                            z: p.z,
                        };
                        if let Some(b) = self.binding.get(&p.object) {
                            if !self.keeps_place(store, b.unit) {
                                store.observe_position(b.unit, at);
                            }
                        } else if let Some(unit) = self.adopted_unit(p.object) {
                            store.observe_position(unit, at);
                        }
                    }
                }
            }
            Input::Vitals(rows) => {
                if self.current(store, r.agent_boot) {
                    let at = store.frame_stamp();
                    for v in rows {
                        let flight = v.air.map(|a| if a { Flight::Air } else { Flight::Ground });
                        if let Some(b) = self.binding.get(&v.object) {
                            let unit = b.unit;
                            match self.life_held.get(&unit) {
                                None if self.life_asked(store, unit) => {}
                                None => store.observe_vitals(unit, v.life),
                                Some((Some(held), _)) => store.observe_vitals(unit, *held),
                                Some((None, _)) => {}
                            }
                            if let Some(f) = flight {
                                store.observe_flight(unit, f, at);
                            }
                        } else if let Some(unit) = self.adopted_unit(v.object) {
                            store.observe_vitals(unit, v.life);
                            if let Some(f) = flight {
                                store.observe_flight(unit, f, at);
                            }
                        }
                    }
                }
            }
            Input::Airbase(a) => {
                if self.current(store, r.agent_boot) {
                    self.airbase_sample(store, &a);
                }
            }
            Input::Warehouse(w) => {
                if self.current(store, r.agent_boot) {
                    self.warehouse_sample(store, &w);
                }
            }
            Input::Event(e) => {
                self.counters.events += 1;
                if self.current(store, r.agent_boot) {
                    self.flight_event(store, &e);
                }
            }
            // Read by the API's event log, not by the reconciler. The API
            // hub folds an `AMMO` into the store's unit.
            Input::Other(_)
            | Input::Ammo(_)
            | Input::AuthorEvent(_)
            | Input::Player(_)
            | Input::Menu(_)
            | Input::Extension(_) => self.counters.other += 1,
        }
    }

    /// A takeoff sets its initiator's flight state to the air and a landing
    /// to the ground, at the event's model time, when the initiator is a
    /// unit the store holds (spec/world.md, "Flight state").
    fn flight_event(&self, store: &mut Store, e: &nanoprobe_transport::records::Event) {
        let flight = match e.id {
            EVENT_TAKEOFF => Flight::Air,
            EVENT_LAND => Flight::Ground,
            _ => return,
        };
        let Some(object) = e
            .number(FIELD_INITIATOR)
            .filter(|n| (0.0..9.007_199_254_740_992e15).contains(n))
            .map(|n| n as u64)
        else {
            return;
        };
        let Some(unit) = self
            .binding
            .get(&object)
            .map(|b| b.unit)
            .or_else(|| self.adopted_unit(object))
        else {
            return;
        };
        let mut at = store.frame_stamp();
        if let Some(t) = e.number(FIELD_TIME).filter(|t| t.is_finite()) {
            at.model_time = t;
        }
        store.observe_flight(unit, flight, at);
    }

    /// Whether a record stamped with the last `FRAME` belongs to the loaded
    /// mission. Records of an older generation are ignored (spec/records.md).
    fn current(&self, store: &Store, agent_boot: u64) -> bool {
        // A sample of a mission that is not the campaign's is not play.
        self.stamp.0 == agent_boot
            && store.mission_runs()
            && store
                .loaded()
                .is_some_and(|l| l.agent_boot == agent_boot && l.mission_gen == self.stamp.1)
    }

    /// A `LIFECYCLE`, or a `FRAME` that is not a replay, names the loaded
    /// mission. A `FRAME` carries no theater and no mission file name; a
    /// sidecar that started without its store learns them from the
    /// `LIFECYCLE` the agent writes right after every `HELLO`. For a store
    /// that already holds the mission that `LIFECYCLE` changes nothing: no
    /// journal entry, no new generation. A generation is the campaign's
    /// mission or not once its file name is known (spec/persistence.md, "No
    /// work outside the campaign's mission").
    fn seen_mission(
        &mut self,
        store: &mut Store,
        agent_boot: u64,
        mission_gen: u32,
        names: Option<(&str, &str, MissionStart)>,
    ) {
        let theater = names.map(|n| n.0);
        let mission = names.map(|n| n.1).unwrap_or("");
        let start_ms = names.and_then(|n| n.2.unix_ms());
        if let Some(l) = store.loaded().cloned()
            && l.agent_boot == agent_boot
            && l.mission_gen == mission_gen
        {
            let mut next = l.clone();
            if let Some(t) = theater
                && !t.is_empty()
                && t != l.theater
            {
                next.theater = t.to_owned();
            }
            // The file name came after the generation was first seen.
            let named = l.mission.is_empty() && !mission.is_empty();
            if named {
                let acc = store.account_generation(agent_boot, mission_gen, mission, start_ms);
                next.mission = mission.to_owned();
                next.by_load = acc.by_load;
                let clock_before = match self.unnamed.take() {
                    Some((b, g, c)) if (b, g) == (agent_boot, mission_gen) => c,
                    _ => None,
                };
                self.notes.push(MissionNote::Generation(GenerationNote {
                    agent_boot,
                    generation: mission_gen,
                    mission: mission.to_owned(),
                    campaign: acc.campaign && store.tracks_mission(),
                    by_load: acc.by_load,
                    clock_before,
                    start_ms,
                }));
            }
            if next != l {
                store.set_loaded(next);
            }
            return;
        }
        // The clock the campaign's mission had reached when it ended.
        let clock_before = if store.tracks_mission() && store.mission_runs() {
            store
                .mission_start_ms()
                .map(|s| s.saturating_add((store.model_elapsed() * 1000.0) as i64))
        } else {
            None
        };
        if let Some(ms) = clock_before {
            self.notes.push(MissionNote::ClockReached(ms));
        }
        // A new mission generation: DCS holds none of the platform's objects
        // and the agent has forgotten every applied revision.
        let theater = theater.unwrap_or("").to_owned();
        let acc = store.account_generation(agent_boot, mission_gen, mission, start_ms);
        store.set_loaded(Loaded {
            agent_boot,
            mission_gen,
            theater: theater.clone(),
            mission: mission.to_owned(),
            by_load: acc.by_load,
        });
        if !mission.is_empty() || mission_gen == 0 {
            self.notes.push(MissionNote::Generation(GenerationNote {
                agent_boot,
                generation: mission_gen,
                mission: mission.to_owned(),
                campaign: acc.campaign && store.tracks_mission(),
                by_load: acc.by_load,
                clock_before,
                start_ms,
            }));
            self.unnamed = None;
        } else {
            self.unnamed = Some((agent_boot, mission_gen, clock_before));
        }
        // Every adoption of the old mission ends now, before the new
        // generation clears what the store keeps of DCS's objects.
        self.adopt_refresh(store);
        self.binding.clear();
        self.unresolved.clear();
        self.orphans.clear();
        self.order_held.clear();
        self.order_refused.clear();
        self.forget_generation(store);
        self.pins_forget(store, false);
        self.spawn_rejected.clear();
        self.life_held.clear();
        self.ruin_object.clear();
        self.drift_destroy_failures.clear();
        self.held.clear();
        self.lost_unread.clear();
        self.run = None;
        // A load leaves PAUSED, which ends the burst in the agent.
        self.burst = false;
        store.new_generation();
        let ids: Vec<EntityId> = store.groups().map(|g| g.id).collect();
        for id in ids {
            let g = store.group(id).expect("group");
            // Materializing again needs DCS authority, the theater and the
            // campaign's mission.
            let same_theater = !theater.is_empty()
                && g.theater == theater
                && g.authority == Authority::Sim
                && acc.campaign;
            if matches!(
                g.state,
                State::Live | State::Materializing | State::Lost | State::Dematerializing
            ) {
                store
                    .transition(id, Trigger::NewGeneration { same_theater })
                    .expect("the table holds every generation change");
            }
        }
    }

    fn hello(&mut self, store: &mut Store, agent_boot: u64, h: &Hello, resync: bool) {
        // Every command the HELLO does not answer: taken (at or before
        // in_head) and its result lost, or never taken. A command of another
        // agent boot cannot be answered any more, whatever its position
        // (spec/commands.md, "After DCS dies"). A resync HELLO leaves the
        // ring as it was, so a command after its in_head is still there and
        // stays pending (spec/commands.md, "After CONTROL_LOST").
        let open: Vec<Journalled> = self.inflight.values().cloned().collect();
        for c in open {
            let outcome = if c.agent_boot != h.agent_boot || c.position <= h.in_head {
                Outcome::Unknown
            } else if resync {
                continue;
            } else {
                Outcome::NotSent
            };
            self.resolve(store, &c, outcome, None);
        }
        if h.agent_boot != self.agent_boot || self.epoch == 0 {
            let epoch = store.epoch().max(h.epoch) + 1;
            store.set_epoch(epoch);
            self.epoch = epoch;
            self.next_seq = 1;
        }
        if h.agent_boot != self.agent_boot || h.campaign != store.campaign().0 {
            // A new DCS process holds nothing this one knew. An agent on
            // another campaign discards the binding and every applied
            // revision when this sidecar's CAMPAIGN reaches it.
            self.binding.clear();
            self.unresolved.clear();
            self.order_held.clear();
            self.order_refused.clear();
            self.ext_held.clear();
            self.ext_refused.clear();
            self.forget_generation(store);
            self.pins_forget(store, true);
            self.run = None;
        }
        self.rates_sent = None;
        self.subscribe_sent = None;
        self.ext_not_ready.clear();
        self.cmd_not_ready.clear();
        self.agent_boot = agent_boot;
        self.attached = true;
        self.campaign_sent = false;
        self.enumerated = false;
        if !resync {
            self.notes.push(MissionNote::Attached { agent_boot });
        }
    }

    /// What belongs to one mission generation and one agent: applied
    /// options, airbase and warehouse samples and what was sent for them,
    /// and the country map.
    fn forget_generation(&mut self, store: &mut Store) {
        self.option_held.clear();
        self.option_refused.clear();
        self.opt_sent.clear();
        self.bases.clear();
        self.play.clear();
        self.owner_sent.clear();
        self.stock_sent.clear();
        self.base_sent.clear();
        self.own_owner.clear();
        self.own_stock.clear();
        self.gone_seen.clear();
        self.gone_play.clear();
        self.restores.clear();
        self.restore_sent.clear();
        self.adjust_sent.clear();
        self.countries_held = false;
        store.set_countries(None);
    }

    /// A group's spawn is new, or the group is gone: its options are
    /// applied no more.
    fn forget_options(&mut self, id: EntityId) {
        self.option_held.remove(&id);
        self.option_refused.retain(|(e, _), _| *e != id);
        self.opt_sent.retain(|_, (e, _, _)| *e != id);
    }

    fn resolve(
        &mut self,
        store: &mut Store,
        c: &Journalled,
        outcome: Outcome,
        res: Option<&CommandResult>,
    ) {
        self.inflight.remove(&(c.epoch, c.seq));
        // A life-restore DAMAGE is the sidecar's own: nothing reads its
        // result, so it stays out of the effect results.
        let mut restore = false;
        if c.opcode == opcode::DAMAGE {
            restore = self.life_resolved((c.epoch, c.seq), outcome, res.map(|r| r.code));
        }
        store.journal(Entry::Outcome {
            epoch: c.epoch,
            seq: c.seq,
            outcome,
        });
        if c.opcode == opcode::CLEAR_DEBRIS && self.fold_debris(c.epoch, c.seq, outcome, res) {
            return;
        }
        if !restore
            && matches!(
                c.opcode,
                opcode::EXTENSION_INVOKE
                    | opcode::WAREHOUSE_ADJUST
                    | opcode::DAMAGE
                    | opcode::SOUND
                    | opcode::PICTURE
                    | opcode::PICTURE_STOP
                    | opcode::BROADCAST
                    | opcode::BROADCAST_STOP
                    | opcode::CAPTURE
                    | opcode::MESSAGE
                    | opcode::CHAT
                    | opcode::EVAL
                    | opcode::MISSION_LOAD
                    | opcode::MODERATE
                    | opcode::PLAYERS
                    | opcode::BANS
                    | opcode::MARK_CLEAR
                    | opcode::CLEAR_DEBRIS
            )
        {
            self.effects.insert(
                (c.epoch, c.seq),
                EffectResult {
                    outcome,
                    result: res.cloned(),
                },
            );
            while self.effects.len() > EFFECT_RESULTS_KEPT {
                self.effects.pop_first();
            }
        }
        match c.opcode {
            opcode::EXTENSION_SET => {
                self.extension_resolved(c, outcome, res);
                return;
            }
            opcode::WAREHOUSE_ADJUST => {
                // Applied, the adjustment is a change of the desired counts:
                // it does not wait for a sample (LIVE, E6: clamped at 0).
                if let Some((airbase, delta)) = self.adjust_sent.remove(&(c.epoch, c.seq))
                    && outcome == Outcome::Applied
                    && let Some(theater) = store.loaded().map(|l| l.theater.clone())
                {
                    store.adjust_desired_stock(&theater, &airbase, &delta);
                }
                return;
            }
            // An effect: reported, never sent again.
            opcode::EXTENSION_INVOKE
            | opcode::DAMAGE
            | opcode::SOUND
            | opcode::PICTURE
            | opcode::PICTURE_STOP
            | opcode::BROADCAST
            | opcode::BROADCAST_STOP
            | opcode::MESSAGE
            | opcode::CHAT
            | opcode::EVAL
            | opcode::MISSION_LOAD
            | opcode::MODERATE
            | opcode::PLAYERS
            | opcode::BANS
            | opcode::MARK_CLEAR
            | opcode::CLEAR_DEBRIS => return,
            opcode::EXTENSION_REMOVE => {
                self.extension_removed(store, c, outcome, res);
                return;
            }
            opcode::MARK_SET
            | opcode::MARK_REMOVE
            | opcode::DRAWING_SET
            | opcode::DRAWING_UPDATE
            | opcode::DRAWING_REMOVE
            | opcode::MENU_SET
            | opcode::MENU_REMOVE => {
                self.pin_resolved(store, c, outcome, res);
                return;
            }
            opcode::AIRBASE_OWNER | opcode::WAREHOUSE_SET => {
                self.base_resolved(c, outcome, res);
                return;
            }
            opcode::COUNTRIES => {
                self.countries_resolved(store, c, outcome, res);
                return;
            }
            _ => {}
        }
        let Some(g) = store.group(c.entity) else {
            if matches!(c.opcode, opcode::GROUP_DESTROY | opcode::STATIC_DESTROY)
                && store
                    .loaded()
                    .is_some_and(|l| l.agent_boot == c.agent_boot && l.mission_gen == c.mission_gen)
            {
                let not_bound = res.is_some_and(|r| u64::from(r.code) == rc::NOT_BOUND);
                self.orphan_resolved(c.entity, outcome, not_bound);
            }
            return;
        };
        let gen_now = store
            .loaded()
            .is_some_and(|l| l.agent_boot == c.agent_boot && l.mission_gen == c.mission_gen);
        let (id, state, spec_rev, captured) = (g.id, g.state, g.spec_rev, g.captured);
        let code = res.map(|r| u64::from(r.code));
        // A result of an earlier generation says nothing of the airbase of
        // the name in this one.
        if c.opcode == opcode::STATIC_SPAWN && gen_now && is_heliport(store, id) {
            let took = matches!(outcome, Outcome::Applied | Outcome::Unknown);
            self.farp_spawn_resolved(store, id, state == State::Live, took);
        }
        if matches!(c.opcode, opcode::GROUP_DESTROY | opcode::STATIC_DESTROY) {
            // Before the check for `dead`: a dead entity's drift destroy is
            // counted to the limit like any other.
            if gen_now {
                self.destroy_resolved(store, id, state, captured, outcome, res);
            }
            return;
        }
        if c.opcode == opcode::STATIC_SPAWN && c.units.is_empty() {
            // The spawn of a ruin: it names no unit it brings to life.
            if state == State::Dead && gen_now {
                self.ruin_spawn_resolved(store, c, outcome, res);
            }
            return;
        }
        if state == State::Dead {
            self.counters.after_dead += 1;
            return;
        }
        match c.opcode {
            opcode::GROUP_SPAWN | opcode::STATIC_SPAWN => {
                if !gen_now {
                    return;
                }
                // A live entity whose spec changed is spawned again in place
                // and stays live: the spawn replaces the group in DCS.
                let again = match state {
                    State::Materializing if c.rev == spec_rev => false,
                    State::Live => true,
                    _ => return,
                };
                match outcome {
                    Outcome::Applied => {
                        // The group may be new, even when the answer is
                        // AT_REVISION to a resend of a spawn whose result was
                        // lost: a new group has no task, and an order refused
                        // for the old one may suit it. Sending the order again
                        // costs at most an AT_REVISION.
                        self.order_held.remove(&id);
                        self.order_refused.remove(&id);
                        self.forget_options(id);
                        self.pins_group_respawned(store, id);
                        // Spawned again in the same generation, the entity
                        // has new DCS object IDs: an attack order on it is
                        // compiled again at a new revision. After a
                        // generation change every order is sent again anyway.
                        if store
                            .spawned(id, c.agent_boot, c.mission_gen, c.rev)
                            .expect("group")
                        {
                            let attackers: Vec<EntityId> = store
                                .groups()
                                .filter(|a| {
                                    a.order_sent_in == Some((c.agent_boot, c.mission_gen, a.order_rev))
                                        && matches!(a.order, Some(Intent::Attack { target })
                                            if target == id
                                                || store.unit(target).is_some_and(|u| u.group == id))
                                })
                                .map(|a| a.id)
                                .collect();
                            for a in attackers {
                                store.bump_order(a).expect("group");
                            }
                        }
                        if !again {
                            store
                                .transition(id, Trigger::SpawnApplied)
                                .expect("materializing");
                            self.bind_lags_spawned(store, id);
                        }
                        if store.all_dead(id) {
                            store.transition(id, Trigger::AllDead).expect("live");
                        }
                    }
                    Outcome::Refused => {
                        let msg = res.map(|r| r.message.clone()).unwrap_or_default();
                        if again {
                            // Not retried at this revision.
                            self.spawn_rejected.insert(id, (c.rev, c.mission_gen));
                        } else {
                            store
                                .transition(id, Trigger::SpawnRefused)
                                .expect("materializing");
                        }
                        store.set_error(id, msg).expect("group");
                    }
                    Outcome::Unknown => {
                        store
                            .spawn_unknown(id, c.agent_boot, c.mission_gen)
                            .expect("group");
                        if !again {
                            store
                                .transition(id, Trigger::SpawnUnknown)
                                .expect("materializing");
                        }
                    }
                    Outcome::Rejected => {
                        if let Some(r) = res {
                            if u64::from(r.code) == rc::NOT_READY {
                                self.hold_not_ready(id, HOLD_SPAWN, c.rev);
                            } else if !rejected_for_now(r.code) {
                                self.spawn_rejected.insert(id, (c.rev, c.mission_gen));
                            }
                        }
                    }
                    Outcome::NotSent => {}
                }
            }
            opcode::GROUP_OPTION => self.option_resolved(c, gen_now, outcome, code),
            opcode::GROUP_ORDER => {
                if !gen_now {
                    return;
                }
                match outcome {
                    Outcome::Applied => {
                        let held = self.order_held.entry(id).or_default();
                        *held = (*held).max(c.rev);
                    }
                    Outcome::Refused => {
                        self.order_refused
                            .insert(id, (c.rev, code == Some(rc::NOT_BOUND)));
                    }
                    Outcome::Rejected if code == Some(rc::NOT_READY) => {
                        self.hold_not_ready(id, HOLD_ORDER, c.rev);
                    }
                    _ => {}
                }
            }
            opcode::GROUP_CAPTURE_DESTROY | opcode::CAPTURE => {
                if gen_now
                    && state != State::Dematerializing
                    && c.opcode == opcode::CAPTURE
                    && code == Some(rc::APPLIED)
                    && let Some(r) = res
                {
                    // A client's capture: the store takes what DCS read.
                    self.take_capture(store, id, &r.value);
                }
                if !gen_now || state != State::Dematerializing {
                    return;
                }
                if outcome == Outcome::Rejected || outcome == Outcome::NotSent {
                    // Not tried: the next plan sends it again, but not for
                    // a while after NOT_READY.
                    if code == Some(rc::NOT_READY) {
                        self.hold_not_ready(id, HOLD_CAPTURE, 0);
                    }
                    return;
                }
                if code == Some(rc::APPLIED)
                    && let Some(r) = res
                {
                    self.take_capture(store, id, &r.value);
                }
                // The capture is settled: the captured state, or else the
                // last checkpointed one. A capture-and-destroy that ran in
                // full also removed the group; anything else leaves a
                // destroy to send (spec/errors.md).
                store.set_captured(id).expect("group");
                if c.opcode == opcode::GROUP_CAPTURE_DESTROY && code == Some(rc::APPLIED) {
                    self.order_held.remove(&id);
                    self.forget_options(id);
                    unbind_group(&mut self.binding, id);
                    store
                        .transition(id, Trigger::CaptureDone)
                        .expect("dematerializing");
                }
            }
            _ => {}
        }
    }

    fn destroy_resolved(
        &mut self,
        store: &mut Store,
        id: EntityId,
        state: State,
        captured: bool,
        outcome: Outcome,
        res: Option<&CommandResult>,
    ) {
        let code = res.map(|r| u64::from(r.code));
        // APPLIED, or NOT_BOUND: DCS no longer holds the entity.
        let gone = outcome == Outcome::Applied || code == Some(rc::NOT_BOUND);
        if gone {
            // The agent sets the applied revisions of what it
            // destroyed to 0 (spec/commands.md).
            self.order_held.remove(&id);
            self.forget_options(id);
            unbind_group(&mut self.binding, id);
            self.drift_destroy_failures.remove(&id);
            self.ruin_destroyed(store, id);
            if state == State::Dematerializing && captured {
                store
                    .transition(id, Trigger::CaptureDone)
                    .expect("dematerializing");
            }
        } else if outcome == Outcome::Rejected && code == Some(rc::NOT_READY) {
            self.hold_not_ready(id, HOLD_DESTROY, 0);
        } else if matches!(outcome, Outcome::Refused | Outcome::Unknown) {
            // Sent again, safely (destroying nothing is APPLIED),
            // up to the limit.
            let limit = self.cfg.destroy_retries.max(1);
            if state == State::Dematerializing {
                if store.destroy_failed(id).expect("group") >= limit {
                    let msg = res.map_or("the destroy's result was lost".to_owned(), |r| {
                        r.message.clone()
                    });
                    store
                        .set_error(id, format!("destroy failed {limit} times: {msg}"))
                        .expect("group");
                    store
                        .transition(id, Trigger::DestroyFailed)
                        .expect("dematerializing");
                    let during = self.run.as_ref().map(|r| r.id);
                    self.lost_unread.insert(id, during);
                }
            } else {
                *self.drift_destroy_failures.entry(id).or_default() += 1;
                if outcome == Outcome::Unknown {
                    // The destroy may have run: DCS may hold the ruin no
                    // more (`ruins.rs`).
                    self.ruin_destroy_unknown(store, id);
                }
            }
        }
    }

    /// Read a captured state: a list of tables with the keys of
    /// spec/commands.md, `GROUP_CAPTURE_DESTROY`. A read that raised leaves
    /// its key out, and the unit keeps what the store had for it.
    fn take_capture(&mut self, store: &mut Store, group: EntityId, value: &Lv) {
        let campaign = store.campaign();
        for item in lv::items(value) {
            let Some(name) = lv::str_at(item, "name") else {
                continue;
            };
            let Some(p) = ids::parse(&name) else { continue };
            if !ids::of_campaign(&p, campaign)
                || store.unit(p.entity).is_none_or(|u| u.group != group)
            {
                continue;
            }
            let u = store.unit(p.entity).expect("unit");
            let (prev, prev_more) = (u.state, u.captured.clone());
            let asked = self.life_asked(store, p.entity);
            let num = |k: &str, d: f64| lv::num_at(item, k).unwrap_or(d);
            store.observe_capture(
                p.entity,
                UnitState {
                    at: Point {
                        x: num("x", prev.at.x),
                        y: num("y", prev.at.y),
                        z: num("z", prev.at.z),
                    },
                    heading: num("heading", prev.heading),
                    life: match self.life_held.get(&p.entity) {
                        Some((held, _)) => held.unwrap_or(prev.life),
                        None if asked => prev.life,
                        None => num("life", f64::from(prev.life)) as f32,
                    },
                },
            );
            store.observe_capture_more(
                p.entity,
                CapturedMore {
                    life0: num("life0", prev_more.life0),
                    pitch: num("pitch", prev_more.pitch),
                    roll: num("roll", prev_more.roll),
                    // observe_capture cleared what a PutGroup asked for;
                    // a held percentage stays until its DAMAGE is applied.
                    life_percent: match self.life_held.get(&p.entity) {
                        Some((None, _)) => prev_more.life_percent,
                        None if asked => prev_more.life_percent,
                        _ => None,
                    },
                },
                num("id", 0.0) as u64,
            );
        }
    }

    fn result(&mut self, store: &mut Store, r: &CommandResult) {
        if r.seq == 0 {
            // A failed control command: nothing is waiting for it.
            return;
        }
        let Some(c) = self.inflight.get(&(r.epoch, r.seq)).cloned() else {
            self.counters.stray_results += 1;
            return;
        };
        let outcome = classify(r.code, c.opcode);
        self.resolve(store, &c, outcome, Some(r));
        if c.opcode == opcode::GROUP_SPAWN && outcome == Outcome::Applied && r.object != 0 {
            for row in self
                .binding
                .values_mut()
                .filter(|row| row.group == c.entity)
            {
                row.dcs_group = r.object;
            }
        }
    }

    /// The entity an object names, from the binding the agent reported or
    /// from its platform name. `None` for an object the active campaign does
    /// not manage.
    fn resolve_object(&mut self, store: &Store, o: &Object) -> Option<Binding> {
        let campaign = store.campaign();
        let named = ids::parse(&o.name);
        if let Some(n) = named
            && !ids::of_campaign(&n, campaign)
        {
            self.counters.foreign += 1;
            return None;
        }
        let unit = if o.entity != 0 {
            EntityId(o.entity)
        } else if let Some(n) = named
            && matches!(n.kind, NameKind::Unit | NameKind::Static)
        {
            n.entity
        } else {
            self.counters.unmanaged += 1;
            return None;
        };
        // A heliport group's further name stands for its static
        // (spec/world.md, "Heliport groups").
        let unit = match store.unit(unit) {
            Some(_) => unit,
            None => store.further_owner(unit).unwrap_or(unit),
        };
        let Some(u) = store.unit(unit) else {
            if !self.orphan_seen(store, o) {
                self.unresolved.entry(o.object).or_insert((unit, false)).0 = unit;
            }
            return None;
        };
        Some(Binding {
            unit,
            group: u.group,
            dcs_group: o.group,
        })
    }

    fn object(&mut self, store: &mut Store, o: &Object) {
        let other = self.stamp.2 != store.campaign().0;
        if let Some(run) = &mut self.run
            && o.enumeration == run.id
        {
            run.found.insert(o.object);
            run.count += 1;
            run.gap |= other;
        }
        if other {
            // Made while another campaign was the agent's: its binding is
            // that campaign's (spec/world.md, death facts).
            self.counters.other_campaign += 1;
            return;
        }
        let Some(row) = self.resolve_object(store, o) else {
            return;
        };
        // An object ID that had a death fact, seen alive again: the same
        // entity under the same object ID. A different object ID is a new
        // object and leaves the death as it is.
        let revival = store
            .unit(row.unit)
            .is_some_and(|u| u.dead && o.object != 0 && u.object == o.object);
        if revival {
            if store
                .group(row.group)
                .is_some_and(|g| g.state == State::Dead)
            {
                // `dead` is final: the entity stays dead, and DCS holding
                // its object is drift the plan corrects.
                self.counters.after_dead += 1;
            } else if store.revive(row.unit, o.object) {
                self.counters.revivals += 1;
                // A revived member brings back the DCS group that refused the order.
                self.order_refused.remove(&row.group);
            }
        }
        // A member DCS lacked, MISSING or REMOVED and found again: the
        // group may take an order DCS refused while it held none of it, as
        // after a revival (spec/commands.md, "Layout: GROUP_ORDER").
        if store
            .unit(row.unit)
            .is_some_and(|u| !u.dead && (u.missing || u.removed))
        {
            self.order_refused.remove(&row.group);
        }
        // A member seen in DCS after a `NOT_BOUND` refusal: DCS got back a
        // member it lacked, though no record said it left (a script removed
        // and revived it).
        if self.order_refused.get(&row.group).is_some_and(|r| r.1) {
            self.order_refused.remove(&row.group);
        }
        store.set_missing(row.unit, false);
        store.set_object(row.unit, o.object);
        self.bind_lags_bound(row.unit);
        store.observe_life0(row.unit, f64::from(o.life0));
        store.observe_coalition(row.group, o.coalition);
        if let Some(c) = store.country_coalition(o.country)
            && c != o.coalition
        {
            self.counters.coalition_disagreements += 1;
        }
        self.unresolved.remove(&o.object);
        self.binding.insert(o.object, row);
    }

    /// `SEEN`: the rows the agent found whose `OBJECT` is unchanged. The ones
    /// the reconciler binds are found in the run. An ID it does not bind is no
    /// refusal: the object is unmanaged, or another campaign's. A `SEEN`
    /// stamped under another campaign marks the run's gap, as an `OBJECT`
    /// does. An ID whose `OBJECT` the reconciler could not resolve, and whose
    /// unit the store now holds, asks once for an enumeration of whole
    /// `OBJECT` records.
    fn seen(&mut self, store: &Store, s: &Seen) {
        let other = self.stamp.2 != store.campaign().0;
        let Some(run) = &mut self.run else {
            return;
        };
        if s.enumeration != run.id {
            return;
        }
        run.seen = run.seen.saturating_add(s.objects.len() as u32);
        run.gap |= other;
        for id in &s.objects {
            if self.binding.contains_key(id) {
                run.found.insert(*id);
            } else if let Some((unit, asked)) = self.unresolved.get_mut(id)
                && !*asked
                && store.unit(*unit).is_some()
            {
                *asked = true;
                self.enum_wanted = true;
            }
        }
    }

    /// The unit and group an `OBJECT_GONE` is about: from the binding it
    /// carries, which must name a unit of that group (or a static, with no
    /// group), else from the mirror.
    fn gone_identity(
        &mut self,
        store: &mut Store,
        g: &ObjectGone,
        row: Option<Binding>,
        adopted: bool,
    ) -> Option<(EntityId, EntityId)> {
        if g.entity == 0 {
            return row.map(|b| (b.unit, b.group));
        }
        let unit = EntityId(g.entity);
        let group = store.unit(unit).map(|u| u.group);
        let want = if g.group_entity == 0 {
            unit
        } else {
            EntityId(g.group_entity)
        };
        if group == Some(want) {
            Some((unit, want))
        } else if !adopted
            // Before an enumeration is used, an adopted unit the agent still
            // binds may not be known again yet: its death is not counted
            // as a purged unit's.
            && self.enumerated
            && group.is_none()
            && unit.0 < store.next_entity()
            && store.group(want).is_none()
        {
            // A unit the store purged (spec/world.md, "Removal"): a late
            // death of it is dropped and counted.
            if g.reason == gone_reason::DEAD {
                self.counters.purged_deaths += 1;
                store.count_purged_death();
            }
            None
        } else {
            self.counters.bad_binding += 1;
            None
        }
    }

    fn gone(&mut self, store: &mut Store, g: ObjectGone, adopted: bool) {
        let row = self.binding.remove(&g.object);
        self.unresolved.remove(&g.object);
        // The agent reported the row gone: ENUM_END does not count it
        // missing again (spec/records.md, "Layout: ENUM_END").
        if let Some(run) = &mut self.run {
            run.before.remove(&g.object);
        }
        if self.stamp.2 != store.campaign().0 {
            self.counters.other_campaign += 1;
            if let Some(run) = &mut self.run {
                run.gap = true;
            }
            return;
        }
        self.orphan_gone(g.object);
        let Some((unit, group)) = self.gone_identity(store, &g, row, adopted) else {
            return;
        };
        let Some(state) = store.group(group).map(|x| x.state) else {
            // Its rows were purged after the binding was read: nothing of
            // the entity is kept, so its death changes nothing.
            if g.reason == gone_reason::DEAD {
                self.counters.purged_deaths += 1;
                store.count_purged_death();
            }
            return;
        };
        // The member's object ID when it left: a record for an older object,
        // from before a respawn, is about no member that DCS holds now.
        let known = store.unit(unit).map_or(0, |u| u.object);
        let stale = known != 0 && g.object != 0 && known != g.object;
        match g.reason {
            gone_reason::DEAD if state == State::Dead => {
                self.counters.after_dead += 1;
                // A static the lost policy marked dead while DCS still held
                // its object (its destroys were refused): that object died
                // here, and DCS holds it dead. It is the static's ruin for
                // this generation, destroyed by the plan when the static
                // should have none, and no ruin is spawned over it when it
                // should. A death of an older object says nothing of the
                // one DCS holds now.
                if !stale {
                    self.ruin_died(store, group);
                }
            }
            gone_reason::DEAD if stale => {
                store.stale_death(unit, g.object);
                self.counters.stale_deaths += 1;
            }
            gone_reason::DEAD => {
                let (was_missing, was_removed) = store
                    .unit(unit)
                    .map_or((false, false), |u| (u.missing, u.removed));
                if !store.death(unit).unwrap_or(false) {
                    return;
                }
                store.set_object(unit, g.object);
                if was_missing || was_removed {
                    // A death that follows a `MISSING` or a `REMOVED`.
                    self.counters.late_deaths += 1;
                }
                if was_removed {
                    store.classifier_fault(unit, g.object);
                    self.counters.classifier_faults += 1;
                }
                if !store.all_dead(group) {
                    return;
                }
                // A death fact while the spawn is unanswered shows the spawn
                // ran: resolve it applied. A spawn not yet written is
                // canceled by the move to `dead`.
                let pending: Vec<Journalled> = if state == State::Materializing {
                    let loaded = store.loaded().cloned();
                    self.inflight
                        .values()
                        .filter(|c| {
                            c.entity == group
                                && matches!(c.opcode, opcode::GROUP_SPAWN | opcode::STATIC_SPAWN)
                                && loaded.as_ref().is_some_and(|l| {
                                    l.agent_boot == c.agent_boot && l.mission_gen == c.mission_gen
                                })
                        })
                        .cloned()
                        .collect()
                } else {
                    Vec::new()
                };
                if store.transition(group, Trigger::AllDead).is_ok() {
                    self.held.remove(&group);
                    // A static that dies leaves its dead object in DCS:
                    // that is its ruin for this generation.
                    self.ruin_died(store, group);
                    for c in pending {
                        self.inflight.remove(&(c.epoch, c.seq));
                        store.journal(Entry::Outcome {
                            epoch: c.epoch,
                            seq: c.seq,
                            outcome: Outcome::Applied,
                        });
                    }
                }
            }
            gone_reason::MISSING | gone_reason::REMOVED if stale => {
                self.counters.stale_leaves += 1;
            }
            gone_reason::MISSING => {
                store.left(unit, g.object, LeftAs::Missing);
            }
            gone_reason::REMOVED => {
                store.left(unit, g.object, LeftAs::Removed);
            }
            _ => {}
        }
    }

    fn enum_end(&mut self, store: &mut Store, id: u64, objects: u32, seen: u32) {
        let Some(run) = self.run.take() else {
            self.enum_wanted = true;
            return;
        };
        if run.id != id || run.count != objects || run.seen != seen || run.gap {
            self.counters.enumerations_discarded += 1;
            self.enum_wanted = true;
            return;
        }
        if self.guard && seen > 0 {
            // After a lost record, only an enumeration of whole `OBJECT`
            // records can be trusted to repair the binding.
            self.counters.enumerations_discarded += 1;
            self.enum_wanted = true;
            return;
        }
        if seen == 0 {
            self.guard = false;
        }
        self.counters.enumerations += 1;
        self.enumerated = true;
        self.enum_used_from_ms = Some(run.began_ms);
        if seen == 0 {
            self.adopt_orphans(store);
        }
        // A drift destroy that reached its limit is tried again after each
        // enumeration that still finds the objects.
        self.drift_destroy_failures.clear();
        // The agent's rule, applied to the mirror: a row bound at the start
        // and not found is missing.
        for o in run.before.difference(&run.found) {
            if let Some(row) = self.binding.remove(o) {
                store.set_missing(row.unit, true);
            }
        }
        let found: BTreeSet<EntityId> = self.binding.values().map(|r| r.group).collect();
        let bound_units: BTreeSet<EntityId> = self.binding.values().map(|r| r.unit).collect();
        let ids: Vec<(EntityId, State)> = store.groups().map(|g| (g.id, g.state)).collect();
        // Only an enumeration that began after the loss read the group.
        self.lost_unread.retain(|_, during| *during == Some(run.id));
        for (id, state) in ids {
            if matches!(state, State::Live | State::Lost) {
                // A member the agent's table does not hold is missing, even
                // one the mirror never saw: its OBJECT may have been lost
                // to a GAP. A lost group's too: one lost to failed destroys
                // still had its objects, and a member that left since,
                // with no record, may be dead (spec/world.md, "Respawn
                // gate").
                for m in store.group(id).expect("group").members.clone() {
                    if !bound_units.contains(&m) {
                        store.set_missing(m, true);
                    }
                }
            }
            match state {
                State::Live if !found.contains(&id) && !store.all_dead(id) => {
                    for m in store.group(id).expect("group").members.clone() {
                        store.set_missing(m, true);
                    }
                    store.transition(id, Trigger::EnumMissing).expect("live");
                }
                State::Lost if found.contains(&id) => {
                    // An order refused while DCS held no group (a revived
                    // member brings one back) may be taken now.
                    self.order_refused.remove(&id);
                    self.option_refused.retain(|(e, _), _| *e != id);
                    store.transition(id, Trigger::EnumFound).expect("lost");
                }
                State::Dead if found.contains(&id) => self.counters.after_dead += 1,
                _ => {}
            }
        }
    }

    fn send(
        &mut self,
        store: &mut Store,
        sim: &mut dyn SimAdapter,
        entity: EntityId,
        rev: u64,
        body: Body,
    ) -> bool {
        let mission_gen = store.loaded().map_or(0, |l| l.mission_gen);
        let control = body.is_control();
        let header = CommandHeader {
            seq: if control { 0 } else { self.next_seq },
            epoch: if control { 0 } else { self.epoch },
            campaign: store.campaign().0,
            entity: entity.0,
            rev,
            mission_gen,
        };
        let units = match &body {
            Body::GroupSpawn { group, .. } => unit_names(group, store.campaign(), "units"),
            // A ruin's spawn brings no unit to life.
            Body::StaticSpawn { table, .. } if ruins::spawns_dead(table) => Vec::new(),
            Body::StaticSpawn { .. } => vec![entity],
            _ => Vec::new(),
        };
        let cmd = Command { header, body };
        let (op, payload) = cmd.encode();
        let j = Journalled {
            agent_boot: self.agent_boot,
            epoch: self.epoch,
            seq: self.next_seq,
            opcode: op,
            entity,
            rev,
            mission_gen,
            position: sim.position_after(op, &payload),
            units,
        };
        if !control {
            self.next_seq += 1;
            store.journal(Entry::Command(j.clone()));
        }
        match sim.send(op, &payload) {
            Ok(pos) => {
                debug_assert!(
                    control || pos == j.position,
                    "the adapter predicted {}, wrote {pos}",
                    j.position
                );
                if !control {
                    self.inflight.insert(j);
                }
                true
            }
            Err(_) => {
                self.attached = false;
                if !control {
                    store.journal(Entry::Outcome {
                        epoch: j.epoch,
                        seq: j.seq,
                        outcome: Outcome::NotSent,
                    });
                }
                false
            }
        }
    }

    /// The clocks of a `NOT_READY` answer read now.
    fn not_ready_now(&self, rev: u64) -> NotReady {
        (rev, self.lifecycle_changes, self.frames_read)
    }

    fn hold_not_ready(&mut self, id: EntityId, what: u8, rev: u64) {
        let hold = self.not_ready_now(rev);
        self.cmd_not_ready.insert((id, what), hold);
    }

    /// Whether a `NOT_READY` hold for `rev` still stands: the revision and
    /// the lifecycle are those of the answer, and fewer than
    /// [`NOT_READY_HOLD_FRAMES`] FRAMEs were read since.
    fn is_held(&self, hold: Option<&NotReady>, rev: u64) -> bool {
        hold.is_some_and(|h| {
            h.0 == rev
                && h.1 == self.lifecycle_changes
                && self.frames_read.saturating_sub(h.2) < NOT_READY_HOLD_FRAMES
        })
    }

    fn inflight_for(&self, store: &Store, entity: EntityId, ops: &[u16]) -> bool {
        let Some(l) = store.loaded() else {
            return false;
        };
        self.inflight.of(entity).any(|c| {
            ops.contains(&c.opcode)
                && c.agent_boot == l.agent_boot
                && c.mission_gen == l.mission_gen
        })
    }

    /// Spawns written for the loaded mission and not yet answered.
    fn spawns_inflight(&self, loaded: &Loaded) -> usize {
        self.inflight
            .values()
            .filter(|c| {
                matches!(c.opcode, opcode::GROUP_SPAWN | opcode::STATIC_SPAWN)
                    && c.agent_boot == loaded.agent_boot
                    && c.mission_gen == loaded.mission_gen
            })
            .count()
    }

    /// An `EXTENSION_SET` resolved. Applied, the agent holds the revision;
    /// refused, or rejected for good, it is not sent again until the
    /// revision changes; any other outcome derives it again (spec/errors.md).
    fn extension_resolved(
        &mut self,
        c: &Journalled,
        outcome: Outcome,
        res: Option<&CommandResult>,
    ) {
        let Some(name) = self.ext_sent.remove(&(c.epoch, c.seq)) else {
            // Sent before a sidecar restart: derived again, and an
            // AT_REVISION answer shows it held.
            return;
        };
        if c.agent_boot != self.agent_boot {
            return;
        }
        match outcome {
            Outcome::Applied => {
                let held = self.ext_held.entry(name).or_default();
                *held = (*held).max(c.rev);
            }
            Outcome::Refused => {
                self.ext_refused.insert(name, c.rev);
            }
            Outcome::Rejected if !res.is_some_and(|r| rejected_for_now(r.code)) => {
                self.ext_refused.insert(name, c.rev);
            }
            Outcome::Rejected if res.is_some_and(|r| u64::from(r.code) == rc::NOT_READY) => {
                let hold = self.not_ready_now(c.rev);
                self.ext_not_ready.insert(name, hold);
            }
            _ => {}
        }
    }

    /// Send what the store's extensions need: every one whose revision the
    /// agent does not hold, once at a time. Returns false when a send failed.
    fn extensions(&mut self, store: &mut Store, sim: &mut dyn SimAdapter) -> bool {
        let wanted: Vec<(String, u64, String)> = store
            .extensions()
            .map(|e| (e.name.clone(), e.spec_rev, e.source.clone()))
            .collect();
        for (name, rev, source) in wanted {
            if self.ext_held.get(&name).is_some_and(|h| *h >= rev)
                || self.ext_refused.get(&name) == Some(&rev)
                || self.is_held(self.ext_not_ready.get(&name), rev)
                || self.ext_sent.values().any(|n| *n == name)
            {
                continue;
            }
            let key = (self.epoch, self.next_seq);
            let body = Body::ExtensionSet {
                name: name.clone(),
                source: Lv::String(source.into_bytes()),
            };
            if !self.send(store, sim, EntityId(0), rev, body) {
                return false;
            }
            self.ext_sent.insert(key, name);
        }
        true
    }

    /// Run an extension's `invoke` in DCS with `args`, an array: an
    /// `EXTENSION_INVOKE`, an effect, never sent again. Returns the
    /// command's (epoch, seq), whose outcome the journal gets, or None when
    /// nothing can be sent now.
    pub fn invoke(
        &mut self,
        store: &mut Store,
        sim: &mut dyn SimAdapter,
        name: &str,
        args: Lv,
    ) -> Option<(u64, u64)> {
        if !self.ready(store) || !self.attached || !self.campaign_sent {
            return None;
        }
        let key = (self.epoch, self.next_seq);
        let body = Body::ExtensionInvoke {
            name: name.to_owned(),
            args,
        };
        self.send(store, sim, EntityId(0), 0, body).then_some(key)
    }

    /// Turn the restore burst on while paused with more groups waiting to
    /// materialize than one frame's share, and off once none waits or the
    /// state leaves PAUSED (spec/persistence.md, "Restore burst"). False
    /// when the link dropped.
    fn restore_burst(
        &mut self,
        store: &mut Store,
        sim: &mut dyn SimAdapter,
        loaded: &Loaded,
        walk: &[EntityId],
    ) -> bool {
        let paused = u64::from(self.lifecycle) == lc::PAUSED;
        // A group waiting to materialize, and a ruin owed a spawn, are in
        // the plan's work set.
        let waiting = walk
            .iter()
            .filter_map(|id| store.group(*id))
            .filter(|g| {
                (g.state == State::Materializing
                    && g.theater == loaded.theater
                    && g.authority == Authority::Sim)
                    // A ruin owed a spawn waits like a group to materialize.
                    || self.ruin_owed(g, loaded)
            })
            .count();
        let want =
            paused && (waiting > self.cfg.materialize_per_frame || (self.burst && waiting > 0));
        if want != self.burst {
            if !self.send(store, sim, EntityId(0), 0, Body::Burst(want)) {
                return false;
            }
            self.burst = want;
        }
        true
    }

    fn plan(&mut self, store: &mut Store, sim: &mut dyn SimAdapter) {
        // The campaign is announced as soon as the agent is known, so the
        // server-scoped commands run with no mission loaded.
        if self.attached && self.epoch != 0 && !self.campaign_sent {
            let c = store.campaign().0;
            if !self.send(store, sim, EntityId(0), 0, Body::Campaign(c)) {
                return;
            }
            self.campaign_sent = true;
        }
        if !self.ready(store) {
            return;
        }
        if self.enum_wanted {
            if !self.send(store, sim, EntityId(0), 0, Body::Enumerate) {
                return;
            }
            self.enum_wanted = false;
            self.counters.enumerate_requests += 1;
        }
        if !self.extensions(store, sim) {
            return;
        }
        if let Some(r) = store.rates()
            && self.rates_sent != Some(r)
        {
            if !self.send(store, sim, EntityId(0), 0, Body::Rates(r)) {
                return;
            }
            self.rates_sent = Some(r);
        }
        if !self.adopt_plan(store, sim) || !self.subscribe_plan(store, sim) {
            return;
        }
        let loaded = store.loaded().expect("ready").clone();
        self.held
            .retain(|id| store.group(*id).is_some_and(|g| g.state == State::Lost));
        let mut bound: HashMap<EntityId, u64> = HashMap::new();
        for row in self.binding.values() {
            let e = bound.entry(row.group).or_default();
            if row.dcs_group != 0 {
                *e = row.dcs_group;
            }
        }
        self.bound_pass(store);
        let bound_ids: Vec<EntityId> = bound.keys().copied().collect();
        let ids = self.work_walk(store, &bound_ids);
        if !self.restore_burst(store, sim, &loaded, &ids) {
            return;
        }
        // Outside the burst, unanswered spawns count against the budget:
        // spawns queued behind other commands in the ring would otherwise
        // reach DCS together, more than one frame's share.
        let mut spawns = if self.burst {
            usize::MAX
        } else {
            self.cfg
                .materialize_per_frame
                .saturating_sub(self.spawns_inflight(&loaded))
        };
        for id in ids {
            if !self.attached {
                return;
            }
            let g = store.group(id).expect("group");
            let here = g.theater == loaded.theater;
            let has_objects = bound.contains_key(&id);
            if g.kind == Kind::Static && g.state == State::Dead {
                // `dead` is final; its ruin is kept in DCS (`ruins.rs`).
                if self.ruin_plan(store, sim, id, &loaded, has_objects, spawns > 0) {
                    spawns -= 1;
                }
                continue;
            }
            match g.state {
                State::Virtual | State::Dead | State::Unspawnable if has_objects => {
                    // Drift: DCS holds objects of an entity it should not.
                    self.destroy(store, sim, id);
                }
                State::Virtual => {
                    if g.authority == Authority::Sim && here && spawns > 0 {
                        store.transition(id, Trigger::Materialize).expect("virtual");
                        if self.spawn(store, sim, id) {
                            spawns -= 1;
                        }
                    }
                }
                State::Materializing
                    if (g.authority == Authority::Campaign || !here)
                        && g.unknown_spawn_in != Some((loaded.agent_boot, loaded.mission_gen))
                        && !self.inflight_for(
                            store,
                            id,
                            &[opcode::GROUP_SPAWN, opcode::STATIC_SPAWN],
                        ) =>
                {
                    store
                        .transition(id, Trigger::Withdraw)
                        .expect("materializing");
                }
                State::Materializing => {
                    let rejected = self.spawn_rejected.get(&id)
                        == Some(&(g.spec_rev, loaded.mission_gen))
                        || self.is_held(self.cmd_not_ready.get(&(id, HOLD_SPAWN)), g.spec_rev);
                    if here
                        && spawns > 0
                        && !rejected
                        && !self.inflight_for(
                            store,
                            id,
                            &[opcode::GROUP_SPAWN, opcode::STATIC_SPAWN],
                        )
                        && self.spawn(store, sim, id)
                    {
                        spawns -= 1;
                    }
                }
                State::Live => {
                    if g.authority == Authority::Campaign {
                        store.transition(id, Trigger::Dematerialize).expect("live");
                        self.dematerialize(store, sim, id);
                    } else {
                        // A live entity whose spec is ahead of its applied
                        // spawn is spawned again in place. Its order and
                        // options wait for that spawn: it replaces the group.
                        // The revision DCS confirmed, kept in the store: a
                        // revision sent and unanswered before a sidecar
                        // restart is still owed after it.
                        let spec_rev = g.spec_rev;
                        let applied = store.spawned_rev(id, loaded.agent_boot, loaded.mission_gen);
                        let in_flight = self.inflight_for(
                            store,
                            id,
                            &[opcode::GROUP_SPAWN, opcode::STATIC_SPAWN],
                        );
                        let behind = applied < spec_rev;
                        let blocked = self.spawn_rejected.get(&id)
                            == Some(&(spec_rev, loaded.mission_gen))
                            || self.is_held(self.cmd_not_ready.get(&(id, HOLD_SPAWN)), spec_rev);
                        let mut sent = false;
                        if behind && !in_flight && !blocked && here && spawns > 0 {
                            sent = self.spawn(store, sim, id);
                            if sent {
                                spawns -= 1;
                            }
                        }
                        if !sent && !in_flight && !(behind && !blocked && here) {
                            self.order(store, sim, id, &bound);
                            self.options(store, sim, id);
                        }
                    }
                }
                State::Dematerializing => {
                    if g.captured {
                        self.destroy(store, sim, id);
                    } else if !self.inflight_for(
                        store,
                        id,
                        &[opcode::GROUP_CAPTURE_DESTROY, opcode::CAPTURE],
                    ) {
                        self.dematerialize(store, sim, id);
                    }
                }
                // A lost group with objects is settled by the next
                // enumeration, not destroyed.
                State::Lost => match g.on_lost.unwrap_or(self.cfg.on_lost) {
                    LostPolicy::Report => {}
                    LostPolicy::Respawn => {
                        // The gate: a group with a member that left as
                        // `MISSING` or `REMOVED`, and has no death fact, is
                        // never respawned in this generation. A member with
                        // a death fact is left out of the spawn. A weapon
                        // kill can come as `MISSING`
                        // with its death event up to a minute later, and a
                        // scripted removal can read as a kill or the other
                        // way round. No timer opens it (spec/world.md,
                        // "Respawn gate").
                        if store.gate_shut(id) {
                            if self.held.insert(id) {
                                self.counters.respawns_held += 1;
                            }
                            continue;
                        }
                        self.held.remove(&id);
                        // Objects DCS may still hold (a destroy that failed to
                        // its limit) are settled by an enumeration first: one
                        // used since the last HELLO, so the mirror is whole,
                        // and since the group was lost.
                        if g.authority == Authority::Sim
                            && here
                            && self.enumerated
                            && !self.lost_unread.contains_key(&id)
                            && !has_objects
                        {
                            store.respawn(id).expect("lost");
                        }
                    }
                    LostPolicy::Dead => {
                        store.transition(id, Trigger::PolicyDead).expect("lost");
                    }
                },
                // An adopted group is observed, never reconciled.
                State::Dead | State::Unspawnable | State::Adopted => {}
            }
        }
        if !self.attached {
            return;
        }
        // After every spawn and order: the map only informs the API.
        if !self.countries_held
            && !self.inflight_for(store, EntityId(0), &[opcode::COUNTRIES])
            && !self.is_held(self.cmd_not_ready.get(&(EntityId(0), HOLD_COUNTRIES)), 0)
            && !self.send(store, sim, EntityId(0), 0, Body::Countries)
        {
            return;
        }
        if !self.pins_plan(store, sim) || !self.orphans_plan(store, sim) {
            return;
        }
        self.bases_plan(store, sim);
    }

    /// Write a destroy of the entity, unless one is unanswered, held, or
    /// given up. Returns whether one was written.
    fn destroy(&mut self, store: &mut Store, sim: &mut dyn SimAdapter, id: EntityId) -> bool {
        let ops = [opcode::GROUP_DESTROY, opcode::STATIC_DESTROY];
        let given_up = self.drift_destroy_failures.get(&id).copied().unwrap_or(0)
            >= self.cfg.destroy_retries.max(1);
        if given_up
            || self.inflight_for(store, id, &ops)
            || self.is_held(self.cmd_not_ready.get(&(id, HOLD_DESTROY)), 0)
        {
            return false;
        }
        let body = match store.group(id).expect("group").kind {
            Kind::Group => Body::GroupDestroy,
            Kind::Static => Body::StaticDestroy,
        };
        self.send(store, sim, id, 0, body)
    }

    fn dematerialize(&mut self, store: &mut Store, sim: &mut dyn SimAdapter, id: EntityId) {
        if self.is_held(self.cmd_not_ready.get(&(id, HOLD_CAPTURE)), 0) {
            return;
        }
        let body = match store.group(id).expect("group").kind {
            Kind::Group => Body::GroupCaptureDestroy,
            Kind::Static => Body::Capture,
        };
        self.send(store, sim, id, 0, body);
    }

    /// Compile and send a spawn. Returns whether one was sent.
    fn spawn(&mut self, store: &mut Store, sim: &mut dyn SimAdapter, id: EntityId) -> bool {
        let g = store.group(id).expect("group").clone();
        let campaign = store.campaign();
        let living: Vec<&crate::store::Unit> = g
            .members
            .iter()
            .map(|m| store.unit(*m).expect("unit"))
            .filter(|u| !u.dead)
            .collect();
        if living.is_empty() {
            store.transition(id, Trigger::AllDead).expect("not final");
            return false;
        }
        // A member that left DCS with no death fact is never spawned again:
        // it may be dead (spec/persistence.md, "Restore").
        let living: Vec<&crate::store::Unit> = living
            .into_iter()
            .filter(|u| !u.missing && !u.removed)
            .collect();
        if living.is_empty() {
            store
                .transition(id, Trigger::HeldOut)
                .expect("materializing");
            return false;
        }
        let mut owed = Vec::new();
        let body = match g.kind {
            Kind::Group => {
                let name = ids::name(NameKind::Group, campaign, id);
                let units = living
                    .iter()
                    .map(|u| {
                        let mut t = vec![
                            ("name", lv::s(&ids::name(NameKind::Unit, campaign, u.id))),
                            ("type", lv::s(&u.type_name)),
                            ("x", lv::n(u.state.at.x)),
                            ("y", lv::n(u.state.at.z)),
                            ("alt", lv::n(u.state.at.y)),
                            ("heading", lv::n(u.state.heading)),
                        ];
                        if !u.skill.is_empty() {
                            t.push(("skill", lv::s(&u.skill)));
                        }
                        if let Some(p) = u.spawn_life_percent()
                            && p < FULL_LIFE
                        {
                            owed.push((u.id, p, u.state.life));
                        }
                        with_extra(lv::obj(t), &u.extra)
                    })
                    .collect();
                Body::GroupSpawn {
                    country: g.country,
                    category: g.category,
                    group: with_extra(
                        lv::obj(vec![("name", lv::s(&name)), ("units", lv::list(units))]),
                        &g.extra,
                    ),
                    name,
                }
            }
            Kind::Static => {
                let u = living[0];
                let name = ids::name(NameKind::Static, campaign, id);
                Body::StaticSpawn {
                    country: g.country,
                    table: static_spawn_table(campaign, &g, u, false),
                    name,
                }
            }
        };
        let sent = self.send(store, sim, id, g.spec_rev, body);
        if sent {
            self.restore_lives(store, sim, owed);
        }
        sent
    }

    /// Queue a `DAMAGE` for each spawned unit owed a life, right after its
    /// spawn: ring order runs it after the spawn, which names the unit
    /// (spec/world.md, "Spawn state"). The life a sample would replace is
    /// held until DCS applies the `DAMAGE`.
    fn restore_lives(
        &mut self,
        store: &mut Store,
        sim: &mut dyn SimAdapter,
        owed: Vec<(EntityId, f64, f32)>,
    ) {
        for (unit, p, life) in owed {
            let key = (self.epoch, self.next_seq);
            if self.effect_ready(store)
                && self.send(store, sim, unit, 0, Body::Damage { life_percent: p })
            {
                self.counters.lives_restored += 1;
                self.life_held
                    .insert(unit, ((life > 0.0).then_some(life), key));
            } else {
                self.life_lost(unit);
            }
        }
    }

    /// Whether a `PutGroup` life stands for the unit while its group's
    /// respawn is owed: what DCS reads of the old spawn does not replace it.
    fn life_asked(&self, store: &Store, unit: EntityId) -> bool {
        let Some(u) = store.unit(unit) else {
            return false;
        };
        u.captured.life_percent.is_some() && store.spawn_behind(u.group)
    }

    /// A restored life DCS did not take: counted, and reported once.
    fn life_lost(&mut self, unit: EntityId) {
        self.counters.lives_lost += 1;
        eprintln!(
            "nanoprobe: the life restore of unit {unit} was not applied; it runs at the life DCS gave it"
        );
    }

    /// A `DAMAGE` that restored a life is answered: the life is no longer
    /// held. One that DCS refused, rejected or never took is counted. One
    /// rejected only for its moment is sent again with its spawn, and one
    /// whose result was lost may have been applied: neither is counted.
    /// Returns whether the key was a life restore.
    fn life_resolved(&mut self, key: (u64, u64), outcome: Outcome, code: Option<u16>) -> bool {
        let Some(unit) = self
            .life_held
            .iter()
            .find(|(_, (_, k))| *k == key)
            .map(|(u, _)| *u)
        else {
            return false;
        };
        self.life_held.remove(&unit);
        match outcome {
            Outcome::Applied => {}
            Outcome::Unknown => eprintln!(
                "nanoprobe: the life restore of unit {unit} may not have been applied; the next sample shows its life"
            ),
            Outcome::Rejected if code.is_some_and(rejected_for_now) => {}
            _ => self.life_lost(unit),
        }
        true
    }

    /// Send each controller option the group's current spawn has not
    /// applied, after its order. An option DCS refused at this value is not
    /// sent again until the value changes or the group is spawned again.
    fn options(&mut self, store: &mut Store, sim: &mut dyn SimAdapter, id: EntityId) {
        let g = store.group(id).expect("group");
        if g.kind != Kind::Group
            || g.options.is_empty()
            || self.inflight_for(store, id, &[opcode::GROUP_OPTION])
            || self.is_held(self.cmd_not_ready.get(&(id, HOLD_OPTION)), 0)
        {
            return;
        }
        let held = self.option_held.get(&id);
        let todo: Vec<(u32, Lv)> = g
            .options
            .iter()
            .filter(|(k, v)| {
                held.and_then(|h| h.get(*k)) != Some(*v)
                    && self.option_refused.get(&(id, **k)) != Some(*v)
            })
            .map(|(k, v)| (*k, v.clone()))
            .collect();
        for (option, value) in todo {
            let key = (self.epoch, self.next_seq);
            let body = Body::GroupOption {
                option,
                value: value.clone(),
            };
            if !self.send(store, sim, id, 0, body) {
                return;
            }
            self.opt_sent.insert(key, (id, option, value));
        }
    }

    fn option_resolved(
        &mut self,
        c: &Journalled,
        gen_now: bool,
        outcome: Outcome,
        code: Option<u64>,
    ) {
        let Some((id, option, value)) = self.opt_sent.remove(&(c.epoch, c.seq)) else {
            return;
        };
        if !gen_now || c.agent_boot != self.agent_boot {
            return;
        }
        match outcome {
            Outcome::Applied => {
                self.option_held
                    .entry(id)
                    .or_default()
                    .insert(option, value);
            }
            Outcome::Refused => {
                self.option_refused.insert((id, option), value);
            }
            Outcome::Rejected if code == Some(rc::NOT_READY) => {
                self.hold_not_ready(id, HOLD_OPTION, 0);
            }
            _ => {}
        }
    }

    /// A base command of the kind (`owner`: `AIRBASE_OWNER`, else
    /// `WAREHOUSE_SET`) for the airbase is in flight. A sample then may show
    /// that command taking effect, so it is not a fact about the base.
    fn base_unresolved(&self, owner: bool, airbase: &str) -> bool {
        self.base_sent
            .values()
            .any(|(o, name, ..)| *o == owner && name == airbase)
    }

    /// An in-flight `WAREHOUSE_SET` or `WAREHOUSE_ADJUST` for the airbase
    /// names the item.
    fn item_unresolved(&self, airbase: &str, item: &Item) -> bool {
        self.base_sent
            .values()
            .any(|(o, name, _, diff)| !*o && name == airbase && diff.get(item).is_some())
            || self
                .adjust_sent
                .values()
                .any(|(name, delta)| name == airbase && delta.get(item).is_some())
    }

    /// `AIRBASE`: the owner of an airbase. An owner that changes from the
    /// one last seen is DCS's doing (a capture) or our own command taking
    /// effect. It replaces the desired owner only when the last sample
    /// matched the desired owner: the controller's value was then in effect
    /// and DCS moved away from it. A sample that changes while the desired
    /// owner is still unsent is not a fact about our value, so it is kept.
    fn airbase_sample(&mut self, store: &mut Store, a: &Airbase) {
        let theater = store
            .loaded()
            .map(|l| l.theater.clone())
            .unwrap_or_default();
        // Another object under the name is another airbase, whose old one's
        // `OBJECT_GONE` was lost: what was seen of the old one is kept as
        // `base_gone` keeps it, and forgotten.
        if let Some(old) = self.bases.get(&a.airbase)
            && old.object != 0
            && a.object != 0
            && old.object != a.object
        {
            let old = old.clone();
            self.keep_gone(&a.airbase, old);
        }
        self.settle(store, &theater, &a.airbase, Part::Owner);
        let play = self.is_play(&a.airbase, Part::Owner);
        let unresolved = self.base_unresolved(true, &a.airbase);
        let seen = self.bases.entry(a.airbase.clone()).or_default();
        seen.object = a.object;
        let prev = seen.coalition.replace(a.coalition);
        let own = self.own_owner.remove(&a.airbase).unwrap_or_default();
        let desired = store
            .desired_owner(&theater, &a.airbase)
            .map(|d| d.coalition);
        if play
            && !unresolved
            && !own.contains(&a.coalition)
            && prev.is_some_and(|p| p != a.coalition)
            && prev == desired
        {
            store.observe_airbase_owner(&theater, &a.airbase, a.coalition);
        }
        self.record_last(store, &a.airbase);
    }

    /// Whether the part's samples of the airbase are play.
    fn is_play(&self, name: &str, part: Part) -> bool {
        self.play.contains(&(name.to_owned(), part))
    }

    /// The sample of a part after its restore was answered, and its desired
    /// value sent: the part's samples are play again (spec/world.md,
    /// "Airbase owner and stock").
    fn settle(&mut self, store: &Store, theater: &str, name: &str, part: Part) {
        let key = (name.to_owned(), part);
        let Some(r) = self.restores.get(&key) else {
            return;
        };
        let busy = !r.sent
            || r.inflight > 0
            || self
                .base_sent
                .values()
                .any(|(o, n, ..)| Part::of(*o) == part && n == name)
            || self.desired_due(store, theater, name, part);
        if !busy {
            self.restores.remove(&key);
            self.play.insert(key);
        }
    }

    /// Whether a desired owner or count of the airbase's part differs from
    /// its sample and has not been sent at its revision: `bases_plan` sends
    /// it.
    fn desired_due(&self, store: &Store, theater: &str, name: &str, part: Part) -> bool {
        let Some(seen) = self.bases.get(name) else {
            return false;
        };
        match part {
            Part::Owner => store.desired_owner(theater, name).is_some_and(|d| {
                seen.coalition.is_some_and(|c| c != d.coalition)
                    && self.owner_sent.get(name) != Some(&d.rev)
            }),
            Part::Stock => store.desired_stock(theater, name).is_some_and(|d| {
                self.stock_sent.get(name) != Some(&d.rev)
                    && seen
                        .stock
                        .as_ref()
                        .is_some_and(|s| d.stock.items().iter().any(|(i, c)| s.get(i) != Some(*c)))
            }),
        }
    }

    /// Keep an airbase's latest samples as its last known owner and stock in
    /// the store, each part once its samples are play, with the generation
    /// of that part's sample.
    fn record_last(&mut self, store: &mut Store, name: &str) {
        if removed_farp(store, name) {
            // A removed FARP's airbase is not restored again: its row goes.
            if store.airbase_last(name).is_some() {
                store.set_airbase_last(name, None);
            }
            return;
        }
        let owner = self.is_play(name, Part::Owner);
        let stock = self.is_play(name, Part::Stock);
        if !owner && !stock {
            return;
        }
        let Some(seen) = self.bases.get(name) else {
            return;
        };
        let prev = store.airbase_last(name).cloned().unwrap_or_default();
        let now = (self.agent_boot, store.loaded().map_or(0, |l| l.mission_gen));
        let mut last = prev.clone();
        if owner && seen.coalition.is_some() {
            last.coalition = seen.coalition;
            (last.agent_boot, last.mission_gen) = now;
        }
        if stock && seen.stock.is_some() {
            last.stock = seen.stock.clone();
            (last.stock_agent_boot, last.stock_mission_gen) = now;
        }
        if last != prev {
            store.set_airbase_last(name, Some(last));
        }
    }

    /// A spawned FARP's static is gone, and its airbase with it (spec/world.md,
    /// "Kinds"): what was seen and sent for it is forgotten. The desired
    /// owner and stock stay in the store by name, so a FARP spawned again
    /// under the name gets them sent again once its first samples come.
    fn base_gone(&mut self, object: u64) {
        if object == 0 {
            return;
        }
        let names: Vec<String> = self
            .bases
            .iter()
            .filter(|(_, b)| b.object == object)
            .map(|(n, _)| n.clone())
            .collect();
        for name in names {
            match self.bases.get(&name).cloned() {
                Some(seen) => self.keep_gone(&name, seen),
                None => self.forget_base(&name),
            }
        }
    }

    /// Keep what the samples said of an airbase whose object went, and
    /// which of its parts were play, for a revision's carry; then forget it.
    fn keep_gone(&mut self, name: &str, seen: BaseSeen) {
        self.gone_seen.insert(name.to_owned(), seen);
        for part in [Part::Owner, Part::Stock] {
            if self.is_play(name, part) {
                self.gone_play.insert((name.to_owned(), part));
            }
        }
        self.forget_base(name);
    }

    /// Forget what was seen and sent of an airbase's owner and stock.
    fn forget_base(&mut self, name: &str) {
        self.bases.remove(name);
        self.owner_sent.remove(name);
        self.stock_sent.remove(name);
        self.own_owner.remove(name);
        self.own_stock.remove(name);
        for part in [Part::Owner, Part::Stock] {
            self.play.remove(&(name.to_owned(), part));
        }
    }

    /// A heliport's `STATIC_SPAWN` resolved, whatever its outcome: DCS may
    /// hold a new airbase under the static's name, with an empty warehouse
    /// and the coalition of the static's country (spec/world.md, "Revising
    /// a static"). What was seen and sent of the name is forgotten, so the
    /// new airbase's first samples are not read as play, and the desired
    /// owner and stock are sent again. The `OBJECT_GONE` of the old object
    /// does the same through `base_gone`, but a gap can lose it.
    ///
    /// For a `live` FARP spawned again in the generation, a revision, that
    /// DCS took or may have taken (`took`: applied or unknown), what the
    /// samples last said of the old airbase is kept, from what `base_gone`
    /// kept when the old object's `OBJECT_GONE` came first, or else from
    /// its entry. It is carried to the new airbase once its samples come
    /// (`restore_plan`). A carry not yet confirmed by a sample is kept, and
    /// sent again to the newest airbase: a revision soon after another, or
    /// a spawn sent again after an unknown outcome, carries the first
    /// airbase's state. A spawn DCS did not take builds no carry; it keeps
    /// the old airbase's samples for the next one, which later samples of
    /// the same object refresh. Every spawn resolves, by
    /// its `RESULT` or as unknown at the next `HELLO`; an `OBJECT_GONE` can
    /// be lost to a gap.
    fn farp_spawn_resolved(&mut self, store: &Store, id: EntityId, revised: bool, took: bool) {
        let name = ids::name(NameKind::Static, store.campaign(), id);
        if revised && !took {
            // DCS kept the old airbase, or dropped it with nothing in its
            // place (a group that made no airbase). What the samples last
            // said of it stays the seed of the next taken spawn's carry;
            // newer samples of the kept airbase replace it.
            // Every entry since is the kept airbase's.
            let seed = refreshed(self.gone_seen.remove(&name), self.bases.get(&name), true);
            if let Some(seed) = seed {
                self.gone_seen.insert(name.clone(), seed);
            }
            // The airbase DCS kept stays in play, part by part.
            let play: Vec<Part> = [Part::Owner, Part::Stock]
                .into_iter()
                .filter(|p| self.is_play(&name, *p))
                .collect();
            self.forget_base(&name);
            for part in play {
                self.play.insert((name.clone(), part));
            }
            return;
        }
        // An entry now may be the new airbase's: only the same object refreshes.
        let gone = refreshed(self.gone_seen.remove(&name), self.bases.get(&name), false);
        if revised && took {
            let target = gone.or_else(|| self.bases.get(&name).cloned());
            for part in [Part::Owner, Part::Stock] {
                let key = (name.clone(), part);
                let was_play = self.play.contains(&key) || self.gone_play.remove(&key);
                if let Some(c) = self.restores.get_mut(&key) {
                    c.sent = false;
                } else if let Some(target) = target.clone().filter(|_| was_play) {
                    // A part that was neither play nor restoring holds no
                    // value of the campaign's: the new airbase's first
                    // sample of it starts a restore from the store.
                    self.restores.insert(
                        (name.clone(), part),
                        Restore {
                            target,
                            carried: true,
                            sent: false,
                            inflight: 0,
                        },
                    );
                }
            }
        }
        for part in [Part::Owner, Part::Stock] {
            self.gone_play.remove(&(name.clone(), part));
        }
        self.forget_base(&name);
    }

    /// Send an airbase the owner and the stock it is owed, each once, after
    /// that part is sampled: the owner when no desired owner is set, and
    /// every item without a desired count that the sample does not already
    /// show and DCS does not keep unlimited. A part's restore is made from
    /// the store's last known value for an airbase whose first sample of the
    /// part in the generation came, and for a revised FARP from its old
    /// airbase's samples (spec/world.md, "Airbase owner and stock",
    /// "Revising a static"). A desired value wins where set: `bases_plan`
    /// sends it. Returns false when a command could not be written.
    fn restore_plan(&mut self, store: &mut Store, sim: &mut dyn SimAdapter, theater: &str) -> bool {
        let first: Vec<(String, Part)> = self
            .bases
            .iter()
            .flat_map(|(n, b)| {
                [Part::Owner, Part::Stock]
                    .into_iter()
                    .filter(|p| p.sampled(b))
                    .map(|p| (n.clone(), p))
            })
            .filter(|k| !self.play.contains(k) && !self.restores.contains_key(k))
            .collect();
        for (name, part) in first {
            // An airbase the store holds nothing of has nothing to restore; its
            // next samples are play.
            let last = store.airbase_last(&name).cloned().unwrap_or_default();
            // A value of this very generation is play, not a past one to
            // restore: the sidecar restarted inside the generation.
            let now = store.loaded().map(|l| (l.agent_boot, l.mission_gen));
            let stamp = match part {
                Part::Owner => (last.agent_boot, last.mission_gen),
                Part::Stock => (last.stock_agent_boot, last.stock_mission_gen),
            };
            if now.is_some() && now == Some(stamp) {
                self.play.insert((name, part));
                continue;
            }
            let target = match part {
                Part::Owner => BaseSeen {
                    object: 0,
                    coalition: last.coalition,
                    stock: None,
                },
                Part::Stock => BaseSeen {
                    object: 0,
                    coalition: None,
                    stock: last.stock,
                },
            };
            self.restores.insert(
                (name, part),
                Restore {
                    target,
                    carried: false,
                    sent: false,
                    inflight: 0,
                },
            );
        }
        let ready: Vec<(String, Part)> = self
            .restores
            .iter()
            .filter(|((n, p), c)| !c.sent && self.bases.get(n).is_some_and(|b| p.sampled(b)))
            .map(|(k, _)| k.clone())
            .collect();
        for key in ready {
            let (name, part) = key.clone();
            let now = self.bases.get(&name).expect("ready").clone();
            if removed_farp(store, &name) {
                self.restores.remove(&key);
                if store.airbase_last(&name).is_some() {
                    store.set_airbase_last(&name, None);
                }
                continue;
            }
            // A write that fails leaves the restore unsent, for the next plan.
            let (old, carried) = {
                let r = self.restores.get(&key).expect("ready");
                (r.target.clone(), r.carried)
            };
            match part {
                Part::Owner => {
                    if let Some(c) = old.coalition
                        && store.desired_owner(theater, &name).is_none()
                        && now.coalition != Some(c)
                    {
                        let k = (self.epoch, self.next_seq);
                        let body = Body::AirbaseOwner {
                            coalition: c,
                            airbase: name.clone(),
                        };
                        if !self.send(store, sim, EntityId(0), 0, body) {
                            return false;
                        }
                        self.counted(carried);
                        self.restore_sent.insert(k);
                        self.restores.get_mut(&key).expect("ready").inflight += 1;
                        self.base_sent
                            .insert(k, (true, name.clone(), c, Stock::default()));
                    }
                }
                Part::Stock => {
                    let desired = store.desired_stock(theater, &name).map(|d| d.stock.clone());
                    let seen = now.stock.unwrap_or_default();
                    let farp = ids::parse(&name).is_some_and(|n| n.kind == NameKind::Static);
                    let mut diff = Stock::default();
                    for (item, count) in old.stock.unwrap_or_default().items() {
                        let set = desired.as_ref().is_some_and(|d| d.get(&item).is_some());
                        if !set && seen.get(&item) != Some(count) && !unlimited(&seen, &item, farp)
                        {
                            diff.set(item, count);
                        }
                    }
                    if !diff.is_empty() {
                        let k = (self.epoch, self.next_seq);
                        let body = Body::WarehouseSet {
                            airbase: name.clone(),
                            stock: diff.to_lv(),
                        };
                        if !self.send(store, sim, EntityId(0), 0, body) {
                            return false;
                        }
                        self.counted(carried);
                        self.restore_sent.insert(k);
                        self.restores.get_mut(&key).expect("ready").inflight += 1;
                        self.base_sent.insert(k, (false, name.clone(), 0, diff));
                    }
                }
            }
            self.restores.get_mut(&key).expect("ready").sent = true;
        }
        true
    }

    /// Count a restoring command written.
    fn counted(&mut self, carried: bool) {
        if carried {
            self.counters.carried += 1;
        } else {
            self.counters.restored += 1;
        }
    }

    /// Whether a position row does not replace a static's place
    /// (spec/world.md, "Revisions", "Revising a static"): a static that
    /// cannot move keeps its spec place, and a cargo whose spawn is owed at
    /// a newer revision keeps the revised place.
    fn keeps_place(&self, store: &Store, unit: EntityId) -> bool {
        store.unit(unit).is_some_and(|u| {
            store.group(u.group).is_some_and(|g| {
                g.kind == Kind::Static
                    && (!matches!(lv::get(&u.extra, "category"), Some(Lv::String(c)) if c == b"Cargos")
                        || store.spawn_behind(g.id))
            })
        })
    }

    /// `WAREHOUSE`: the stock of an airbase. A count that changes from the
    /// one last seen replaces the desired count of an item the controller
    /// set, only when the last sample matched that desired count: DCS used
    /// it, or an adjustment changed it, after our value took effect. A
    /// change while the desired count is still unsent is kept.
    fn warehouse_sample(&mut self, store: &mut Store, w: &Warehouse) {
        let theater = store
            .loaded()
            .map(|l| l.theater.clone())
            .unwrap_or_default();
        let stock = Stock::from_lv(&w.stock);
        // A sample after every restoring command was answered: the restore
        // stands in DCS, a later revision carries this airbase's state, and
        // the sample is play.
        self.settle(store, &theater, &w.airbase, Part::Stock);
        let play = self.is_play(&w.airbase, Part::Stock);
        let seen = self.bases.entry(w.airbase.clone()).or_default();
        let prev = seen.stock.replace(stock.clone());
        let own = self.own_stock.remove(&w.airbase).unwrap_or_default();
        if let Some(prev) = prev.filter(|_| play) {
            for (item, count) in stock.items() {
                if self.item_unresolved(&w.airbase, &item) {
                    continue;
                }
                let desired = store
                    .desired_stock(&theater, &w.airbase)
                    .and_then(|d| d.stock.get(&item));
                let ours = own.iter().any(|o| o.get(&item) == Some(count));
                if !ours && prev.get(&item) != Some(count) && prev.get(&item) == desired {
                    store.observe_stock_item(&theater, &w.airbase, &item, count);
                }
            }
        }
        self.record_last(store, &w.airbase);
    }

    /// Send an owner or a stock the latest sample does not show, once per
    /// desired revision and mission generation.
    fn bases_plan(&mut self, store: &mut Store, sim: &mut dyn SimAdapter) {
        // The airbase of a FARP the store no longer holds still samples until
        // DCS takes its destroy, which a paused server holds back (LIVE,
        // docs/results/2026-11-25-farp-fixes.md): it gets no owner or stock.
        if self.is_held(self.cmd_not_ready.get(&(EntityId(0), HOLD_BASES)), 0) {
            return;
        }
        let theater = store.loaded().expect("ready").theater.clone();
        if !self.restore_plan(store, sim, &theater) {
            return;
        }
        let owners: Vec<(String, u32, u64)> = store
            .desired_owners()
            .filter(|((t, _), _)| *t == theater)
            .map(|((_, a), d)| (a.clone(), d.coalition, d.rev))
            .collect();
        for (airbase, coalition, rev) in owners {
            if removed_farp(store, &airbase) {
                continue;
            }
            let differs = self
                .bases
                .get(&airbase)
                .and_then(|b| b.coalition)
                .is_some_and(|c| c != coalition);
            if !differs || self.owner_sent.get(&airbase) == Some(&rev) {
                continue;
            }
            let key = (self.epoch, self.next_seq);
            let body = Body::AirbaseOwner {
                coalition,
                airbase: airbase.clone(),
            };
            if !self.send(store, sim, EntityId(0), 0, body) {
                return;
            }
            self.owner_sent.insert(airbase.clone(), rev);
            self.base_sent
                .insert(key, (true, airbase, coalition, Stock::default()));
        }
        let stocks: Vec<(String, Stock, u64)> = store
            .desired_stocks()
            .filter(|((t, _), _)| *t == theater)
            .map(|((_, a), d)| (a.clone(), d.stock.clone(), d.rev))
            .collect();
        for (airbase, desired, rev) in stocks {
            if removed_farp(store, &airbase) {
                continue;
            }
            let Some(seen) = self.bases.get(&airbase).and_then(|b| b.stock.as_ref()) else {
                continue;
            };
            let mut diff = Stock::default();
            for (item, count) in desired.items() {
                if seen.get(&item) != Some(count) {
                    diff.set(item, count);
                }
            }
            if diff.is_empty() || self.stock_sent.get(&airbase) == Some(&rev) {
                continue;
            }
            let key = (self.epoch, self.next_seq);
            let body = Body::WarehouseSet {
                airbase: airbase.clone(),
                stock: diff.to_lv(),
            };
            if !self.send(store, sim, EntityId(0), 0, body) {
                return;
            }
            self.stock_sent.insert(airbase.clone(), rev);
            self.base_sent.insert(key, (false, airbase, 0, diff));
        }
    }

    /// An `AIRBASE_OWNER` or `WAREHOUSE_SET` resolved. Applied or refused,
    /// it is not sent again at this revision; a command the agent did not
    /// take, or whose answer was lost, is derived again.
    fn base_resolved(&mut self, c: &Journalled, outcome: Outcome, res: Option<&CommandResult>) {
        let Some((owner, name, coalition, stock)) = self.base_sent.remove(&(c.epoch, c.seq)) else {
            return;
        };
        let restoring = self.restore_sent.remove(&(c.epoch, c.seq));
        if outcome == Outcome::Applied {
            if owner {
                self.own_owner
                    .entry(name.clone())
                    .or_default()
                    .push(coalition);
            } else {
                self.own_stock
                    .entry(name.clone())
                    .or_default()
                    .push(stock.clone());
            }
        }
        let code = res.map(|r| r.code);
        let again = match outcome {
            Outcome::Unknown | Outcome::NotSent => true,
            Outcome::Rejected => code.is_some_and(rejected_for_now),
            _ => false,
        };
        if restoring {
            // A restoring command that does not apply for now is not derived
            // again from a desired value: its restore is sent again.
            if let Some(e) = self.restores.get_mut(&(name.clone(), Part::of(owner))) {
                e.inflight = e.inflight.saturating_sub(1);
                if again {
                    e.sent = false;
                }
            }
        } else if again {
            if owner {
                self.owner_sent.remove(&name);
            } else {
                self.stock_sent.remove(&name);
            }
        }
        if outcome == Outcome::Rejected && code.map(u64::from) == Some(rc::NOT_READY) {
            self.hold_not_ready(EntityId(0), HOLD_BASES, 0);
        }
    }

    /// A `COUNTRIES` resolved: an applied answer gives the map. Any other
    /// outcome leaves the reconciler without one, and the query is sent
    /// again after a hold.
    fn countries_resolved(
        &mut self,
        store: &mut Store,
        c: &Journalled,
        outcome: Outcome,
        res: Option<&CommandResult>,
    ) {
        let gen_now = c.agent_boot == self.agent_boot
            && store
                .loaded()
                .is_some_and(|l| l.agent_boot == c.agent_boot && l.mission_gen == c.mission_gen);
        if !gen_now {
            return;
        }
        match res {
            Some(r) if outcome == Outcome::Applied && u64::from(r.code) == rc::APPLIED => {
                let mut map = BTreeMap::new();
                if let Lv::Table(pairs) = &r.value {
                    for (k, v) in pairs {
                        if let (Lv::Number(k), Lv::Number(v)) = (k, v)
                            && *k >= 0.0
                            && *v >= 0.0
                        {
                            map.insert(*k as u32, *v as u32);
                        }
                    }
                }
                store.set_countries(Some(map));
                self.countries_held = true;
            }
            _ => self.hold_not_ready(EntityId(0), HOLD_COUNTRIES, 0),
        }
    }

    fn effect_ready(&self, store: &Store) -> bool {
        self.ready(store) && self.attached && self.campaign_sent
    }

    /// Whether a server-scoped command can be sent: the agent is attached and
    /// the campaign announced. No mission needs to run.
    pub(crate) fn server_ready(&self) -> bool {
        self.attached && self.epoch != 0 && self.campaign_sent
    }

    /// Add to or take from a warehouse's stock: a `WAREHOUSE_ADJUST`, an
    /// effect, never sent again. Returns the command's (epoch, seq), whose
    /// result [`Reconciler::effect_result`] gives, or None when nothing can
    /// be sent now.
    pub fn adjust_warehouse(
        &mut self,
        store: &mut Store,
        sim: &mut dyn SimAdapter,
        airbase: &str,
        delta: &Stock,
    ) -> Option<(u64, u64)> {
        if !self.effect_ready(store) {
            return None;
        }
        let key = (self.epoch, self.next_seq);
        let body = Body::WarehouseAdjust {
            airbase: airbase.to_owned(),
            delta: delta.to_lv(),
        };
        let sent = self.send(store, sim, EntityId(0), 0, body);
        if sent {
            self.adjust_sent
                .insert(key, (airbase.to_owned(), delta.clone()));
        }
        sent.then_some(key)
    }

    /// Set a bound unit's life, as a percentage of its initial life: a
    /// `DAMAGE`, an effect. None when nothing can be sent now or DCS holds
    /// no object of the unit.
    pub fn damage(
        &mut self,
        store: &mut Store,
        sim: &mut dyn SimAdapter,
        unit: EntityId,
        life_percent: f64,
    ) -> Option<(u64, u64)> {
        if !self.effect_ready(store) || !self.is_bound(store, unit) {
            return None;
        }
        let key = (self.epoch, self.next_seq);
        self.send(store, sim, unit, 0, Body::Damage { life_percent })
            .then_some(key)
    }

    /// Play a sound file: a `SOUND`, an effect, never sent again. A `GROUP`
    /// or `UNIT` scope needs DCS to hold an object of the target (None
    /// otherwise), as does any call when nothing can be sent now.
    pub fn sound(
        &mut self,
        store: &mut Store,
        sim: &mut dyn SimAdapter,
        scope: u32,
        target: u64,
        file: &str,
    ) -> Option<(u64, u64)> {
        if !self.effect_ready(store) || !self.scope_bound(store, scope, target) {
            return None;
        }
        let key = (self.epoch, self.next_seq);
        let body = Body::Sound {
            scope,
            target,
            file: file.to_owned(),
        };
        self.send(store, sim, EntityId(0), 0, body).then_some(key)
    }

    /// Show a picture: a `PICTURE`, an effect, never sent again. None as for
    /// [`Reconciler::sound`].
    pub fn picture(
        &mut self,
        store: &mut Store,
        sim: &mut dyn SimAdapter,
        body: Body,
    ) -> Option<(u64, u64)> {
        let Body::Picture { scope, target, .. } = &body else {
            return None;
        };
        if !self.effect_ready(store) || !self.scope_bound(store, *scope, *target) {
            return None;
        }
        let key = (self.epoch, self.next_seq);
        self.send(store, sim, EntityId(0), 0, body).then_some(key)
    }

    /// Take every picture off screen: a `PICTURE_STOP`, an effect.
    pub fn picture_stop(
        &mut self,
        store: &mut Store,
        sim: &mut dyn SimAdapter,
    ) -> Option<(u64, u64)> {
        if !self.effect_ready(store) {
            return None;
        }
        let key = (self.epoch, self.next_seq);
        self.send(store, sim, EntityId(0), 0, Body::PictureStop)
            .then_some(key)
    }

    /// Start a radio broadcast: a `BROADCAST`, an effect, never sent again.
    /// None when nothing can be sent now.
    pub fn broadcast(
        &mut self,
        store: &mut Store,
        sim: &mut dyn SimAdapter,
        body: Body,
    ) -> Option<(u64, u64)> {
        if !matches!(body, Body::Broadcast { .. }) || !self.effect_ready(store) {
            return None;
        }
        let key = (self.epoch, self.next_seq);
        self.send(store, sim, EntityId(0), 0, body).then_some(key)
    }

    /// Stop a radio broadcast by its name: a `BROADCAST_STOP`, an effect.
    pub fn broadcast_stop(
        &mut self,
        store: &mut Store,
        sim: &mut dyn SimAdapter,
        name: &str,
    ) -> Option<(u64, u64)> {
        if !self.effect_ready(store) {
            return None;
        }
        let key = (self.epoch, self.next_seq);
        let body = Body::BroadcastStop {
            name: name.to_owned(),
        };
        self.send(store, sim, EntityId(0), 0, body).then_some(key)
    }

    /// Whether a scope's target is something DCS can be asked about: any
    /// scope but `GROUP` and `UNIT`, or an entity DCS holds an object of.
    fn scope_bound(&self, store: &Store, scope: u32, target: u64) -> bool {
        !matches!(scope, 3 | 4) || self.is_bound(store, EntityId(target))
    }

    /// Read a live group's or static's state from DCS: a `CAPTURE`, a query.
    /// The store takes what DCS reads when the result arrives. None when
    /// nothing can be sent now.
    pub fn capture(
        &mut self,
        store: &mut Store,
        sim: &mut dyn SimAdapter,
        entity: EntityId,
    ) -> Option<(u64, u64)> {
        if !self.effect_ready(store) {
            return None;
        }
        let key = (self.epoch, self.next_seq);
        self.send(store, sim, entity, 0, Body::Capture)
            .then_some(key)
    }

    /// Whether DCS holds an object of the unit, group or static.
    pub fn is_bound(&self, store: &Store, entity: EntityId) -> bool {
        self.binding
            .values()
            .any(|r| r.unit == entity || r.group == entity)
            || self.is_adopted(store, entity)
    }

    /// How an effect or a query this reconciler sent ended, by the
    /// (epoch, seq) the call returned; None while it is unanswered.
    pub fn effect_result(&self, key: (u64, u64)) -> Option<&EffectResult> {
        self.effects.get(&key)
    }

    fn order(
        &mut self,
        store: &mut Store,
        sim: &mut dyn SimAdapter,
        id: EntityId,
        bound: &HashMap<EntityId, u64>,
    ) {
        let g = store.group(id).expect("group");
        let Some(intent) = &g.order else { return };
        if g.kind != Kind::Group || self.inflight_for(store, id, &[opcode::GROUP_ORDER]) {
            return;
        }
        let binding = &self.binding;
        let object_of = |e: EntityId| binding.iter().find(|(_, r)| r.unit == e).map(|(o, _)| *o);
        let adopted = |t: EntityId| self.adopted_target(t);
        // An adopted target is named by its DCS group ID or object ID while
        // it is adopted (spec/world.md, "Adopted entities").
        let target_now = |t: EntityId| match (adopted(t), store.group(t)) {
            (Some((true, dcs)), _) => Some(Target::Group(dcs)),
            (Some((false, object)), _) => Some(Target::Unit(object)),
            (None, Some(x)) if x.state == State::Adopted => None,
            (None, Some(x)) if x.kind == Kind::Group => bound
                .get(&t)
                .copied()
                .filter(|v| *v != 0)
                .map(Target::Group),
            (None, Some(_)) => object_of(t).map(Target::Static),
            (None, None) if store.is_adopted(t) => None,
            (None, None) => object_of(t).map(Target::Unit),
        };
        let rev = g.order_rev;
        let held = self.order_held.get(&id).copied().unwrap_or(0);
        if held >= rev
            || self.order_refused.get(&id).map(|r| r.0) == Some(rev)
            || self.is_held(self.cmd_not_ready.get(&(id, HOLD_ORDER)), rev)
        {
            return;
        }
        let lead = g
            .members
            .iter()
            .map(|m| store.unit(*m).expect("unit"))
            .find(|u| !u.dead && !store.held(u.id));
        let status = intents::Status {
            at: lead.map(|u| (u.state.at.x, u.state.at.z)),
            progress: g.progress,
        };
        match intents::compile(intent, status, target_now) {
            Compiled::Task(task) => {
                let loaded = store.loaded().cloned().expect("ready");
                store
                    .order_sent(id, loaded.agent_boot, loaded.mission_gen, rev)
                    .expect("group");
                self.send(store, sim, id, rev, Body::GroupOrder(task));
            }
            Compiled::Done => {
                self.order_held.insert(id, rev);
            }
            Compiled::Waiting(_) => {}
        }
    }
}

/// A DCS table with the author's further keys added. A key the platform
/// sets (name, type, position, heading, units, skill) keeps the platform's
/// value: the platform's names are how it finds its objects again.
/// A life at or above this percentage is spawned as is: no `DAMAGE` follows.
const FULL_LIFE: f64 = 99.95;

/// The keys of a heliport group's first unit that its group table repeats:
/// which of the two DCS reads is in docs/results/2026-11-25-farp-groups.md.
const GROUP_COPIED: [&str; 4] = ["dynamicSpawn", "allowHotStart", "dynamicCargo", "hidden"];

/// The `static` value of a static's `STATIC_SPAWN`: its static table, or for
/// a heliport group the group table of `coalition.addGroup(country, -1, ...)`,
/// whose first unit is the static (spec/commands.md, "Layout:
/// STATIC_SPAWN"). With `dead` every table says `dead = true`, the ruin;
/// without, a `dead` key among the further keys is dropped, so a live static
/// never spawns destroyed.
pub(super) fn static_spawn_table(campaign: CampaignId, g: &Group, u: &Unit, dead: bool) -> Lv {
    let unit = |name: &str, type_name: &str, x: f64, z: f64, heading: f64, extra: &Lv| {
        let mut pairs = vec![
            ("name", lv::s(name)),
            ("type", lv::s(type_name)),
            ("x", lv::n(x)),
            ("y", lv::n(z)),
            ("heading", lv::n(heading)),
        ];
        if dead {
            pairs.push((ruins::DEAD_KEY, Lv::Bool(true)));
        }
        with_extra(lv::obj(pairs), &ruins::without_dead(extra))
    };
    let first = unit(
        &ids::name(NameKind::Static, campaign, g.id),
        &u.type_name,
        u.state.at.x,
        u.state.at.z,
        u.state.heading,
        &u.extra,
    );
    // Every heliport goes through `addGroup`, a single one too: a group
    // spawn under a name replaces what holds it, a group included, at once,
    // where `addStaticObject` over a group's first name leaves the group
    // standing (LIVE, docs/results/2026-11-25-farp-groups.md).
    let heliport =
        matches!(lv::get(&u.extra, "category"), Some(Lv::String(c)) if c == b"Heliports");
    // A single heliport's ruin keeps `addStaticObject`, whose `dead` spawn
    // DCS applies (LIVE for other statics, docs/results/2026-11-18-ruins.md);
    // what `addGroup` makes of a dead heliport is UNVERIFIED.
    if g.further.is_empty() && (!heliport || dead) {
        return first;
    }
    let mut units = vec![first];
    for f in &g.further {
        units.push(unit(
            &ids::name(NameKind::Static, campaign, f.id),
            &f.type_name,
            f.at.x,
            f.at.z,
            f.heading,
            &f.extra,
        ));
    }
    let mut pairs = vec![
        ("name", lv::s(&ids::name(NameKind::Group, campaign, g.id))),
        ("units", lv::list(units)),
    ];
    if dead {
        pairs.push((ruins::DEAD_KEY, Lv::Bool(true)));
    }
    let mut table = lv::obj(pairs);
    for key in GROUP_COPIED {
        if let Some(v) = lv::get(&u.extra, key) {
            table = with_extra(table, &lv::obj(vec![(key, v.clone())]));
        }
    }
    table
}

fn with_extra(table: Lv, extra: &Lv) -> Lv {
    let (Lv::Table(mut pairs), Lv::Table(more)) = (table.clone(), extra) else {
        // No further keys (nil), or a value that is not a table.
        return table;
    };
    for (k, v) in more {
        if !pairs.iter().any(|(pk, _)| pk == k) {
            pairs.push((k.clone(), v.clone()));
        }
    }
    Lv::Table(pairs)
}

fn unbind_group(binding: &mut HashMap<u64, Binding>, id: EntityId) {
    binding.retain(|_, r| r.group != id);
}

/// The units a spawn's group table names, by their platform names.
fn unit_names(group: &Lv, campaign: CampaignId, key: &str) -> Vec<EntityId> {
    lv::get(group, key)
        .map(|u| {
            lv::items(u)
                .into_iter()
                .filter_map(|t| lv::str_at(t, "name"))
                .filter_map(|n| ids::parse(&n))
                .filter(|p| ids::of_campaign(p, campaign))
                .map(|p| p.entity)
                .collect()
        })
        .unwrap_or_default()
}

/// The outcome a result code gives a command of an opcode.
pub fn outcome_of(code: u16, opcode: u16) -> Outcome {
    classify(code, opcode)
}

/// The kept samples of an airbase (`seed`), refreshed field by field by
/// the current entry when it is of the same object, or, when `kept` says
/// DCS kept the airbase, whatever its object (a `WAREHOUSE` row before its
/// `AIRBASE` has none yet). Otherwise an entry of another object is a new
/// airbase's and leaves the seed as it is. With no seed, the entry.
fn refreshed(seed: Option<BaseSeen>, now: Option<&BaseSeen>, kept: bool) -> Option<BaseSeen> {
    match (seed, now) {
        (Some(g), Some(b)) if kept || (b.object != 0 && b.object == g.object) => Some(BaseSeen {
            object: if b.object != 0 { b.object } else { g.object },
            coalition: b.coalition.or(g.coalition),
            stock: b.stock.clone().or(g.stock),
        }),
        (Some(g), _) => Some(g),
        (None, b) => b.cloned(),
    }
}

/// The amount `getInventory` lists for a liquid of unlimited fuel (LIVE,
/// docs/results/2026-11-17-person-fixes.md).
const UNLIMITED_LIQUID: f64 = 100_000.0;

/// Whether DCS keeps the category of `item` unlimited in a warehouse, by its
/// sample: unlimited fuel reads 100,000, and an unlimited airdrome lists no
/// weapon (LIVE, docs/results/2026-11-17-person-fixes.md; the listing of an
/// unlimited kind is UNVERIFIED beyond those). A spawned FARP's warehouse is
/// new and empty, so an empty listing says nothing there. Aircraft are never
/// unlimited here: an unlimited warehouse lists none (LIVE,
/// docs/results/2026-12-03-airport-ids-live.md) unless a script or an
/// adjustment added a kind (LIVE for munitions,
/// docs/results/2026-11-17-person-fixes.md; UNVERIFIED for aircraft), so a
/// kind the last known stock lists was sampled while limited or added that
/// way, and an airport whose play copy lists none (dynamic spawn) gets
/// it back. An airport unlimited since ignores the set (LIVE, E6); whether
/// its next sample lists the kind is UNVERIFIED (spec/world.md, "Airbase
/// owner and stock").
fn unlimited(seen: &Stock, item: &Item, farp: bool) -> bool {
    match item {
        Item::Liquid(_) => seen.get(item) == Some(UNLIMITED_LIQUID),
        Item::Weapon(_) => !farp && seen.weapon.is_empty(),
        Item::Aircraft(_) => false,
    }
}

/// Whether the static's further keys name the `Heliports` category: its
/// spawn makes an airbase of its name (spec/world.md, "Heliport groups").
fn is_heliport(store: &Store, id: EntityId) -> bool {
    store.unit(id).is_some_and(
        |u| matches!(lv::get(&u.extra, "category"), Some(Lv::String(c)) if c == b"Heliports"),
    )
}

/// Whether `airbase` is the platform name of a static of this campaign the
/// store no longer holds: removed, its rows kept until the purge, or
/// purged. It holds for any such static; only a FARP has an airbase of its
/// name, which still samples after `RemoveEntity` until DCS takes the
/// destroy (spec/world.md, "Kinds").
fn removed_farp(store: &Store, airbase: &str) -> bool {
    ids::parse(airbase).is_some_and(|n| {
        // A heliport group's further name stands for its static
        // (spec/world.md, "Heliport groups").
        let entity = match store.group(n.entity) {
            Some(_) => n.entity,
            None => store.further_owner(n.entity).unwrap_or(n.entity),
        };
        n.kind == NameKind::Static
            && ids::of_campaign(&n, store.campaign())
            && store.group(entity).is_none_or(|g| g.removed)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every result code against the table of spec/errors.md, "Command
    /// outcomes".
    #[test]
    fn result_codes_map_to_the_outcomes_of_the_spec() {
        let set_state = opcode::GROUP_SPAWN;
        let query = opcode::CAPTURE;
        for (code, want) in [
            (rc::APPLIED, Outcome::Applied),
            (rc::AT_REVISION, Outcome::Applied),
            (rc::DUPLICATE, Outcome::Unknown),
            (rc::STALE_EPOCH, Outcome::Rejected),
            (rc::NO_CAMPAIGN, Outcome::Rejected),
            (rc::NOT_BOUND, Outcome::Refused),
            (rc::BAD_PAYLOAD, Outcome::Rejected),
            (rc::UNKNOWN_OPCODE, Outcome::Rejected),
            (rc::RAW_LUA_OFF, Outcome::Rejected),
            (rc::DCS_REFUSED, Outcome::Refused),
            (rc::LUA_ERROR, Outcome::Refused),
            (rc::WRONG_CAMPAIGN, Outcome::Rejected),
            (rc::WRONG_GENERATION, Outcome::Rejected),
            (rc::NOT_READY, Outcome::Rejected),
        ] {
            assert_eq!(classify(code as u16, set_state), want, "code {code}");
            assert_eq!(classify(code as u16, query), want, "code {code}");
        }
        assert_eq!(classify(rc::TOO_LARGE as u16, set_state), Outcome::Applied);
        assert_eq!(classify(rc::TOO_LARGE as u16, query), Outcome::Refused);
        assert_eq!(
            nanoprobe_transport::layout::result::ALL.len(),
            15,
            "a code without a row here"
        );
    }

    #[test]
    fn further_keys_join_a_table_and_never_replace_the_platform_s() {
        let base = lv::obj(vec![("name", lv::s("np.blp2")), ("type", lv::s("M-113"))]);
        let extra = lv::obj(vec![
            ("name", lv::s("mine")),
            ("livery_id", lv::s("desert")),
        ]);
        let t = with_extra(base.clone(), &extra);
        assert_eq!(lv::str_at(&t, "name").as_deref(), Some("np.blp2"));
        assert_eq!(lv::str_at(&t, "livery_id").as_deref(), Some("desert"));
        assert_eq!(with_extra(base.clone(), &Lv::Nil), base);
        assert_eq!(with_extra(base.clone(), &Lv::Number(1.0)), base);
    }

    fn farp_store(extra: Lv, further: usize) -> (Store, EntityId) {
        use crate::store::{Authority, NewFurther, NewGroup, NewUnit, Point, UnitState};
        let at = |x: f64| Point {
            x,
            y: 0.0,
            z: x * 2.0,
        };
        let mut store = Store::new(CampaignId(1), 10);
        let mut first = NewUnit::new(
            "FARP",
            UnitState {
                at: at(1.0),
                heading: 0.5,
                ..UnitState::default()
            },
        );
        first.extra = extra;
        let spec = NewGroup {
            theater: "Caucasus".into(),
            country: 2,
            category: 3,
            coalition: 2,
            units: vec![first],
            authority: Authority::Sim,
            label: String::new(),
            extra: Lv::Nil,
        };
        let more = (0..further)
            .map(|i| NewFurther {
                type_name: "Invisible FARP".into(),
                at: at(10.0 + i as f64),
                heading: 1.0 + i as f64,
                extra: lv::obj(vec![
                    ("category", lv::s("Heliports")),
                    ("dead", Lv::Bool(true)),
                ]),
            })
            .collect();
        let id = store.create_static_group(spec, more).expect("group");
        (store, id)
    }

    fn table_for(store: &Store, id: EntityId, dead: bool) -> Lv {
        let g = store.group(id).expect("g");
        let u = store.unit(g.members[0]).expect("u");
        static_spawn_table(CampaignId(1), g, u, dead)
    }

    #[test]
    fn a_non_heliport_static_spawns_as_its_own_unit_table() {
        let extra = lv::obj(vec![
            ("category", lv::s("Fortifications")),
            ("dynamicSpawn", Lv::Bool(true)),
        ]);
        let (store, id) = farp_store(extra, 0);
        let t = table_for(&store, id, false);
        let name = ids::name(NameKind::Static, CampaignId(1), id);
        assert_eq!(lv::str_at(&t, "name"), Some(name));
        assert_eq!(lv::str_at(&t, "type").as_deref(), Some("FARP"));
        assert_eq!(lv::num_at(&t, "x"), Some(1.0));
        assert_eq!(lv::num_at(&t, "y"), Some(2.0));
        assert_eq!(lv::num_at(&t, "heading"), Some(0.5));
        assert_eq!(
            lv::str_at(&t, "category").as_deref(),
            Some("Fortifications")
        );
        assert_eq!(lv::get(&t, "dynamicSpawn"), Some(&Lv::Bool(true)));
        assert!(lv::get(&t, "units").is_none(), "not a group table");
        assert!(lv::get(&t, "dead").is_none());
        let ruin = table_for(&store, id, true);
        assert_eq!(lv::get(&ruin, "dead"), Some(&Lv::Bool(true)));
        // No extra at all is the plain table too.
        let (store, id) = farp_store(Lv::Nil, 0);
        assert!(lv::get(&table_for(&store, id, false), "units").is_none());
    }

    #[test]
    fn a_single_heliport_spawns_as_a_one_unit_group_table() {
        let extra = lv::obj(vec![
            ("category", lv::s("Heliports")),
            ("heliport_frequency", lv::s("127.5")),
            ("dynamicSpawn", Lv::Bool(true)),
            ("dynamicCargo", Lv::Bool(false)),
        ]);
        let (store, id) = farp_store(extra, 0);
        let t = table_for(&store, id, false);
        let c = CampaignId(1);
        assert_eq!(
            lv::str_at(&t, "name"),
            Some(ids::name(NameKind::Group, c, id))
        );
        assert_eq!(lv::get(&t, "dynamicSpawn"), Some(&Lv::Bool(true)));
        assert_eq!(lv::get(&t, "dynamicCargo"), Some(&Lv::Bool(false)));
        assert!(lv::get(&t, "allowHotStart").is_none());
        assert!(lv::get(&t, "type").is_none(), "the type is the unit's");
        let units = lv::items(lv::get(&t, "units").expect("units"));
        assert_eq!(units.len(), 1);
        let u = units[0];
        assert_eq!(
            lv::str_at(u, "name"),
            Some(ids::name(NameKind::Static, c, id))
        );
        assert_eq!(lv::str_at(u, "type").as_deref(), Some("FARP"));
        assert_eq!(lv::num_at(u, "x"), Some(1.0));
        assert_eq!(
            lv::str_at(u, "heliport_frequency").as_deref(),
            Some("127.5")
        );
        // A single heliport's ruin is its plain table, for addStaticObject.
        let ruin = table_for(&store, id, true);
        assert_eq!(lv::get(&ruin, "dead"), Some(&Lv::Bool(true)));
        assert!(lv::get(&ruin, "units").is_none());
        assert_eq!(lv::str_at(&ruin, "type").as_deref(), Some("FARP"));
    }

    #[test]
    fn a_further_name_of_a_live_group_is_not_a_removed_farp() {
        let extra = lv::obj(vec![("category", lv::s("Heliports"))]);
        let (mut store, id) = farp_store(extra, 2);
        let c = store.campaign();
        let further = store.group(id).expect("g").further[1].id;
        assert!(!removed_farp(&store, &ids::name(NameKind::Static, c, id)));
        assert!(!removed_farp(
            &store,
            &ids::name(NameKind::Static, c, further)
        ));
        // A name past every ID the store gave is no entity it holds.
        assert!(removed_farp(
            &store,
            &ids::name(NameKind::Static, c, EntityId(further.0 + 1))
        ));
        // Once the group is removed, its first and further names both read
        // as a FARP the store no longer holds.
        store.remove_entity(id).expect("removed");
        assert!(removed_farp(&store, &ids::name(NameKind::Static, c, id)));
        assert!(removed_farp(
            &store,
            &ids::name(NameKind::Static, c, further)
        ));
    }

    #[test]
    fn a_heliport_groups_spawn_table_names_the_group_and_every_unit_in_order() {
        let extra = lv::obj(vec![
            ("category", lv::s("Heliports")),
            ("dynamicSpawn", Lv::Bool(true)),
            ("hidden", Lv::Bool(false)),
        ]);
        let (store, id) = farp_store(extra, 2);
        let t = table_for(&store, id, false);
        let c = CampaignId(1);
        assert_eq!(
            lv::str_at(&t, "name"),
            Some(ids::name(NameKind::Group, c, id))
        );
        // The copied keys are in the group table, only the ones set.
        assert_eq!(lv::get(&t, "dynamicSpawn"), Some(&Lv::Bool(true)));
        assert_eq!(lv::get(&t, "hidden"), Some(&Lv::Bool(false)));
        assert!(lv::get(&t, "allowHotStart").is_none());
        assert!(lv::get(&t, "dynamicCargo").is_none());
        assert!(lv::get(&t, "dead").is_none());
        let g = store.group(id).expect("g");
        let units = lv::items(lv::get(&t, "units").expect("units"));
        assert_eq!(units.len(), 3);
        assert_eq!(
            lv::str_at(units[0], "name"),
            Some(ids::name(NameKind::Static, c, id))
        );
        assert_eq!(lv::str_at(units[0], "type").as_deref(), Some("FARP"));
        for (i, f) in g.further.iter().enumerate() {
            let u = units[i + 1];
            assert_eq!(
                lv::str_at(u, "name"),
                Some(ids::name(NameKind::Static, c, f.id))
            );
            assert_eq!(lv::str_at(u, "type").as_deref(), Some("Invisible FARP"));
            assert_eq!(lv::num_at(u, "x"), Some(10.0 + i as f64));
            assert_eq!(lv::num_at(u, "y"), Some(2.0 * (10.0 + i as f64)));
            assert_eq!(lv::num_at(u, "heading"), Some(1.0 + i as f64));
            assert_eq!(lv::str_at(u, "category").as_deref(), Some("Heliports"));
            // A live static never spawns destroyed.
            assert!(lv::get(u, "dead").is_none());
        }
    }

    #[test]
    fn a_ruins_group_table_says_dead_on_the_group_and_every_unit() {
        let extra = lv::obj(vec![("category", lv::s("Heliports"))]);
        let (store, id) = farp_store(extra, 2);
        let t = table_for(&store, id, true);
        assert_eq!(lv::get(&t, "dead"), Some(&Lv::Bool(true)));
        let units = lv::items(lv::get(&t, "units").expect("units"));
        assert_eq!(units.len(), 3);
        for u in units {
            assert_eq!(lv::get(u, "dead"), Some(&Lv::Bool(true)));
        }
    }

    #[test]
    fn an_object_of_a_further_units_name_is_not_an_orphan() {
        use crate::sim::wire::object_kind;
        let (mut store, id) = farp_store(Lv::Nil, 2);
        let c = CampaignId(1);
        let object = |name: String, object: u64| Object {
            object,
            kind: object_kind::STATIC,
            name,
            ..Object::default()
        };
        let mut rec = Reconciler::new(Config::default(), &store);
        let further = store.group(id).expect("g").further.clone();
        for (i, f) in further.iter().enumerate() {
            let o = object(ids::name(NameKind::Static, c, f.id), 90 + i as u64);
            assert!(!rec.orphan_seen(&store, &o), "further unit {i}");
        }
        assert!(rec.orphans.is_empty(), "no drift destroy is kept");
        // A static the store purged is one.
        let gone = store.create_static(plain_static()).expect("static");
        store.remove_entity(gone).expect("remove");
        assert!(store.purge(gone).is_some());
        let o = object(ids::name(NameKind::Static, c, gone), 99);
        assert!(rec.orphan_seen(&store, &o));
        assert_eq!(rec.orphans.len(), 1);
        assert!(rec.orphans.contains_key(&gone));
    }

    #[test]
    fn an_object_of_a_further_units_name_resolves_to_its_static() {
        use crate::sim::wire::object_kind;
        let (mut store, id) = farp_store(Lv::Nil, 2);
        let c = CampaignId(1);
        let object = |name: String, object: u64| Object {
            object,
            kind: object_kind::STATIC,
            name,
            ..Object::default()
        };
        let mut rec = Reconciler::new(Config::default(), &store);
        rec.stamp = (1, 1, c.0);
        let member = store.group(id).expect("g").members[0];
        let own = object(ids::name(NameKind::Static, c, member), 50);
        rec.object(&mut store, &own);
        assert_eq!(store.unit(member).expect("u").object, 50);
        let further = store.group(id).expect("g").further.clone();
        let o = object(ids::name(NameKind::Static, c, further[0].id), 77);
        let row = rec.resolve_object(&store, &o).expect("resolves");
        assert_eq!((row.unit, row.group), (member, id), "the owner static");
        rec.object(&mut store, &o);
        let u = store.unit(member).expect("u");
        assert!(
            !u.dead && !u.missing && !u.removed,
            "the static stays bound"
        );
        assert_eq!(rec.binding.get(&77).map(|b| b.unit), Some(member));
        assert!(rec.orphans.is_empty(), "no orphan destroy");
        assert!(rec.unresolved.is_empty(), "nothing waits to resolve");
        assert!(store.group(id).is_some() && store.group(id).expect("g").further == further);
    }

    fn plain_static() -> crate::store::NewGroup {
        use crate::store::{Authority, NewGroup, NewUnit, UnitState};
        NewGroup {
            theater: "Caucasus".into(),
            country: 2,
            category: 0,
            coalition: 2,
            units: vec![NewUnit::new("Tent", UnitState::default())],
            authority: Authority::Sim,
            label: String::new(),
            extra: Lv::Nil,
        }
    }
}
