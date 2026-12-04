//! The campaign's mission against the mission DCS runs: the load at every
//! DCS start, what a generation's beginning does, the mission events, and
//! the status (spec/persistence.md, "The load at every DCS start", "No work
//! outside the campaign's mission", "The mission event", "The campaign clock
//! is DCS's"; spec/errors.md, "The campaign's mission"). The accounting of
//! which generation is the campaign's is the store's (`store::run`); the
//! reconciler reports what it saw as notes, which the driver takes here.

use nanoprobe_proto::v1alpha1::{self as pb, ErrorReason, MissionReason, event};
use nanoprobe_sidecar::reconciler::{GenerationNote, MissionNote};
use nanoprobe_sidecar::store::{LoadOutcome, LoadRecord};
use tonic::{Code, Status};

use super::{Inner, precondition, push_once, status, timestamp_ms, wall_ms};

/// Starts that differ by less than this are the same clock: a restart right
/// after the generation began reaches only fractions of a second.
const REWOUND_MS: i64 = 1_000;

impl Inner {
    /// A refusal while a load the sidecar sent awaits its generation (in
    /// flight, or applied with its generation not begun): an activation
    /// would close what the load starts. An owed load not yet sent does not
    /// refuse: the suspend clears it (spec/errors.md).
    pub fn load_awaits_check(&self) -> Result<(), Status> {
        let awaits = self
            .active
            .and_then(|a| self.campaigns.get(&a))
            .is_some_and(|s| s.store.awaiting_generation());
        if awaits {
            return Err(precondition(
                "a mission load the sidecar sent awaits its generation; wait for it".to_owned(),
            ));
        }
        Ok(())
    }

    /// The refusal of `Capture`, `Materialize`, `DoEffect`, `InvokeLua` and
    /// `EvalLua` while the campaign's mission does not run (spec/errors.md,
    /// `MISSION_NOT_LOADED`). Nothing is sent.
    pub fn mission_loaded_check(&self, campaign: u64) -> Result<(), Status> {
        let Some(slot) = self.campaigns.get(&campaign) else {
            return Ok(());
        };
        if slot.store.mission_runs() {
            return Ok(());
        }
        let why = if slot.store.load_pending() {
            "a load of it is owed or has not begun".to_owned()
        } else {
            match slot.store.loaded().map(|l| l.mission.as_str()) {
                Some(m) if !m.is_empty() => format!("DCS runs {m:?}"),
                _ => "DCS runs no mission of the campaign".to_owned(),
            }
        };
        Err(status(
            Code::FailedPrecondition,
            ErrorReason::MissionNotLoaded,
            format!("the campaign's mission does not run: {why}"),
            0,
            "",
        ))
    }

    /// Record that the load of campaign `id` failed to build or be written,
    /// for agent boot `boot`: it is a load the sidecar began, and it is
    /// logged and sets `load_failed` (spec/persistence.md, "The load at every
    /// DCS start").
    fn failed_before_send(&mut self, id: u64, boot: u64, cause: String) {
        eprintln!("campaign {id}: the load at the DCS start failed: {cause}");
        if let Some(s) = self.campaigns.get_mut(&id) {
            s.store.add_load(LoadRecord {
                agent_boot: boot,
                sent_gen: None,
                began_gen: None,
                start_ms: None,
                outcome: Some(LoadOutcome::Failed(cause)),
            });
        }
    }

    /// The first attach to agent boot `boot` of the active campaign `id`
    /// (spec/persistence.md, "The load at every DCS start"): a boot with no
    /// recorded load of the campaign's mission owes one, whatever mission
    /// runs and whether or not players connected. A load owed and never sent
    /// becomes the boot's load. A boot with a recorded load owes none: the
    /// sidecar restarted inside one DCS process.
    fn attached_to(&mut self, id: u64, boot: u64) {
        if self.backend.missions().is_none() {
            return;
        }
        let Some(slot) = self.campaigns.get_mut(&id) else {
            return;
        };
        // A wait for a generation restarts at the sidecar's attach.
        if slot.store.awaiting_generation() {
            self.applied_at = Some(std::time::Instant::now());
        }
        if slot.store.owed_load().is_some_and(|o| o.cmd.is_none()) {
            // Owed and never sent: it is this boot's start load.
            let rebound = slot.store.update_last_load(|l| {
                if l.sent_gen.is_none() {
                    l.agent_boot = boot;
                }
            });
            if !rebound {
                slot.store.add_load(LoadRecord {
                    agent_boot: boot,
                    sent_gen: None,
                    began_gen: None,
                    start_ms: None,
                    outcome: None,
                });
            }
            return;
        }
        if slot.store.loads_of_boot(boot).next().is_some() {
            return;
        }
        if self.mission_file_of(id).is_none() {
            // Opened, owes no load, and `file_rejected` says why.
            return;
        }
        match self.build_play_copy(id, &self.next_of(id)) {
            Err(e) => self.failed_before_send(id, boot, e.message().to_owned()),
            Ok(None) => {}
            Ok(Some(built)) => match self.write_play_copy(id, &built) {
                Err(e) => {
                    // Nothing was written: the last good copy and the clock
                    // are as they were.
                    self.file_error = built.rejected;
                    self.failed_before_send(id, boot, e.message().to_owned());
                }
                Ok(written) => self.owe_play_copy(id, built, written, boot),
            },
        }
    }

    /// An owed load that was never sent, from before the sidecar started,
    /// has lost its build when the bytes waited under `copy_held`: build and
    /// write it again with the start it had, keeping its record. A copy the
    /// owed load names whose bytes are the build's landed, and the load is
    /// sent as stored. A build that fails ends it as a failed load.
    pub(super) fn rebuild_owed_load(&mut self) {
        if !std::mem::take(&mut self.rebuild_owed) {
            return;
        }
        let Some(id) = self.active else {
            return;
        };
        let owed = self
            .campaigns
            .get(&id)
            .and_then(|s| s.store.owed_load())
            .filter(|o| o.cmd.is_none())
            .cloned();
        let Some(owed) = owed else {
            return;
        };
        if self.backend.missions().is_none() {
            return;
        }
        let fail = |this: &mut Inner, cause: String| {
            eprintln!("campaign {id}: the owed load could not be built again: {cause}");
            if let Some(s) = this.campaigns.get_mut(&id) {
                s.store.set_owed_load(None);
                if !s
                    .store
                    .update_last_load(|l| l.outcome = Some(LoadOutcome::Failed(cause.clone())))
                {
                    s.store.add_load(LoadRecord {
                        agent_boot: 0,
                        sent_gen: None,
                        began_gen: None,
                        start_ms: None,
                        outcome: Some(LoadOutcome::Failed(cause.clone())),
                    });
                }
            }
        };
        let mut next = self.next_of(id);
        if owed.start_ms.is_some() {
            next.start_ms = owed.start_ms;
        }
        match self.build_play_copy(id, &next) {
            Err(e) => fail(self, e.message().to_owned()),
            Ok(None) => {}
            Ok(Some(built)) if self.owed_copy_landed(id, &owed, &built.bytes) => {
                if let Some(copy) = built.accepted {
                    self.keep_last_good(id, copy);
                }
                self.file_error = built.rejected;
                self.load_start = Some(built.start_ms);
            }
            Ok(Some(built)) => match self.write_play_copy(id, &built) {
                Err(e) => fail(self, e.message().to_owned()),
                Ok(written) => {
                    if let Some(copy) = built.accepted {
                        self.keep_last_good(id, copy);
                    }
                    self.file_error = built.rejected;
                    self.load_start = written.owed.start_ms;
                    if let Some(s) = self.campaigns.get_mut(&id) {
                        s.store.set_owed_load(Some(written.owed));
                    }
                    self.copy_wait = written.wait;
                }
            },
        }
    }

    /// Whether the play copy the owed load of campaign `id` names is on disk
    /// with the bytes of the build: a copy with the same start and other
    /// content (an older build) did not land.
    fn owed_copy_landed(
        &self,
        id: u64,
        owed: &nanoprobe_sidecar::store::OwedLoad,
        bytes: &[u8],
    ) -> bool {
        use nanoprobe_sidecar::shell::copy;
        let (Some(m), Some(name)) = (self.backend.missions(), self.mission_file_of(id)) else {
            return false;
        };
        let Ok(dir) = m.dir() else {
            return false;
        };
        std::fs::read(copy::path(dir, owed.copy, &name)).is_ok_and(|b| b == bytes)
    }

    /// What the reconciler saw of the mission DCS runs in this step, then the
    /// checks that run each step: the wait for a generation, and the
    /// `OTHER_MISSION` event.
    pub(super) fn mission_step(&mut self, id: u64, notes: Vec<MissionNote>) {
        if self.backend.missions().is_none() {
            // A backend that loads its missions itself: every generation is
            // the campaign's, and a generation change leaves the clock be.
            return;
        }
        // The clock a crashed generation reached goes into the record before
        // the start load of the new boot is built, which reads it.
        for n in &notes {
            if let MissionNote::ClockReached(ms) = n {
                self.write_clock(id, *ms);
            }
        }
        for n in notes {
            match n {
                MissionNote::Attached { agent_boot } => self.attached_to(id, agent_boot),
                MissionNote::ClockReached(_) => {}
                MissionNote::Generation(g) => self.generation_began(id, g),
            }
        }
        // DCS that is hung or gone cannot start a generation: the wait for
        // one does not run, and the newest load's boot may have ended. The
        // new boot's start load ends that load's `load_owed` ("The load at
        // every DCS start").
        let down = matches!(self.backend.health(), pb::Health::Hung | pb::Health::Gone);
        if down {
            if self.applied_at.is_some() {
                self.applied_at = Some(std::time::Instant::now());
            }
            return;
        }
        // No `LOADING` within the wait of a load's `APPLIED`.
        let waiting = self
            .campaigns
            .get(&id)
            .is_some_and(|s| s.store.awaiting_generation());
        match self.applied_at {
            Some(t) if waiting => {
                let applied = self
                    .campaigns
                    .get(&id)
                    .and_then(|s| s.store.loads().last())
                    .is_some_and(|l| l.outcome == Some(LoadOutcome::Applied));
                if applied && t.elapsed() >= self.load_wait {
                    let cause = format!(
                        "no LOADING within {} s of its APPLIED",
                        self.load_wait.as_secs()
                    );
                    eprintln!("campaign {id}: the load failed: {cause}");
                    if let Some(s) = self.campaigns.get_mut(&id) {
                        s.store
                            .update_last_load(|l| l.outcome = Some(LoadOutcome::Failed(cause)));
                    }
                    self.applied_at = None;
                }
            }
            Some(_) => self.applied_at = None,
            None => {}
        }
        self.other_mission_event(id);
    }

    /// A generation began. A campaign's mission that a load began takes the
    /// load's start as the clock's and clears `NextMission.start`; a restart
    /// of it can differ from the clock reached; another mission writes the
    /// clock reached before it into the record (spec/persistence.md, "The
    /// campaign clock is DCS's", "A clock that went back").
    pub(super) fn generation_began(&mut self, id: u64, g: GenerationNote) {
        if !g.campaign {
            return;
        }
        if g.by_load {
            let start = self.pending_start(id);
            self.clear_next_start(id, start);
            self.load_start = None;
            self.applied_at = None;
            if let Some(s) = self.campaigns.get_mut(&id) {
                s.store.set_mission_start_ms(start);
                s.store.set_clock_reached_ms(None);
            }
            return;
        }
        // A restart of the running play copy: DCS starts it at the copy's
        // start, which the agent reports (else the copy's, as the store
        // holds it), and the clock counts from it.
        let Some(slot) = self.campaigns.get_mut(&id) else {
            return;
        };
        if g.start_ms.is_some() {
            slot.store.set_mission_start_ms(g.start_ms);
        }
        let (Some(reached), Some(start)) = (g.clock_before, slot.store.mission_start_ms()) else {
            return;
        };
        if reached.abs_diff(start) < REWOUND_MS.unsigned_abs() {
            return;
        }
        if let Some(s) = self.campaigns.get_mut(&id) {
            s.store.set_clock_reached_ms(Some(reached));
        }
        let body = event::Body::Mission(pb::MissionEvent {
            kind: pb::MissionEventKind::ClockRewound as i32,
            mission_file: g.mission.clone(),
            clock_reached: Some(timestamp_ms_signed(reached)),
            generation_start: Some(timestamp_ms_signed(start)),
        });
        self.push_mission_event(
            id,
            g.agent_boot,
            g.generation,
            format!("{}:mission:rewound:{}", g.agent_boot, g.generation),
            body,
        );
    }

    /// The start the play copy of the latest load carries: kept from its
    /// build, else the one the store's load record holds (it outlives a
    /// sidecar restart), else what a build would have used
    /// (`NextMission.start`, or the clock the record holds).
    fn pending_start(&self, id: u64) -> Option<i64> {
        self.load_start
            .or_else(|| {
                self.campaigns
                    .get(&id)
                    .and_then(|s| s.store.loads().last())
                    .and_then(|l| l.start_ms)
            })
            .or_else(|| {
                self.next_of(id).start_ms.or_else(|| {
                    self.campaigns
                        .get(&id)
                        .and_then(|s| s.meta.clock.as_ref())
                        .map(super::ms_of)
                })
            })
    }

    /// `NextMission.start` is used once: it is cleared when a generation of
    /// the load that carried it begins. A start set after the build differs
    /// from `carried` and stays set for the next load.
    fn clear_next_start(&mut self, id: u64, carried: Option<i64>) {
        let Some(slot) = self.campaigns.get_mut(&id) else {
            return;
        };
        if let Some(mut next) = slot
            .store
            .next_mission()
            .and_then(|v| crate::next::Next::from_lv(v).ok())
            && next.start_ms == carried
            && next.start_ms.take().is_some()
            && let Ok(lv) = next.to_lv()
        {
            slot.store.set_next_mission(Some(lv));
        }
    }

    /// The `OTHER_MISSION` event, once per agent boot and generation, when
    /// `other_mission` holds: at the generation's beginning when no load is
    /// pending, else when the pending load ends in a failure, and at a
    /// sidecar that attached after the generation began.
    fn other_mission_event(&mut self, id: u64) {
        let Some(slot) = self.campaigns.get(&id) else {
            return;
        };
        let Some(l) = slot.store.loaded() else {
            return;
        };
        let other = !l.mission.is_empty()
            && !slot
                .store
                .is_campaign_generation(l.agent_boot, l.mission_gen)
            && !slot.store.load_pending();
        if !other || self.other_emitted == Some((l.agent_boot, l.mission_gen)) {
            return;
        }
        let (boot, generation, mission) = (l.agent_boot, l.mission_gen, l.mission.clone());
        self.other_emitted = Some((boot, generation));
        let body = event::Body::Mission(pb::MissionEvent {
            kind: pb::MissionEventKind::OtherMission as i32,
            mission_file: mission,
            clock_reached: None,
            generation_start: None,
        });
        self.push_mission_event(
            id,
            boot,
            generation,
            format!("{boot}:mission:other:{generation}"),
            body,
        );
    }

    /// Record a mission event in campaign `id`'s history, unless one made
    /// from the same `source` is in it.
    fn push_mission_event(
        &mut self,
        id: u64,
        boot: u64,
        generation: u32,
        source: String,
        body: event::Body,
    ) {
        let Some(slot) = self.campaigns.get_mut(&id) else {
            return;
        };
        let stamp = crate::convert::stamp(
            boot,
            generation,
            0,
            slot.store.sample_time(),
            Some(timestamp_ms(wall_ms())),
        );
        push_once(&mut slot.events, id, stamp, body, Some(source));
    }

    /// The active campaign's mission against what DCS runs, for the status
    /// (spec/errors.md, "The campaign's mission"); `None` with no campaign
    /// active.
    pub fn campaign_mission(&self) -> Option<pb::CampaignMission> {
        let id = self.active?;
        let slot = self.campaigns.get(&id)?;
        let store = &slot.store;
        let dcs_mission = store
            .loaded()
            .map(|l| l.mission.clone())
            .unwrap_or_default();
        if !store.tracks_mission() {
            // The backend loads its missions itself.
            return Some(pb::CampaignMission {
                running: true,
                dcs_mission,
                ..pb::CampaignMission::default()
            });
        }
        let mut reasons = Vec::new();
        let mut out = pb::CampaignMission {
            // With no agent attached (DCS gone) the mission DCS ran is not
            // known to run.
            running: self.link.attached && store.mission_runs(),
            dcs_mission,
            ..pb::CampaignMission::default()
        };
        if store.load_pending() {
            reasons.push(MissionReason::LoadOwed);
        }
        if let Some(cause) = store.load_failure() {
            reasons.push(MissionReason::LoadFailed);
            out.load_error = cause.to_owned();
        }
        let other = store.loaded().is_some_and(|l| {
            !l.mission.is_empty() && !store.is_campaign_generation(l.agent_boot, l.mission_gen)
        }) && !store.load_pending();
        if other {
            reasons.push(MissionReason::OtherMission);
        }
        if self.copy_wait.as_ref().is_some_and(|w| w.campaign == id) {
            reasons.push(MissionReason::CopyHeld);
            out.copy_error = self.copy_held().unwrap_or_default().to_owned();
        }
        let file_error = if self.mission_file_of(id).is_none() {
            Some("names no mission file".to_owned())
        } else {
            self.file_error.clone()
        };
        if let Some(e) = file_error {
            reasons.push(MissionReason::FileRejected);
            out.file_error = e;
        }
        if let Some(reached) = store.clock_reached_ms() {
            reasons.push(MissionReason::ClockRewound);
            out.clock_reached = Some(timestamp_ms_signed(reached));
            out.generation_start = store.mission_start_ms().map(timestamp_ms_signed);
        }
        out.reasons = reasons.into_iter().map(|r| r as i32).collect();
        Some(out)
    }
}

/// A timestamp from milliseconds since the Unix epoch, before it included.
fn timestamp_ms_signed(ms: i64) -> prost_types::Timestamp {
    prost_types::Timestamp {
        seconds: ms.div_euclid(1000),
        nanos: i32::try_from(ms.rem_euclid(1000) * 1_000_000).unwrap_or(0),
    }
}
