//! The server's backend over a real DCS: [`RealSim`] behind
//! [`Backend`](crate::hub::Backend).

use std::path::{Path, PathBuf};
use std::time::Duration;

use nanoprobe_proto::v1alpha1::Health;
use nanoprobe_sidecar::sim::SimAdapter;
use nanoprobe_sidecar::sim::real::{RealSim, Verdict};

use crate::hub::Backend;

/// The longest path the agent takes in a `MISSION_LOAD`, bytes.
pub const PATH_MAX: usize = 1024;

/// `[missions]` (spec/config.md): the folder that holds the operator's
/// mission files and, under `.nanoprobe/a/` and `.nanoprobe/b/`, the two
/// play copies of each campaign's mission file name, named once as the
/// sidecar opens it (`dir`) and once as DCS opens it (`dcs_dir`).
#[derive(Clone, Debug, Default)]
pub struct Missions {
    /// `dir`; `None` when the key is empty.
    pub dir: Option<PathBuf>,
    /// `dcs_dir`.
    pub dcs_dir: String,
}

/// Why a mission file could not be read.
#[derive(Debug)]
pub enum FileError {
    /// Not in `dir` with that name, or not a regular file.
    Missing(String),
    /// Anything else: the read failed (`could not be read: ...`).
    Other(String),
}

impl FileError {
    /// The message.
    pub fn message(&self) -> String {
        match self {
            FileError::Missing(m) | FileError::Other(m) => m.clone(),
        }
    }
}

/// The longest path of a play copy below `dcs_dir`: its separator,
/// `.nanoprobe`, the copy's folder and the longest file name.
const COPY_MAX: usize = 1
    + nanoprobe_sidecar::shell::copy::FOLDER.len()
    + 1
    + 1
    + 1
    + nanoprobe_sidecar::shell::copy::NAME_MAX;

impl Missions {
    /// Refuse a `dcs_dir` whose join with the longest play copy path would
    /// pass the agent's path limit.
    pub fn check(&self) -> Result<(), String> {
        let longest = self.dcs_dir.len() + COPY_MAX;
        if longest > PATH_MAX {
            return Err(format!(
                "[missions] dcs_dir: joined to the longest play copy path it is {longest} bytes, over the agent's {PATH_MAX}"
            ));
        }
        Ok(())
    }

    /// `dir`, when both keys are set; else the error names the key that is
    /// empty.
    pub fn dir(&self) -> Result<&Path, String> {
        match (&self.dir, self.dcs_dir.is_empty()) {
            (None, _) => Err("[missions] dir is empty".into()),
            (_, true) => Err("[missions] dcs_dir is empty".into()),
            (Some(dir), false) => Ok(dir),
        }
    }

    /// The bytes of the operator's mission file `name` in `dir`: a regular
    /// file of exactly this name. At most 16 MiB and a byte are read, so a
    /// larger file is read as one the size check refuses.
    pub fn file(&self, name: &str) -> Result<Vec<u8>, FileError> {
        use std::io::Read;
        let dir = self
            .dir
            .as_deref()
            .ok_or_else(|| FileError::Other("[missions] dir is empty".into()))?;
        // Exactly this name, also on a file system that ignores case.
        let found = std::fs::read_dir(dir)
            .map(|d| {
                d.flatten()
                    .any(|e| e.file_name() == name && e.path().is_file())
            })
            .unwrap_or(false);
        if !found {
            return Err(FileError::Missing(format!(
                "{} is missing or is not a regular file",
                dir.join(name).display()
            )));
        }
        let limit = nanoprobe_sidecar::shell::TEMPLATE_MAX as u64 + 1;
        let mut out = Vec::new();
        std::fs::File::open(dir.join(name))
            .and_then(|f| f.take(limit).read_to_end(&mut out))
            .map_err(|e| FileError::Other(format!("could not be read: {e}")))?;
        Ok(out)
    }

    /// Play copy `copy` of `name` as DCS opens it: `dcs_dir` joined to
    /// `.nanoprobe/<copy>/<name>` with `dcs_dir`'s separator.
    pub fn play_dcs_path(&self, copy: u8, name: &str) -> String {
        nanoprobe_sidecar::shell::copy::dcs_path(&self.dcs_dir, copy, name)
    }
}

/// A real DCS with the agent in it.
pub struct Real(pub RealSim, pub Missions);

impl Backend for Real {
    fn sim(&mut self) -> &mut dyn SimAdapter {
        &mut self.0
    }

    /// The agent runs on its own; a step only reads the status block for
    /// the verdict.
    fn frame(&mut self) {
        self.0.watch();
    }

    fn attach(&mut self, _sidecar_boot: u64) {
        // The link makes a sidecar boot of its own for each session loop.
        self.0.attach();
    }

    fn detach(&mut self) {
        self.0.detach();
    }

    /// Never called: a real DCS loads the shell the hub writes, with the
    /// `MISSION_LOAD` the reconciler sends.
    fn load_mission(&mut self, _theater: &str) {}

    fn missions(&self) -> Option<&Missions> {
        Some(&self.1)
    }

    fn health(&self) -> Health {
        match self.0.verdict() {
            Verdict::Healthy => Health::Healthy,
            Verdict::Hung => Health::Hung,
            Verdict::Gone => Health::Gone,
            Verdict::Disabled => Health::Disabled,
        }
    }

    fn heartbeat_age(&self) -> Option<Duration> {
        self.0.heartbeat_age()
    }

    fn attach_error(&self) -> String {
        self.0.attach_error()
    }

    fn max_command(&self) -> usize {
        self.0.max_command().unwrap_or(1024 * 1024 / 8)
    }

    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(&mut self.0)
    }

    fn achieved(&self) -> Option<[f64; 4]> {
        self.0.achieved()
    }
}
