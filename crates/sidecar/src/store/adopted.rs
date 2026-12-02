//! Adopted groups and units: the DCS groups of the units players occupy,
//! held with no spec (spec/world.md, "Adopted entities").
//!
//! An adopted group is a [`Group`] in state [`State::Adopted`] with
//! `adopted_in` set. Its members are the units adopted in it now, and a unit
//! whose adoption ended until another unit is adopted in the group. A unit
//! whose adoption ended has a death fact or a left mark. The group is removed
//! when its last unit's adoption ends, and comes back under its ID when a
//! unit of the same DCS group is adopted again in the same agent boot and
//! mission generation.

use super::{
    Authority, BTreeMap, CapturedMore, Entry, Group, Kind, LeftAs, Lv, RemoveCause, Sampled, State,
    Store, StoreError, Unit, UnitState,
};
use crate::ids::EntityId;

/// A unit the sidecar adopts, as its `OBJECT` record gave it.
#[derive(Clone, Debug, PartialEq)]
pub struct AdoptedUnit {
    /// The unit's `EntityId`.
    pub unit: EntityId,
    /// Its group's `EntityId`.
    pub group: EntityId,
    /// The DCS object ID.
    pub object: u64,
    /// The DCS type name.
    pub type_name: String,
    /// The unit's DCS name.
    pub name: String,
    /// The group's DCS name.
    pub group_name: String,
    /// DCS coalition number.
    pub coalition: u32,
    /// DCS country number.
    pub country: u32,
    /// The unit's DCS category, which is the group's.
    pub category: u32,
    /// `getLife0()`, 0 when not read.
    pub life0: f32,
}

/// How a unit's adoption ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// An `OBJECT_GONE` with reason `DEAD`.
    Dead,
    /// DCS no longer holds it, as `MISSING` or `REMOVED`.
    Left(LeftAs),
}

impl Unit {
    /// Its adoption, or its life as a managed member, has ended: a death
    /// fact or a left mark.
    fn ended(&self) -> bool {
        self.dead || self.missing || self.removed
    }
}

impl Store {
    /// Write a unit the sidecar adopted, and its group: a new group, or one
    /// the store holds adopted, removed or not. A unit the store already
    /// holds in that group, as after a sidecar restart, changes nothing. An
    /// adoption into a group prunes the units of it whose adoption ended.
    /// Fails when no mission is loaded, or when an ID names a managed
    /// entity or a unit of another group.
    pub fn adopt(&mut self, a: &AdoptedUnit) -> Result<(), StoreError> {
        let Some(l) = self.loaded.clone() else {
            return Err(StoreError::NoSuchEntity(a.unit));
        };
        let scope = (l.agent_boot, l.mission_gen);
        if let Some(u) = self.units.get(&a.unit) {
            return if u.group == a.group && self.is_adopted(a.group) {
                Ok(())
            } else {
                Err(StoreError::NoSuchEntity(a.unit))
            };
        }
        match self.groups.get(&a.group) {
            Some(g) if g.state != State::Adopted => {
                return Err(StoreError::NoSuchEntity(a.group));
            }
            Some(g) => {
                // Back in the store's view: a new member, and the units
                // whose adoption ended leave the group.
                let ended: Vec<EntityId> = g
                    .members
                    .iter()
                    .copied()
                    .filter(|m| self.units.get(m).is_some_and(Unit::ended))
                    .collect();
                for m in &ended {
                    self.units.remove(m);
                    self.grid.remove(*m);
                }
                self.removed_ids.remove(&a.group);
                let g = self.group_mut(a.group)?;
                g.members.retain(|m| !ended.contains(m));
                g.removed = false;
                g.removed_at_ms = None;
                g.adopted_in = Some(scope);
            }
            None => {
                self.reserve_id(a.group);
                self.groups.insert(
                    a.group,
                    Group {
                        id: a.group,
                        kind: Kind::Group,
                        theater: l.theater.clone(),
                        country: a.country,
                        category: a.category,
                        members: Vec::new(),
                        label: a.group_name.clone(),
                        coalition: a.coalition,
                        extra: Lv::Nil,
                        components: BTreeMap::new(),
                        spec_rev: 0,
                        observed_coalition: Some(a.coalition),
                        removed: false,
                        removed_at_ms: None,
                        expired: false,
                        dead_at_ms: None,
                        options: BTreeMap::new(),
                        order: None,
                        order_rev: 0,
                        progress: 0,
                        last_lead: None,
                        state: State::Adopted,
                        authority: Authority::Sim,
                        on_lost: None,
                        error: None,
                        captured: false,
                        spawned_in: None,
                        spawned_rev: 0,
                        destroy_failures: 0,
                        unknown_spawn_in: None,
                        order_sent_in: None,
                        ruin_sent_in: None,
                        ruin_in: None,
                        further: Vec::new(),
                        retired: Vec::new(),
                        adopted_in: Some(scope),
                    },
                );
                self.mark(a.group);
            }
        }
        self.reserve_id(a.unit);
        self.units.insert(
            a.unit,
            Unit {
                id: a.unit,
                group: a.group,
                type_name: a.type_name.clone(),
                state: UnitState::default(),
                dead: false,
                missing: false,
                removed: false,
                left_logged: false,
                object: a.object,
                label: a.name.clone(),
                skill: String::new(),
                captured: CapturedMore {
                    life0: f64::from(a.life0),
                    ..CapturedMore::default()
                },
                loadout: None,
                sampled: Sampled::default(),
                extra: Lv::Nil,
            },
        );
        self.group_mut(a.group)?.members.push(a.unit);
        self.journal(Entry::Adopted {
            unit: a.unit,
            group: a.group,
        });
        self.touch(a.group);
        Ok(())
    }

    /// End a unit's adoption: a death fact or a left mark, journalled. When
    /// it was the last unit of its group adopted now, the group's adoption
    /// ends too: it is removed with cause `ADOPTION_ENDED`. Returns whether
    /// the group ended. An adoption that has ended, and a unit that is not
    /// adopted, change nothing.
    pub fn end_adoption(&mut self, unit: EntityId, how: Ended) -> bool {
        let Some(u) = self.units.get_mut(&unit) else {
            return false;
        };
        let gid = u.group;
        if u.ended()
            || !self
                .groups
                .get(&gid)
                .is_some_and(|g| g.state == State::Adopted)
        {
            return false;
        }
        let object = u.object;
        match how {
            Ended::Dead => u.dead = true,
            Ended::Left(h) => {
                u.missing = true;
                u.removed = h == LeftAs::Removed;
                // Journalled below: a new generation keeps the mark.
                u.left_logged = true;
            }
        }
        self.grid.remove(unit);
        self.journal(match how {
            Ended::Dead => Entry::Death { unit },
            Ended::Left(h) => Entry::Left {
                unit,
                object,
                how: h,
            },
        });
        self.touch(unit);
        let last = !self.groups[&gid]
            .members
            .iter()
            .any(|m| self.units.get(m).is_some_and(|u| !u.ended()));
        if last {
            let now = self.clock_ms();
            if let Ok(g) = self.group_mut(gid) {
                g.removed = true;
                g.removed_at_ms = Some(now);
            }
            self.removed_ids.insert(gid);
            self.journal(Entry::Removed {
                entity: gid,
                cause: RemoveCause::AdoptionEnded,
            });
            self.touch(gid);
        }
        last
    }

    /// End every adoption of an agent boot or mission generation other than
    /// `now`, the loaded one: `UNIT_LEFT_REMOVED` for a new generation of
    /// the same agent boot, `UNIT_LEFT_MISSING` otherwise (spec/world.md,
    /// "Adopted entities", "End"). `None` ends every adoption. Returns the
    /// groups that ended.
    pub fn end_adoptions_outside(&mut self, now: Option<(u64, u32)>) -> Vec<EntityId> {
        let stale: Vec<(EntityId, LeftAs)> = self
            .groups
            .values()
            .filter(|g| g.state == State::Adopted && !g.removed && g.adopted_in != now)
            .map(|g| {
                let same_boot =
                    matches!((g.adopted_in, now), (Some((a, _)), Some((b, _))) if a == b);
                (
                    g.id,
                    if same_boot {
                        LeftAs::Removed
                    } else {
                        LeftAs::Missing
                    },
                )
            })
            .collect();
        let mut ended = Vec::new();
        for (gid, how) in stale {
            let members = self.groups[&gid].members.clone();
            for m in members {
                if self.end_adoption(m, Ended::Left(how)) {
                    ended.push(gid);
                }
            }
            // A group whose units had all ended without removing it, which
            // no path leaves, ends too.
            if !self.groups[&gid].removed {
                let now_ms = self.clock_ms();
                if let Ok(g) = self.group_mut(gid) {
                    g.removed = true;
                    g.removed_at_ms = Some(now_ms);
                }
                self.removed_ids.insert(gid);
                self.journal(Entry::Removed {
                    entity: gid,
                    cause: RemoveCause::AdoptionEnded,
                });
                self.touch(gid);
                ended.push(gid);
            }
        }
        ended
    }

    /// Whether the entity is an adopted group or a unit of one, while the
    /// store holds it, whether its adoption has ended or not.
    pub fn is_adopted(&self, id: EntityId) -> bool {
        let gid = self.units.get(&id).map_or(id, |u| u.group);
        self.groups
            .get(&gid)
            .is_some_and(|g| g.state == State::Adopted)
    }

    /// Whether the entity is an adopted group or unit whose adoption has
    /// not ended.
    pub fn adoption_lasts(&self, id: EntityId) -> bool {
        match self.units.get(&id) {
            Some(u) => !u.ended() && self.is_adopted(u.group) && !self.groups[&u.group].removed,
            None => self
                .groups
                .get(&id)
                .is_some_and(|g| g.state == State::Adopted && !g.removed),
        }
    }

    /// The units whose adoption has not ended: unit, group and DCS object
    /// ID.
    pub fn adopted_units(&self) -> Vec<(EntityId, EntityId, u64)> {
        self.groups
            .values()
            .filter(|g| g.state == State::Adopted && !g.removed)
            .flat_map(|g| g.members.iter())
            .filter_map(|m| self.units.get(m))
            .filter(|u| !u.ended())
            .map(|u| (u.id, u.group, u.object))
            .collect()
    }

    /// Whether a removed adopted group waits for its purge: it may be
    /// adopted again while the agent boot and mission generation it was
    /// adopted in are the loaded ones.
    pub fn purge_waits(&self, id: EntityId) -> bool {
        let scope = self.loaded.as_ref().map(|l| (l.agent_boot, l.mission_gen));
        self.groups
            .get(&id)
            .is_some_and(|g| g.state == State::Adopted && g.adopted_in == scope)
    }
}
