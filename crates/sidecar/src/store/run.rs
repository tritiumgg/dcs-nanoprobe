//! Whether the mission DCS runs is the campaign's: the accounting of loads
//! and generations (spec/persistence.md, "The load at every DCS start" and
//! "No work outside the campaign's mission"). The records are the store's;
//! the driver sets the campaign's file name and asks the questions here.

use super::{LoadOutcome, LoadRecord, Store};

/// The start of the cause of a load DCS did not take (refused or rejected).
/// A generation can never be the one such a load began.
pub const NOT_TAKEN: &str = "not taken: ";

impl LoadRecord {
    /// Whether DCS may have started this load: it was sent, and no answer
    /// said it was not taken.
    pub fn could_begin(&self) -> bool {
        self.sent_gen.is_some()
            && !matches!(&self.outcome, Some(LoadOutcome::Failed(c)) if c.starts_with(NOT_TAKEN))
    }

    /// Whether the load was sent, its generation has not begun, and nothing
    /// has failed it: in flight, or applied with its generation to come.
    pub fn awaits_generation(&self) -> bool {
        self.sent_gen.is_some()
            && self.began_gen.is_none()
            && matches!(self.outcome, None | Some(LoadOutcome::Applied))
    }

    /// The cause when the load failed and no generation of it began.
    pub fn failure(&self) -> Option<&str> {
        match &self.outcome {
            Some(LoadOutcome::Failed(c)) if self.began_gen.is_none() => Some(c),
            _ => None,
        }
    }
}

/// What the accounting made of a generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Accounted {
    /// The generation is the campaign's mission. Always true for a store that
    /// does not track the mission.
    pub campaign: bool,
    /// A load the sidecar sent began it.
    pub by_load: bool,
}

impl Store {
    /// Track the campaign's mission by its file name; `None` for a backend
    /// that loads its missions itself, where every generation counts.
    pub fn set_campaign_file(&mut self, file: Option<String>) {
        self.campaign_file = file;
    }

    /// Whether the sidecar tells the campaign's mission from another.
    pub fn tracks_mission(&self) -> bool {
        self.campaign_file.is_some()
    }

    /// A load of the campaign's mission was sent in the agent boot DCS runs
    /// now and its generation has not begun: in flight, or applied.
    pub fn awaiting_generation(&self) -> bool {
        let boot = self.loaded.as_ref().map(|l| l.agent_boot);
        self.loads
            .last()
            .is_some_and(|l| l.awaits_generation() && boot.is_none_or(|b| b == l.agent_boot))
    }

    /// `load_owed`: a load is owed (waiting under `copy_held` included), in
    /// flight, or applied with its generation not begun.
    pub fn load_pending(&self) -> bool {
        self.owed_load.is_some() || self.awaiting_generation()
    }

    /// The cause of `load_failed`: the newest load failed and no generation
    /// of it began.
    pub fn load_failure(&self) -> Option<&str> {
        self.loads.last().and_then(LoadRecord::failure)
    }

    /// Whether the generation DCS runs is the campaign's mission and no load
    /// is pending: the reconciler works only then.
    pub fn mission_runs(&self) -> bool {
        if self.campaign_file.is_none() {
            return true;
        }
        self.loaded.as_ref().is_some_and(|l| {
            self.is_campaign_generation(l.agent_boot, l.mission_gen) && !self.load_pending()
        })
    }

    /// Note that generation `mission_gen` of `agent_boot` began, so a sent
    /// load whose generation it is (the next in the boot after the one the
    /// load was sent in) has begun it, also one that failed. Returns whether
    /// a load began it; calling again for the same generation changes
    /// nothing.
    pub fn load_began(&mut self, agent_boot: u64, mission_gen: u32) -> bool {
        if self
            .loads
            .iter()
            .any(|l| l.agent_boot == agent_boot && l.began_gen == Some(mission_gen))
        {
            return true;
        }
        let Some(before) = mission_gen.checked_sub(1) else {
            return false;
        };
        let load = self.loads.iter().rposition(|l| {
            l.agent_boot == agent_boot
                && l.sent_gen == Some(before)
                && l.began_gen.is_none()
                && l.could_begin()
        });
        if let Some(i) = load {
            self.loads[i].began_gen = Some(mission_gen);
        }
        load.is_some()
    }

    /// Decide whether generation `mission_gen` of `agent_boot`, which runs
    /// mission file `mission`, is the campaign's mission, and record it: a
    /// sent load began it, or it follows a recorded generation of the same
    /// boot directly. A generation of an unknown mission is not.
    pub fn account_generation(
        &mut self,
        agent_boot: u64,
        mission_gen: u32,
        mission: &str,
    ) -> Accounted {
        let Some(file) = self.campaign_file.clone() else {
            return Accounted {
                campaign: true,
                by_load: false,
            };
        };
        let by_load = self.load_began(agent_boot, mission_gen);
        if mission.is_empty() || mission_gen == 0 {
            return Accounted {
                campaign: false,
                by_load,
            };
        }
        let campaign = mission == file
            && (by_load || self.is_campaign_generation(agent_boot, mission_gen - 1));
        if campaign {
            self.add_generation(agent_boot, mission_gen);
        }
        Accounted { campaign, by_load }
    }
}
