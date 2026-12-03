//! Play copies on disk (spec/persistence.md, "Writing a play copy"): two
//! copies of a campaign's mission file name, `[missions] dir/.nanoprobe/a/<name>`
//! and `.nanoprobe/b/<name>`. A load writes the one DCS may not hold: to a
//! temporary file in its folder, flushed, then renamed over the copy. Nothing
//! is written outside `.nanoprobe/`.

use std::io::Write;
use std::path::{Path, PathBuf};

/// The folder under `[missions] dir` that holds the play copies.
pub const FOLDER: &str = ".nanoprobe";

/// The longest mission file name, bytes.
pub const NAME_MAX: usize = 128;

/// The suffix of a play copy being written.
const TMP: &str = ".tmp";

/// Whether `name` can name a campaign's mission file (spec/config.md): 1 to
/// [`NAME_MAX`] bytes of `A`-`Z`, `a`-`z`, `0`-`9`, `_`, `-`, `.` and space,
/// ending in `.miz`, not starting with `.`.
pub fn is_file_name(name: &str) -> bool {
    name.len() <= NAME_MAX
        && name.len() > ".miz".len()
        && name.ends_with(".miz")
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-. ".contains(&b))
}

/// The other copy.
pub fn other(copy: Option<u8>) -> u8 {
    if copy == Some(b'a') { b'b' } else { b'a' }
}

/// Whether two mission file names are one name. Names are ASCII, and a file
/// system that ignores case holds one file for names that differ only in
/// case (spec/config.md, `[missions] dir`).
pub fn same_name(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// The folder of `copy` (`a` or `b`) under `dir`.
pub fn folder(dir: &Path, copy: u8) -> PathBuf {
    dir.join(FOLDER).join(char::from(copy).to_string())
}

/// The path of `copy` of `name` as the sidecar opens it.
pub fn path(dir: &Path, copy: u8, name: &str) -> PathBuf {
    folder(dir, copy).join(name)
}

/// The path of `copy` of `name` as DCS opens it: `dcs_dir` joined with its own
/// separator.
pub fn dcs_path(dcs_dir: &str, copy: u8, name: &str) -> String {
    let base = dcs_dir.trim_end_matches(['\\', '/']);
    let sep = if dcs_dir.contains('\\') { '\\' } else { '/' };
    format!("{base}{sep}{FOLDER}{sep}{}{sep}{name}", char::from(copy))
}

/// The copy (`a` or `b`) a play copy's path names, as DCS or the sidecar
/// opens it: `.../.nanoprobe/<copy>/<name>`.
pub fn copy_of(path: &str) -> Option<u8> {
    let mut parts = path.rsplit(['/', '\\']);
    parts.next()?;
    let copy = parts.next()?;
    (parts.next()? == FOLDER)
        .then_some(copy)
        .filter(|c| *c == "a" || *c == "b")
        .map(|c| c.as_bytes()[0])
}

/// What the writer does on disk; a test replaces it to refuse a rename.
pub trait Fs: Send {
    /// Create `dir` and its parents.
    fn create_dir_all(&self, dir: &Path) -> std::io::Result<()>;
    /// Write `bytes` to `path`, replacing it, and flush them to disk.
    fn write_synced(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()>;
    /// Rename `from` over `to`.
    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()>;
    /// Remove a file.
    fn remove_file(&self, path: &Path) -> std::io::Result<()>;
}

/// The operating system's file system.
pub struct Os;

impl Fs for Os {
    fn create_dir_all(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)
    }

    fn write_synced(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        let mut f = std::fs::File::create(path)?;
        f.write_all(bytes)?;
        #[expect(clippy::disallowed_methods, reason = "created, so open for writing")]
        f.sync_all()
    }

    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        std::fs::rename(from, to)
    }

    fn remove_file(&self, path: &Path) -> std::io::Result<()> {
        std::fs::remove_file(path)
    }
}

/// A play copy that landed.
#[derive(Debug, PartialEq, Eq)]
pub struct Saved {
    /// `b'a'` or `b'b'`.
    pub copy: u8,
    /// Where the sidecar wrote it.
    pub path: PathBuf,
}

/// Why a play copy was not written.
#[derive(Debug, PartialEq, Eq)]
pub enum SaveError {
    /// The rename of both copies was refused: something holds them (DCS holds
    /// the one it runs). The operating system's error of the last refusal.
    Held(String),
    /// Anything else: the folder, the temporary file or its flush failed
    /// (disk full, permission).
    Failed(String),
}

/// Write `bytes` as `name`'s play copy: the copy other than `held`, the one
/// DCS may hold; the other one when its rename is refused. `name` must be a
/// plain file name ([`is_file_name`]).
pub fn save(
    fs: &dyn Fs,
    dir: &Path,
    name: &str,
    held: Option<u8>,
    bytes: &[u8],
) -> Result<Saved, SaveError> {
    if !is_file_name(name) {
        return Err(SaveError::Failed(format!(
            "{name:?} is not a plain .miz file name"
        )));
    }
    let first = other(held);
    let mut refused = String::new();
    for copy in [first, other(Some(first))] {
        let folder = folder(dir, copy);
        fs.create_dir_all(&folder)
            .map_err(|e| SaveError::Failed(format!("{}: {e}", folder.display())))?;
        let target = folder.join(name);
        let tmp = folder.join(format!(".{name}{TMP}"));
        if let Err(e) = fs.write_synced(&tmp, bytes) {
            let _ = fs.remove_file(&tmp);
            return Err(SaveError::Failed(format!("{}: {e}", tmp.display())));
        }
        match fs.rename(&tmp, &target) {
            Ok(()) => return Ok(Saved { copy, path: target }),
            Err(e) => {
                let _ = fs.remove_file(&tmp);
                refused = format!("{}: {e}", target.display());
            }
        }
    }
    Err(SaveError::Held(refused))
}

/// Remove the temporary files a stopped sidecar left in the two copy
/// folders under `dir`.
pub fn clear_temps(dir: &Path) {
    for &copy in b"ab" {
        let Ok(entries) = std::fs::read_dir(folder(dir, copy)) else {
            continue;
        };
        for e in entries.flatten() {
            let name = e.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') && name.ends_with(TMP) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// Remove `name`'s play copies except `keep`, the one DCS may hold. A copy
/// already gone is not a failure; the others come back with their error.
pub fn remove(fs: &dyn Fs, dir: &Path, name: &str, keep: Option<u8>) -> Vec<(PathBuf, String)> {
    let mut failed = Vec::new();
    if !is_file_name(name) {
        return failed;
    }
    for &copy in b"ab" {
        if keep == Some(copy) {
            continue;
        }
        let p = path(dir, copy, name);
        match fs.remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => failed.push((p, e.to_string())),
        }
    }
    failed
}
