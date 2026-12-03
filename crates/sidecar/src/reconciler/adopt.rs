//! Adoption of unmanaged units (spec/world.md, "Managed and unmanaged"; spec/commands.md,
//! "Layout: BIND").
//!
//! The sidecar gives a unit a player occupies, and its DCS group, `EntityId`s
//! and writes them to the agent in `BIND` commands. The unit is then
//! subscribed by `EntityId` and a `GROUP` scope names its group. The store
//! holds the unit and group with no spec, in state `adopted`
//! (`store/adopted.rs`): observed and reported, never reconciled, ordered or
//! destroyed. An effect may name them, which [`Reconciler::is_bound`]
//! answers.
//!
//! The adoption belongs to the agent boot, mission generation and campaign
//! it was made in, as the binding does. The agent's `OBJECT` record carries
//! the `EntityId` its binding holds: a row the agent no longer binds is bound
//! again, which covers a `HELLO` that dropped the agent's binding. After a
//! sidecar restart the same record gives back the IDs, which the store then
//! never hands out again.

use std::collections::{BTreeSet, HashMap};

use nanoprobe_transport::records::Bind;

use super::{Binding, Reconciler};
use crate::ids::EntityId;
use crate::players::Unmanaged;
use crate::players::attribution::Row;
use crate::sim::SimAdapter;
use crate::sim::wire::{Body, Object, gone_reason, object_kind};
use crate::store::{AdoptedUnit, Ended, LeftAs, Store};

/// The most ended adoptions [`Adopted`] keeps for late events.
const ENDED_KEPT: usize = 4096;

/// What the reconciler holds of the units it adopted.
#[derive(Debug, Default)]
pub(super) struct Adopted {
    /// The agent boot, mission generation and campaign of the rows.
    scope: Option<(u64, u32, u64)>,
    /// The adopted units, by DCS object ID.
    rows: HashMap<u64, Binding>,
    /// Units whose adoption ended in this scope, by DCS object ID: an event
    /// read in the same step as the `OBJECT_GONE`, such as the player's
    /// leave, still names its unit. At most [`ENDED_KEPT`].
    ended: HashMap<u64, Binding>,
    /// The adopted DCS groups.
    groups: HashMap<u64, EntityId>,
    /// Objects whose binding the agent lacks.
    rebind: BTreeSet<u64>,
    /// The enumeration that last carried an adopted object the agent did not
    /// bind. A record the agent wrote before it took the `BIND` says the
    /// same, so a second enumeration has to agree before the row is bound
    /// again.
    unbound_in: HashMap<u64, u64>,
}

fn scope_of(store: &Store) -> Option<(u64, u32, u64)> {
    store
        .loaded()
        .map(|l| (l.agent_boot, l.mission_gen, store.campaign().0))
}

impl Adopted {
    /// Drop every row when the agent boot, generation or campaign changed,
    /// end the store's adoptions of another agent boot or generation, and
    /// remove the marks, drawings and menu items pinned to an adopted group:
    /// the group is not bound again in the new scope.
    fn refresh(&mut self, store: &mut Store) {
        let now = scope_of(store);
        if self.scope != now {
            let ended = store.end_adoptions_outside(now.map(|(b, g, _)| (b, g)));
            if !ended.is_empty() {
                store.remove_markers_of_groups(&ended);
            }
            let mut gone: Vec<EntityId> = self.rows.values().map(|b| b.group).collect();
            gone.extend(self.groups.values().copied());
            gone.retain(|g| g.0 != 0);
            if !gone.is_empty() {
                store.remove_markers_of_groups(&gone);
            }
            self.rows.clear();
            self.ended.clear();
            self.groups.clear();
            self.rebind.clear();
            self.unbound_in.clear();
            self.scope = now;
        }
    }
}

impl Reconciler {
    /// Give an unmanaged unit and its group `EntityId`s, and bind them in
    /// the agent: a `BIND` for the unit and one for its group. The same
    /// unit gives the same IDs. `None` when no mission is
    /// loaded, the store has no more IDs or the write failed.
    pub fn adopt(
        &mut self,
        store: &mut Store,
        sim: &mut dyn SimAdapter,
        u: &Unmanaged,
    ) -> Option<(u64, u64)> {
        self.adopted.refresh(store);
        // A player's unit in a mission that is not the campaign's is not
        // adopted: nothing there is play.
        if !store.mission_runs() {
            return None;
        }
        scope_of(store)?;
        if let Some(b) = self.adopted.rows.get(&u.object) {
            return Some((b.unit.0, b.group.0));
        }
        let unit = if u.entity != 0 {
            store.reserve_id(EntityId(u.entity));
            EntityId(u.entity)
        } else {
            store.adopt_id().ok()?
        };
        let known_group = self.adopted.groups.get(&u.group).copied();
        // A unit with no DCS group still gets a group of its own in the
        // store, which no `BIND` names (UNVERIFIED that DCS makes one).
        let group = match (u.group, known_group) {
            (0, _) => store.adopt_id().ok()?,
            (_, Some(g)) => g,
            (_, None) if u.group_entity != 0 => {
                store.reserve_id(EntityId(u.group_entity));
                EntityId(u.group_entity)
            }
            _ => store.adopt_id().ok()?,
        };
        // An ID the agent's binding already holds needs no write.
        let units = Bind {
            kind: object_kind::UNIT,
            entity: vec![unit.0],
            object: vec![u.object],
        };
        if u.entity == 0 && !self.send(store, sim, EntityId(0), 0, Body::Bind(units)) {
            return None;
        }
        // The agent binds the rows its table holds for the group: a group
        // gets a write for each unit adopted in it.
        if u.group != 0 {
            let groups = Bind {
                kind: object_kind::GROUP,
                entity: vec![group.0],
                object: vec![u.group],
            };
            if u.group_entity == 0 && !self.send(store, sim, EntityId(0), 0, Body::Bind(groups)) {
                return None;
            }
            self.adopted.groups.insert(u.group, group);
        }
        self.adopted.rows.insert(
            u.object,
            Binding {
                unit,
                group,
                dcs_group: u.group,
            },
        );
        self.adopt_in_store(store, unit, group, u.object, &u.row);
        Some((unit.0, group.0))
    }

    /// Write an adoption into the store. A failure, such as an ID the store
    /// holds as a managed entity, is counted: the binding still serves
    /// effects.
    fn adopt_in_store(
        &mut self,
        store: &mut Store,
        unit: EntityId,
        group: EntityId,
        object: u64,
        row: &Row,
    ) {
        let a = AdoptedUnit {
            unit,
            group,
            object,
            type_name: row.type_name.clone(),
            name: row.name.clone(),
            group_name: row.group_name.clone(),
            coalition: row.coalition,
            country: row.country,
            category: row.category,
            life0: row.life0,
        };
        if store.adopt(&a).is_err() {
            self.counters.adopt_refused += 1;
        }
    }

    /// The adopted unit's `EntityId` of a DCS object, while it is adopted.
    pub(super) fn adopted_unit(&self, object: u64) -> Option<EntityId> {
        self.adopted.rows.get(&object).map(|b| b.unit)
    }

    /// The DCS group ID of an adopted group, and the DCS object ID of an
    /// adopted unit, while they are adopted: what an attack order on them
    /// names.
    pub(super) fn adopted_target(&self, id: EntityId) -> Option<(bool, u64)> {
        if let Some((o, _)) = self.adopted.rows.iter().find(|(_, b)| b.unit == id) {
            return Some((false, *o));
        }
        self.adopted
            .groups
            .iter()
            .find(|(dcs, g)| **g == id && **dcs != 0)
            .filter(|_| self.adopted.rows.values().any(|b| b.group == id))
            .map(|(dcs, _)| (true, *dcs))
    }

    /// The unit and group `EntityId`s of a DCS object: the managed binding,
    /// else the adoption.
    pub fn entity_of(&self, store: &Store, object: u64) -> Option<(u64, u64)> {
        if let Some(b) = self.binding.get(&object) {
            return Some((b.unit.0, b.group.0));
        }
        if self.adopted.scope != scope_of(store) {
            return None;
        }
        self.adopted
            .rows
            .get(&object)
            .or_else(|| self.adopted.ended.get(&object))
            .map(|b| (b.unit.0, b.group.0))
    }

    /// Whether the object is an adopted unit's.
    pub(super) fn adopted_object(&self, object: u64) -> bool {
        self.adopted.rows.contains_key(&object)
    }

    /// Whether the entity is an adopted unit or group of the loaded mission:
    /// rows of an earlier scope, which the next step drops, count for none.
    pub fn is_adopted(&self, store: &Store, id: EntityId) -> bool {
        id.0 != 0
            && self.adopted.scope.is_some()
            && self.adopted.scope == scope_of(store)
            && self
                .adopted
                .rows
                .values()
                .any(|b| b.unit == id || b.group == id)
    }

    /// The adopted units, by DCS object ID.
    pub fn adopted(&self) -> &HashMap<u64, Binding> {
        &self.adopted.rows
    }

    /// Leave the adoption of a step's old scope.
    pub(super) fn adopt_refresh(&mut self, store: &mut Store) {
        self.adopted.refresh(store);
    }

    /// An `OBJECT` record: an adopted row that two enumerations found
    /// unbound by the agent, or bound to another entity, is bound again. A unit the agent binds to an
    /// entity that the store does not hold and that has no platform name was
    /// adopted by an earlier sidecar: the adoption is read back.
    pub(super) fn adopt_object(&mut self, store: &mut Store, o: &Object) {
        self.adopted.refresh(store);
        if let Some(b) = self.adopted.rows.get(&o.object) {
            if o.entity == b.unit.0 {
                self.adopted.unbound_in.remove(&o.object);
            } else if o.enumeration != 0 {
                let first = self.adopted.unbound_in.insert(o.object, o.enumeration);
                if first.is_some_and(|e| e != o.enumeration) {
                    self.adopted.rebind.insert(o.object);
                    self.adopted.unbound_in.remove(&o.object);
                }
            }
            return;
        }
        // The store holds the adoption as journalled, or, with the store
        // off, nothing of it.
        if o.entity != 0
            && o.kind == object_kind::UNIT
            && crate::ids::parse(&o.name).is_none()
            && (store.unit(EntityId(o.entity)).is_none() || store.is_adopted(EntityId(o.entity)))
            && scope_of(store).is_some()
        {
            store.reserve_id(EntityId(o.entity));
            let group = if o.group_entity != 0 {
                store.reserve_id(EntityId(o.group_entity));
                self.adopted
                    .groups
                    .insert(o.group, EntityId(o.group_entity));
                EntityId(o.group_entity)
            } else {
                // The agent binds the unit and not its group: the group's
                // `BIND` was never written (it failed), or the unit has no
                // DCS group. Keep the group the store holds the unit in,
                // else take the adopted group of the DCS group, else a new
                // one.
                let kept = store
                    .unit(EntityId(o.entity))
                    .map(|u| u.group)
                    .filter(|g| g.0 != 0);
                let known = self.adopted.groups.get(&o.group).copied();
                let Some(group) = kept
                    .or(known.filter(|_| o.group != 0))
                    .or_else(|| store.adopt_id().ok())
                else {
                    return;
                };
                if o.group != 0 {
                    self.adopted.groups.insert(o.group, group);
                    // Write the group's `BIND` with the next plan.
                    self.adopted.rebind.insert(o.object);
                }
                group
            };
            self.adopted.rows.insert(
                o.object,
                Binding {
                    unit: EntityId(o.entity),
                    group,
                    dcs_group: o.group,
                },
            );
            self.adopt_in_store(store, EntityId(o.entity), group, o.object, &Row::of(o));
        }
    }

    /// A `SEEN` record: the rows it names are unchanged since their last
    /// `OBJECT`, so one that record found unbound is still unbound.
    pub(super) fn adopt_seen(&mut self, s: &nanoprobe_transport::records::Seen) {
        for id in &s.objects {
            if let Some(e) = self.adopted.unbound_in.get(id).copied()
                && e != s.enumeration
                && self.adopted.rows.contains_key(id)
            {
                self.adopted.rebind.insert(*id);
                self.adopted.unbound_in.remove(id);
            }
        }
    }

    /// After an enumeration of whole `OBJECT` records: remove the markers of
    /// a group that is neither managed nor adopted. A rebuilt reconciler (a
    /// sidecar restart, a campaign made active again) holds no adoption that
    /// ended while it was away, and the records just read back every one
    /// that survived.
    pub(super) fn adopt_orphans(&mut self, store: &mut Store) {
        if self.adopted.scope != scope_of(store) || self.adopted.scope.is_none() {
            return;
        }
        // A unit the store holds as adopted whose `OBJECT` the enumeration
        // did not read back left while no sidecar read the agent
        // (spec/world.md, "Adopted entities", "Restart").
        for (unit, _, object) in store.adopted_units() {
            if !self.adopted.rows.contains_key(&object) {
                store.end_adoption(unit, Ended::Left(LeftAs::Missing));
            }
        }
        let mut keep: Vec<EntityId> = self.adopted.groups.values().copied().collect();
        keep.extend(self.adopted.rows.values().map(|b| b.group));
        store.remove_unbound_group_markers(&keep);
    }

    /// An `OBJECT_GONE` record: the row is no longer adopted, and the
    /// store ends its adoption by the record's reason. `entity` is the unit
    /// the record's binding names, for a row this reconciler did not hold.
    pub(super) fn adopt_gone(&mut self, store: &mut Store, object: u64, entity: u64, reason: u32) {
        let row = self.adopted.rows.remove(&object);
        self.adopted.rebind.remove(&object);
        self.adopted.unbound_in.remove(&object);
        if let Some(b) = row {
            if self.adopted.ended.len() >= ENDED_KEPT {
                self.adopted.ended.clear();
            }
            self.adopted.ended.insert(object, b);
        }
        let unit = row.map_or(EntityId(entity), |b| b.unit);
        let how = match reason {
            gone_reason::DEAD => Ended::Dead,
            gone_reason::MISSING => Ended::Left(LeftAs::Missing),
            _ => Ended::Left(LeftAs::Removed),
        };
        if unit.0 != 0 && store.is_adopted(unit) {
            store.end_adoption(unit, how);
        }
    }

    /// Write the `BIND`s of rows the agent lost. Returns false when a write
    /// failed.
    pub(super) fn adopt_plan(&mut self, store: &mut Store, sim: &mut dyn SimAdapter) -> bool {
        if self.adopted.rebind.is_empty() {
            return true;
        }
        let wanted: Vec<u64> = std::mem::take(&mut self.adopted.rebind)
            .into_iter()
            .filter(|o| self.adopted.rows.contains_key(o))
            .collect();
        if wanted.is_empty() {
            return true;
        }
        let rows: Vec<(u64, Binding)> = wanted.iter().map(|o| (*o, self.adopted.rows[o])).collect();
        let units = Bind {
            kind: object_kind::UNIT,
            entity: rows.iter().map(|(_, b)| b.unit.0).collect(),
            object: rows.iter().map(|(o, _)| *o).collect(),
        };
        let mut seen = BTreeSet::new();
        let groups: Vec<(u64, u64)> = rows
            .iter()
            .filter(|(_, b)| b.dcs_group != 0 && seen.insert(b.dcs_group))
            .map(|(_, b)| (b.group.0, b.dcs_group))
            .collect();
        let ok = self.send(store, sim, EntityId(0), 0, Body::Bind(units))
            && (groups.is_empty()
                || self.send(
                    store,
                    sim,
                    EntityId(0),
                    0,
                    Body::Bind(Bind {
                        kind: object_kind::GROUP,
                        entity: groups.iter().map(|g| g.0).collect(),
                        object: groups.iter().map(|g| g.1).collect(),
                    }),
                ));
        if !ok {
            self.adopted.rebind.extend(wanted);
        }
        ok
    }
}
