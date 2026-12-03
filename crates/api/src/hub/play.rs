//! The play copy of a campaign's mission (spec/persistence.md, "The
//! campaign's mission"): the build from the operator's file or the last good
//! copy, the write to one of the two copies, the retry of a write both
//! renames of which were refused, and the removal at a delete. The load
//! itself (generation accounting, gating, status) is the driver's.

use std::path::Path;
use std::time::{Duration, Instant};

use nanoprobe_sidecar::shell::copy::{self, SaveError};
use nanoprobe_sidecar::shell::{self, Runtime, Start};
use nanoprobe_sidecar::store::{LastGood, OwedLoad};
use tonic::{Code, Status};

use super::{Inner, precondition, status, wall_ms};
use crate::next::Next;
use nanoprobe_proto::v1alpha1::{self as pb, ErrorReason};

/// How often a write both renames of which were refused is tried again.
pub const COPY_RETRY: Duration = Duration::from_secs(1);

/// A play copy built in memory.
#[derive(Debug)]
pub struct Build {
    /// The mission file name the copies carry.
    pub name: String,
    /// The play copy's bytes.
    pub bytes: Vec<u8>,
    /// The start the copy carries, ms since the Unix epoch.
    pub start_ms: i64,
    /// The clock reached when the build ran, for the campaign record; `None`
    /// when the campaign has none.
    pub reached_ms: Option<i64>,
    /// The operator's file as read, when it passed the checks: the new last
    /// good copy, to store at the load that commits this build.
    pub accepted: Option<LastGood>,
    /// The check the operator's file failed, or why it could not be read,
    /// when the build used the last good copy: the cause of the status
    /// reason `file_rejected`.
    pub rejected: Option<String>,
}

/// A play copy whose write both renames refused: the build is kept in memory
/// and the write is tried each second until it lands or the owed load ends.
#[derive(Debug)]
pub struct CopyWait {
    /// The campaign that owes the load.
    pub campaign: u64,
    /// The mission file name.
    pub name: String,
    /// The play copy's bytes.
    pub bytes: Vec<u8>,
    /// The operating system's error of the last refusal, for the status
    /// reason `copy_held`.
    pub error: String,
    /// When the write was last tried.
    pub tried: Instant,
}

/// A play copy written, or waiting to be.
#[derive(Debug)]
pub struct Written {
    /// The load it owes. With a `wait`, `path` names the copy the write
    /// tries first and the caller must not send it.
    pub owed: OwedLoad,
    /// Set when both renames were refused.
    pub wait: Option<CopyWait>,
}

/// A refusal of a call that names a campaign with no mission file.
pub fn no_mission_file(id: u64) -> Status {
    status(
        Code::FailedPrecondition,
        ErrorReason::MissionFileRejected,
        format!("campaign {id} names no mission file"),
        0,
        "mission_file",
    )
}

impl Inner {
    /// The mission file name campaign `id` names; `None` when it names none
    /// (a campaign an older sidecar made).
    pub fn mission_file_of(&self, id: u64) -> Option<String> {
        self.campaigns
            .get(&id)
            .map(|s| s.meta.mission_file.clone())
            .filter(|f| !f.is_empty())
    }

    /// The last good copy of campaign `id`, from its store, opened or not.
    pub fn last_good_of(&self, id: u64) -> Option<LastGood> {
        let slot = self.campaigns.get(&id)?;
        if slot.opened {
            return slot.store.last_good().cloned();
        }
        let files = self.files.as_ref()?;
        nanoprobe_sidecar::store::last_good_of(
            &files.store_path(nanoprobe_sidecar::ids::CampaignId(id)),
        )
        .ok()
        .flatten()
    }

    /// Make `copy` campaign `id`'s last good copy: in its store and in the
    /// campaign the API shows. The store writes it with the next commit.
    pub fn keep_last_good(&mut self, id: u64, copy: LastGood) {
        let Some(slot) = self.campaigns.get_mut(&id) else {
            return;
        };
        slot.meta.last_good = Some(mission_source(&copy));
        slot.store.set_last_good(Some(copy));
    }

    /// Build campaign `id`'s play copy in memory, with `next`'s parameters:
    /// from the operator's file when it passes the checks of the last good
    /// copy, else from the last good copy, with the failed check in
    /// [`Build::rejected`]. `None` for a backend that loads its missions
    /// itself. A refusal changes nothing; with `[missions] dir` or `dcs_dir`
    /// empty the message names the key.
    pub fn build_play_copy(&self, id: u64, next: &Next) -> Result<Option<Build>, Status> {
        let Some(m) = self.backend.missions() else {
            return Ok(None);
        };
        let does_not = |why: &str| {
            precondition(format!(
                "the play copy of campaign {id} does not build: {why}"
            ))
        };
        m.dir().map_err(|e| does_not(&e))?;
        let name = self
            .mission_file_of(id)
            .ok_or_else(|| no_mission_file(id))?;
        let slot = self
            .campaigns
            .get(&id)
            .ok_or_else(|| does_not("no such campaign"))?;
        let theater = slot.theater.clone();
        let reached = self.clock_ms(id);
        let files = self.mission_files_for(id)?;
        let try_build = |source: &[u8]| -> Result<(Vec<u8>, i64), String> {
            shell::check(source, &theater)?;
            let start = match next.start_ms.or(reached) {
                Some(ms) => Start::from_unix_ms(ms),
                None => shell::start_of(source)?,
            };
            let rt = Runtime {
                start: Some(start),
                weather: next.weather.clone(),
                conditions: next.conditions.clone(),
                dynamic: next.dynamic.clone(),
                briefing: next.briefing.clone(),
                images: next.images.clone(),
                files: files.clone(),
                forced: next
                    .forced
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
                coalitions: next.coalitions.clone(),
            };
            shell::build(source, &theater, &rt).map(|b| (b, start.unix_ms()))
        };
        // The operator's file is read just before the build.
        let rejected = match m.file(&name) {
            // A file the store has no room for is not kept: the build uses
            // the last good copy (spec/persistence.md, "Free space").
            Ok(bytes)
                if self
                    .space(Some(id))
                    .is_some_and(|(free, held)| free < held.saturating_add(bytes.len() as u64)) =>
            {
                format!("mission file {name:?} would not fit in the store")
            }
            Ok(bytes) => match try_build(&bytes) {
                Ok((out, start_ms)) => {
                    return Ok(Some(Build {
                        name,
                        bytes: out,
                        start_ms,
                        reached_ms: reached,
                        accepted: Some(LastGood::new(bytes, wall_ms() as i64)),
                        rejected: None,
                    }));
                }
                Err(e) => format!("mission file {name:?} {e}"),
            },
            Err(e) => format!("mission file {name:?} {}", e.message()),
        };
        let Some(last) = self.last_good_of(id) else {
            return Err(does_not(&format!(
                "{rejected}, and the campaign holds no last good copy"
            )));
        };
        match try_build(&last.body) {
            Ok((out, start_ms)) => Ok(Some(Build {
                name,
                bytes: out,
                start_ms,
                reached_ms: reached,
                accepted: None,
                rejected: Some(rejected),
            })),
            Err(e) => Err(does_not(&format!("{rejected}, and the last good copy {e}"))),
        }
    }

    /// The source a build of campaign `id` would use now: the operator's file
    /// when it reads and passes the checks of the file alone, else the last
    /// good copy. `None` for a backend with no mission folder, or a campaign
    /// with no source.
    pub fn source_of(&self, id: u64) -> Option<Vec<u8>> {
        let m = self.backend.missions()?;
        let name = self.mission_file_of(id)?;
        if let Ok(bytes) = m.file(&name)
            && shell::check_file(&bytes).is_ok()
        {
            return Some(bytes);
        }
        self.last_good_of(id).map(|l| l.body)
    }

    /// The play copy DCS may hold for mission file name `name`, whichever
    /// campaign wrote it: the server store's record.
    pub fn held_copy_of_name(&self, name: &str) -> Option<u8> {
        match self.server.as_ref() {
            Some(server) => server.play_copy(name).ok().flatten().map(|h| h.copy),
            None => self
                .held_in_memory
                .get(&name.to_ascii_lowercase())
                .map(|h| h.copy),
        }
    }

    /// Write `build` as the play copy DCS does not hold, and return the load
    /// it owes. A write both renames of which are refused is not an error:
    /// the load carries the copy tried first and a [`CopyWait`] holds the
    /// bytes. A write that fails otherwise (disk full, permission) is
    /// refused. Writes nothing outside `[missions] dir/.nanoprobe/`.
    pub fn write_play_copy(&self, id: u64, build: &Build) -> Result<Written, Status> {
        let m = self
            .backend
            .missions()
            .expect("a play copy comes from [missions]");
        let dir = m.dir().map_err(|e| {
            precondition(format!(
                "the play copy of campaign {id} does not build: {e}"
            ))
        })?;
        let held = self.held_copy_of_name(&build.name);
        let owed = |copy: u8| OwedLoad {
            path: m.play_dcs_path(copy, &build.name),
            copy,
            cmd: None,
            start_ms: Some(build.start_ms),
        };
        match copy::save(&*self.copy_fs, dir, &build.name, held, &build.bytes) {
            Ok(saved) => Ok(Written {
                owed: owed(saved.copy),
                wait: None,
            }),
            Err(SaveError::Held(error)) => Ok(Written {
                owed: owed(copy::other(held)),
                wait: Some(CopyWait {
                    campaign: id,
                    name: build.name.clone(),
                    bytes: build.bytes.clone(),
                    error,
                    tried: Instant::now(),
                }),
            }),
            Err(SaveError::Failed(e)) => Err(precondition(format!(
                "the play copy of campaign {id} could not be written: {e}"
            ))),
        }
    }

    /// The operating system's error of the write the driver waits on
    /// (`copy_held`), when one waits.
    pub fn copy_held(&self) -> Option<&str> {
        self.copy_wait.as_ref().map(|w| w.error.as_str())
    }

    /// Try the waiting write again, once each [`COPY_RETRY`]; called at each
    /// driver step. A landed write updates the owed load's path to the copy
    /// it landed on and clears the wait, which lets the load go out. A wait
    /// whose owed load ended (a suspend, a switch, a load sent) is dropped.
    pub fn retry_play_copy(&mut self) {
        let Some(mut w) = self.copy_wait.take() else {
            return;
        };
        let owes = self.active == Some(w.campaign)
            && self
                .campaigns
                .get(&w.campaign)
                .and_then(|s| s.store.owed_load())
                .is_some_and(|o| o.cmd.is_none());
        if !owes {
            return;
        }
        if w.tried.elapsed() < COPY_RETRY {
            self.copy_wait = Some(w);
            return;
        }
        let dir = match self
            .backend
            .missions()
            .map(|m| m.dir().map(Path::to_path_buf))
        {
            Some(Ok(d)) => d,
            _ => {
                self.copy_wait = Some(w);
                return;
            }
        };
        let held = self.held_copy_of_name(&w.name);
        w.tried = Instant::now();
        match copy::save(&*self.copy_fs, &dir, &w.name, held, &w.bytes) {
            Ok(saved) => {
                let path = self
                    .backend
                    .missions()
                    .map(|m| m.play_dcs_path(saved.copy, &w.name))
                    .unwrap_or_default();
                if let Some(slot) = self.campaigns.get_mut(&w.campaign)
                    && let Some(o) = slot.store.owed_load().cloned()
                {
                    slot.store.set_owed_load(Some(OwedLoad {
                        path,
                        copy: saved.copy,
                        ..o
                    }));
                }
            }
            Err(SaveError::Held(e)) => {
                w.error = e;
                self.copy_wait = Some(w);
            }
            Err(SaveError::Failed(e)) => {
                // Still waiting: the status shows what stops it now.
                eprintln!(
                    "the play copy of campaign {} could not be written: {e}",
                    w.campaign
                );
                w.error = e;
                self.copy_wait = Some(w);
            }
        }
    }

    /// Remove campaign `id`'s play copies, when no other campaign that is not
    /// finished names the same file name, except the copy the server store
    /// names as the one DCS may hold. A copy that does not go is logged and
    /// left. The operator's file is never touched.
    pub fn remove_play_copies(&self, id: u64, name: &str) {
        if name.is_empty() {
            return;
        }
        let named_elsewhere = self.campaigns.iter().any(|(other, s)| {
            *other != id
                && copy::same_name(&s.meta.mission_file, name)
                && s.meta.state != pb::CampaignState::Finished as i32
        });
        if named_elsewhere {
            return;
        }
        let Some(dir) = self.backend.missions().and_then(|m| m.dir().ok()) else {
            return;
        };
        for (path, e) in copy::remove(&*self.copy_fs, dir, name, self.held_copy_of_name(name)) {
            eprintln!(
                "the play copy {} of campaign {id} was not removed: {e}",
                path.display()
            );
        }
    }
}

/// The API's view of a last good copy.
pub fn mission_source(copy: &LastGood) -> pb::MissionSource {
    pb::MissionSource {
        read: Some(super::timestamp_ms(u64::try_from(copy.at_ms).unwrap_or(0))),
        sha256: copy.sha256.to_vec(),
        size: copy.body.len() as u64,
    }
}
