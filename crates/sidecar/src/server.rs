//! The server store: what outlives a campaign (spec/persistence.md, "The
//! server store"), and the lock on the store dir.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use nanoprobe_transport::codec::{Lv, Reader, Writer};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::campaigns::{BackupFolder, BackupReason};
use crate::store::{DiskError, IdemRow, check_lv};

/// The server folder's name inside `[store] dir`.
pub const FOLDER: &str = "server";

/// The lock file's name inside `[store] dir`.
pub const LOCK: &str = "lock";

/// The file S16 kept the player keys in, read once into the server store.
pub const PLAYERS_JSON: &str = "players.json";

/// The schema version of the server store.
pub const SCHEMA: u32 = 3;

const STORE: &str = "store.sqlite";

const TABLES: &str = "
CREATE TABLE meta (key TEXT PRIMARY KEY, value BLOB NOT NULL);
CREATE TABLE player (ucid TEXT PRIMARY KEY, body BLOB NOT NULL);
CREATE TABLE legacy_player_key (key TEXT PRIMARY KEY, ucid TEXT NOT NULL);
CREATE TABLE idempotency (key TEXT PRIMARY KEY, at_ms INTEGER NOT NULL, campaign INTEGER, request_hash BLOB, response BLOB);
CREATE TABLE extension (name TEXT PRIMARY KEY, body BLOB NOT NULL);
CREATE TABLE deleted_campaign (id INTEGER PRIMARY KEY, at_ms INTEGER NOT NULL);
CREATE TABLE dcs_issue (boot INTEGER PRIMARY KEY, next INTEGER NOT NULL);
CREATE TABLE play_copy (name TEXT PRIMARY KEY, body BLOB NOT NULL);
";

/// The `dcs_issue` table alone, made at open in a file written before it.
const DCS_ISSUE: &str =
    "CREATE TABLE IF NOT EXISTS dcs_issue (boot INTEGER PRIMARY KEY, next INTEGER NOT NULL);";

/// The `play_copy` table alone, from schema 3.
const PLAY_COPY: &str =
    "CREATE TABLE IF NOT EXISTS play_copy (name TEXT PRIMARY KEY, body BLOB NOT NULL);";

/// The play copy DCS may hold for a mission file name, and the campaign that
/// wrote it (spec/persistence.md, "Writing a play copy").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlayCopy {
    /// The copy, `b'a'` or `b'b'`.
    pub copy: u8,
    /// The campaign that wrote it.
    pub campaign: u64,
}

/// One migration step of the server store, as a campaign store's.
#[derive(Clone, Copy)]
pub struct Migration {
    /// The version after the step.
    pub to: u32,
    /// The step, with its own frozen reading of the version before.
    pub run: fn(&Transaction<'_>) -> rusqlite::Result<()>,
}

/// The steps of this sidecar, oldest first.
pub const MIGRATIONS: &[Migration] = &[
    Migration { to: 2, run: step_2 },
    Migration { to: 3, run: step_3 },
];

/// Schema 3: the `play_copy` table, empty (spec/persistence.md, "The server
/// store").
fn step_3(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(PLAY_COPY)
}

/// Schema 2: players are named by their ucid (spec/persistence.md, "The
/// server store"). `player` is keyed by the ucid its rows already held,
/// `player_secret` goes, and the old key-to-ucid pairs stay in
/// `legacy_player_key`, which rewrites the player keys an events file still
/// holds.
fn step_2(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE legacy_player_key (key TEXT PRIMARY KEY, ucid TEXT NOT NULL);
         INSERT OR IGNORE INTO legacy_player_key (key, ucid) SELECT key, ucid FROM player;
         CREATE TABLE player_new (ucid TEXT PRIMARY KEY, body BLOB NOT NULL);
         INSERT OR IGNORE INTO player_new (ucid, body) SELECT ucid, body FROM player;
         DROP TABLE player;
         ALTER TABLE player_new RENAME TO player;
         DROP TABLE IF EXISTS player_secret;",
    )
}

/// An exclusive OS lock on `<store dir>/lock`, held while the sidecar runs
/// (spec/persistence.md, "The lock"). It ends with the value or the process.
#[derive(Debug)]
pub struct StoreLock(#[allow(dead_code)] fs::File);

/// Take the store dir's lock without waiting. Another process holding it
/// is an error that names the file.
pub fn lock(dir: &Path) -> io::Result<StoreLock> {
    fs::create_dir_all(dir)?;
    let path = dir.join(LOCK);
    let f = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)?;
    match f.try_lock() {
        Ok(()) => Ok(StoreLock(f)),
        Err(fs::TryLockError::WouldBlock) => Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            format!(
                "{} is locked: another sidecar uses this store dir",
                path.display()
            ),
        )),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

/// A key the server store remembers (spec/persistence.md, "Idempotency
/// keys").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerIdem {
    /// When the call was answered, milliseconds since the Unix epoch.
    pub at_ms: u64,
    /// The campaign whose store holds the answer, or `None` for a call on
    /// no campaign.
    pub campaign: Option<u64>,
    /// For a call on no campaign, its digest and response.
    pub answer: Option<(Vec<u8>, Vec<u8>)>,
}

/// The server store, open.
#[derive(Debug)]
pub struct ServerStore {
    dir: PathBuf,
    conn: Connection,
    epoch: u64,
    written_epoch: u64,
}

/// The body of a `play_copy` row (spec/persistence.md, "The server store").
pub(crate) fn enc_play_copy(held: PlayCopy) -> Lv {
    Lv::Table(vec![
        (Lv::String(b"copy".to_vec()), Lv::String(vec![held.copy])),
        (
            Lv::String(b"campaign".to_vec()),
            Lv::String(held.campaign.to_string().into_bytes()),
        ),
    ])
}

fn enc(v: &Lv) -> Result<Vec<u8>, DiskError> {
    check_lv(v).map_err(DiskError::TooLarge)?;
    let mut w = Writer::new();
    w.lv(v);
    Ok(w.finish())
}

fn dec(b: &[u8]) -> Result<Lv, DiskError> {
    Reader::new(b)
        .lv()
        .map_err(|e| DiskError::Corrupt(e.to_string()))
}

fn put_meta(conn: &Connection, key: &str, v: &Lv) -> Result<(), DiskError> {
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
        params![key, enc(v)?],
    )?;
    Ok(())
}

fn get_meta(conn: &Connection, key: &str) -> Result<Option<Lv>, DiskError> {
    let v: Option<Vec<u8>> = conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()?;
    v.map(|b| dec(&b)).transpose()
}

fn u_of(v: Option<Lv>, key: &str) -> Result<u64, DiskError> {
    match v {
        None | Some(Lv::Nil) => Ok(0),
        Some(Lv::String(t)) => std::str::from_utf8(&t)
            .ok()
            .and_then(|t| t.parse().ok())
            .ok_or_else(|| DiskError::Corrupt(format!("server {key} is not a number"))),
        _ => Err(DiskError::Corrupt(format!("server {key} is not a number"))),
    }
}

fn schema_of(conn: &Connection) -> Result<u32, DiskError> {
    match get_meta(conn, "schema")? {
        Some(Lv::Number(n)) if n >= 1.0 && n.fract() == 0.0 && n <= f64::from(u32::MAX) => {
            Ok(n as u32)
        }
        _ => Err(DiskError::Corrupt("server schema version".into())),
    }
}

/// The play copy record of the mission file `name`, read through a
/// read-only connection to the server store in `store_dir`: nothing is
/// created, migrated or marked open. `None` when there is no server store,
/// or it is older than the table. A store that cannot be read is an error.
pub fn read_play_copy(store_dir: &Path, name: &str) -> Result<Option<PlayCopy>, DiskError> {
    let path = store_dir.join(FOLDER).join(STORE);
    if !path.exists() {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let found = schema_of(&conn)?;
    if found > SCHEMA {
        return Err(DiskError::Newer {
            found,
            known: SCHEMA,
        });
    }
    if found < 3 {
        return Ok(None);
    }
    play_copy_in(&conn, name)
}

fn play_copy_in(conn: &Connection, name: &str) -> Result<Option<PlayCopy>, DiskError> {
    let body: Option<Vec<u8>> = conn
        .query_row(
            "SELECT body FROM play_copy WHERE name = ?1",
            [name.to_ascii_lowercase()],
            |r| r.get(0),
        )
        .optional()?;
    let Some(body) = body else {
        return Ok(None);
    };
    let bad = || DiskError::Corrupt(format!("server play_copy {name}"));
    let Lv::Table(pairs) = dec(&body)? else {
        return Err(bad());
    };
    let get = |k: &str| {
        pairs
            .iter()
            .find(|(key, _)| matches!(key, Lv::String(b) if b.as_slice() == k.as_bytes()))
            .map(|(_, v)| v.clone())
    };
    let copy = match get("copy") {
        Some(Lv::String(b)) if b.as_slice() == b"a" || b.as_slice() == b"b" => b[0],
        _ => return Err(bad()),
    };
    Ok(Some(PlayCopy {
        copy,
        campaign: u_of(get("campaign"), "play_copy campaign")?,
    }))
}

fn connect(path: &Path) -> Result<Connection, DiskError> {
    let conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    Ok(conn)
}

/// Set a file's or a folder's mode on Linux and macOS. Elsewhere the
/// profile's own access rules apply.
fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

impl ServerStore {
    /// Open the server store in `store_dir`'s server folder, making it if it
    /// is missing. An older schema is backed up and migrated as a campaign
    /// store is; a newer one is refused.
    pub fn open(store_dir: &Path, at_ms: u64) -> Result<ServerStore, DiskError> {
        ServerStore::open_with(store_dir, at_ms, MIGRATIONS)
    }

    /// [`ServerStore::open`] with these migration steps.
    pub fn open_with(
        store_dir: &Path,
        at_ms: u64,
        steps: &[Migration],
    ) -> Result<ServerStore, DiskError> {
        let dir = store_dir.join(FOLDER);
        fs::create_dir_all(dir.join("backups"))?;
        // The folder holds ucids and backups of them: only the owner may enter it.
        set_mode(&dir, 0o700)?;
        let path = dir.join(STORE);
        let known = steps.last().map_or(SCHEMA, |s| s.to);
        if !path.exists() {
            ServerStore::create(&path)?;
        }
        let mut conn = connect(&path)?;
        let found = schema_of(&conn)?;
        if found > known {
            return Err(DiskError::Newer { found, known });
        }
        if found < known {
            let folder = BackupFolder {
                dir: dir.clone(),
                log: 0,
                keep: usize::MAX,
            };
            // The server store's revision is its command epoch.
            let epoch = u_of(get_meta(&conn, "epoch")?, "epoch")?;
            let have = folder
                .list()?
                .last()
                .is_some_and(|b| b.schema == found && b.revision == epoch);
            if !have {
                folder.take(at_ms, found, epoch, BackupReason::PreMigration)?;
            }
            let tx = conn.transaction()?;
            for step in steps.iter().filter(|s| s.to > found) {
                (step.run)(&tx)?;
            }
            put_meta(&tx, "schema", &Lv::Number(f64::from(known)))?;
            tx.commit()?;
        }
        conn.execute_batch(DCS_ISSUE)?;
        conn.execute_batch(PLAY_COPY)?;
        let epoch = u_of(get_meta(&conn, "epoch")?, "epoch")?;
        put_meta(&conn, "open", &Lv::Bool(true))?;
        Ok(ServerStore {
            dir,
            conn,
            epoch,
            written_epoch: epoch,
        })
    }

    /// Make the file under a temporary name in one transaction and rename
    /// it into place.
    fn create(path: &Path) -> Result<(), DiskError> {
        let tmp = path.with_extension("sqlite.new");
        let _ = fs::remove_file(&tmp);
        {
            let mut conn = Connection::open(&tmp)?;
            let tx = conn.transaction()?;
            tx.execute_batch(TABLES)?;
            put_meta(&tx, "schema", &Lv::Number(f64::from(SCHEMA)))?;
            put_meta(&tx, "epoch", &Lv::String(b"0".to_vec()))?;
            tx.commit()?;
            conn.close().map_err(|(_, e)| DiskError::Sql(e))?;
        }
        crate::store::sync_file(&tmp)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    /// The server folder.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The server folder's backups.
    pub fn backup_folder(&self, keep: usize) -> BackupFolder {
        BackupFolder {
            dir: self.dir.clone(),
            log: 0,
            keep,
        }
    }

    /// The server event log's file.
    pub fn events_path(&self) -> PathBuf {
        self.dir.join("events.sqlite")
    }

    /// The command epoch (spec/commands.md).
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Raise the command epoch; written by the next commit. It never goes
    /// back.
    pub fn raise_epoch(&mut self, epoch: u64) {
        self.epoch = self.epoch.max(epoch);
    }

    /// Write the epoch if it moved. The driver commits before any command
    /// of a new epoch reaches DCS.
    pub fn commit(&mut self) -> Result<(), DiskError> {
        if self.epoch != self.written_epoch {
            put_meta(
                &self.conn,
                "epoch",
                &Lv::String(self.epoch.to_string().into_bytes()),
            )?;
            self.written_epoch = self.epoch;
        }
        Ok(())
    }

    /// Write everything and mark the store closed.
    pub fn close(&mut self) -> Result<(), DiskError> {
        self.commit()?;
        put_meta(&self.conn, "open", &Lv::Bool(false))
    }

    /// Every ucid the server has seen.
    pub fn players(&self) -> Result<Vec<String>, DiskError> {
        let mut st = self.conn.prepare("SELECT ucid FROM player ORDER BY ucid")?;
        let rows = st.query_map([], |r| r.get(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Remember a ucid.
    pub fn put_player(&self, ucid: &str) -> Result<(), DiskError> {
        self.conn.execute(
            "INSERT OR IGNORE INTO player (ucid, body) VALUES (?1, ?2)",
            params![ucid, enc(&Lv::Table(Vec::new()))?],
        )?;
        Ok(())
    }

    /// The player keys the sidecar named players by before they were named by
    /// ucid, with the ucid each came from. Empty on a store that never held any.
    pub fn legacy_player_keys(&self) -> Result<BTreeMap<String, String>, DiskError> {
        let mut out = BTreeMap::new();
        let mut st = self
            .conn
            .prepare("SELECT key, ucid FROM legacy_player_key")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for r in rows {
            let (k, u) = r?;
            out.insert(k, u);
        }
        Ok(out)
    }

    /// Read `players.json` in `store_dir` (S16's file: a `secret` of 64 hex
    /// digits, which is not kept, and a `players` object of key to ucid)
    /// into the store once, then rename it `players.json.migrated`. The
    /// ucids become players and the pairs go to the legacy table. Returns
    /// whether there was one.
    pub fn migrate_players_json(&self, store_dir: &Path) -> Result<bool, DiskError> {
        let path = store_dir.join(PLAYERS_JSON);
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        // The message names no content: the file holds the old secret.
        let bad = || DiskError::Corrupt(format!("{} is malformed", path.display()));
        let v: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| bad())?;
        let hex = v.get("secret").and_then(|s| s.as_str()).ok_or_else(bad)?;
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad());
        }
        let mut pairs = Vec::new();
        if let Some(players) = v.get("players") {
            for (key, ucid) in players.as_object().ok_or_else(bad)? {
                pairs.push((key.clone(), ucid.as_str().ok_or_else(bad)?.to_owned()));
            }
        }
        for (k, u) in pairs {
            self.put_player(&u)?;
            self.conn.execute(
                "INSERT OR IGNORE INTO legacy_player_key (key, ucid) VALUES (?1, ?2)",
                params![k, u],
            )?;
        }
        // The file holds the old secret; it is kept as the record of the migration.
        set_mode(&path, 0o600)?;
        fs::rename(&path, store_dir.join(format!("{PLAYERS_JSON}.migrated")))?;
        Ok(true)
    }

    /// Remember a changing call's key. With `campaign` the answer is in that
    /// campaign's store and this is its index row; without, the whole
    /// answer is kept here.
    pub fn put_idempotency(&self, row: &IdemRow, campaign: Option<u64>) -> Result<(), DiskError> {
        let (hash, response) = match campaign {
            Some(_) => (None, None),
            None => (Some(&row.request_hash), Some(&row.response)),
        };
        self.conn.execute(
            "INSERT OR REPLACE INTO idempotency (key, at_ms, campaign, request_hash, response) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                row.key,
                row.at_ms as i64,
                campaign.map(|c| c as i64),
                hash,
                response
            ],
        )?;
        Ok(())
    }

    /// The key, if the server remembers it.
    pub fn idempotency(&self, key: &str) -> Result<Option<ServerIdem>, DiskError> {
        Ok(self
            .conn
            .query_row(
                "SELECT at_ms, campaign, request_hash, response FROM idempotency WHERE key = ?1",
                [key],
                |r| {
                    let at: i64 = r.get(0)?;
                    let c: Option<i64> = r.get(1)?;
                    let h: Option<Vec<u8>> = r.get(2)?;
                    let resp: Option<Vec<u8>> = r.get(3)?;
                    Ok(ServerIdem {
                        at_ms: u64::try_from(at).unwrap_or(0),
                        campaign: c.and_then(|c| u64::try_from(c).ok()),
                        answer: h.zip(resp),
                    })
                },
            )
            .optional()?)
    }

    /// Delete the keys answered before `before_ms`. Returns how many.
    pub fn prune_idempotency(&self, before_ms: u64) -> Result<usize, DiskError> {
        Ok(self.conn.execute(
            "DELETE FROM idempotency WHERE at_ms < ?1",
            [i64::try_from(before_ms).unwrap_or(i64::MAX)],
        )?)
    }

    /// Keep a deleted campaign's ID, so its tag is never given to a new
    /// campaign (spec/world.md, "Names").
    pub fn campaign_deleted(&self, id: u64, at_ms: u64) -> Result<(), DiskError> {
        self.conn.execute(
            "INSERT OR IGNORE INTO deleted_campaign (id, at_ms) VALUES (?1, ?2)",
            params![id as i64, at_ms as i64],
        )?;
        Ok(())
    }

    /// Every campaign ID the server store knows besides the folders: the
    /// deleted ones and those its idempotency index names.
    pub fn known_campaigns(&self) -> Result<Vec<u64>, DiskError> {
        let mut st = self.conn.prepare(
            "SELECT id FROM deleted_campaign \
             UNION SELECT campaign FROM idempotency WHERE campaign IS NOT NULL",
        )?;
        let rows = st.query_map([], |r| r.get::<_, i64>(0))?;
        let mut out = Vec::new();
        for r in rows {
            if let Ok(id) = u64::try_from(r?) {
                out.push(id);
            }
        }
        Ok(out)
    }

    /// The DCS ID mark of the running agent boot: the next slot the shared
    /// pool gives, as the last campaign to close left it (spec/persistence.md,
    /// "The server store"). None before any campaign closed.
    pub fn dcs_mark(&self) -> Result<Option<(u64, u64)>, DiskError> {
        let row: Option<(i64, i64)> = self
            .conn
            .query_row(
                "SELECT boot, next FROM dcs_issue ORDER BY rowid DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.map(|(b, n)| (b as u64, n as u64)))
    }

    /// Keep the mark of agent boot `boot`. One row is kept: the boot's; a
    /// row of another boot goes, and a mark of the same boot never goes down.
    pub fn put_dcs_mark(&self, boot: u64, next: u64) -> Result<(), DiskError> {
        let kept = match self.dcs_mark()? {
            Some((b, n)) if b == boot => n.max(next),
            _ => next,
        };
        self.conn
            .execute("DELETE FROM dcs_issue WHERE boot != ?1", [boot as i64])?;
        self.conn.execute(
            "INSERT OR REPLACE INTO dcs_issue (boot, next) VALUES (?1, ?2)",
            params![boot as i64, kept as i64],
        )?;
        Ok(())
    }

    /// The play copy DCS may hold for the mission file `name`, if one was
    /// written.
    pub fn play_copy(&self, name: &str) -> Result<Option<PlayCopy>, DiskError> {
        play_copy_in(&self.conn, name)
    }

    /// Record the play copy DCS may hold for the mission file `name`.
    pub fn set_play_copy(&self, name: &str, held: PlayCopy) -> Result<(), DiskError> {
        self.conn.execute(
            "INSERT OR REPLACE INTO play_copy (name, body) VALUES (?1, ?2)",
            params![name.to_ascii_lowercase(), enc(&enc_play_copy(held))?],
        )?;
        Ok(())
    }

    /// Server-scoped extension data by name.
    pub fn extension(&self, name: &str) -> Result<Option<Vec<u8>>, DiskError> {
        Ok(self
            .conn
            .query_row("SELECT body FROM extension WHERE name = ?1", [name], |r| {
                r.get(0)
            })
            .optional()?)
    }

    /// Keep server-scoped extension data.
    pub fn set_extension(&self, name: &str, body: &[u8]) -> Result<(), DiskError> {
        self.conn.execute(
            "INSERT OR REPLACE INTO extension (name, body) VALUES (?1, ?2)",
            params![name, body],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lock_is_exclusive_and_ends_with_its_holder() {
        let d = tempfile::tempdir().expect("dir");
        let a = lock(d.path()).expect("first");
        let e = lock(d.path()).expect_err("second");
        assert_eq!(e.kind(), io::ErrorKind::WouldBlock);
        drop(a);
        lock(d.path()).expect("free again");
    }

    #[test]
    fn the_dcs_mark_keeps_one_boot_and_never_goes_down_within_it() {
        let d = tempfile::tempdir().expect("dir");
        let mut s = ServerStore::open(d.path(), 0).expect("open");
        assert_eq!(s.dcs_mark().unwrap(), None);
        s.put_dcs_mark(7, 40).unwrap();
        s.put_dcs_mark(7, 10).unwrap();
        assert_eq!(s.dcs_mark().unwrap(), Some((7, 40)));
        s.put_dcs_mark(8, 3).unwrap();
        assert_eq!(s.dcs_mark().unwrap(), Some((8, 3)));
        s.close().unwrap();
        let s = ServerStore::open(d.path(), 0).expect("reopen");
        assert_eq!(s.dcs_mark().unwrap(), Some((8, 3)));
    }

    #[test]
    fn the_epoch_keys_and_players_survive_a_reopen() {
        let d = tempfile::tempdir().expect("dir");
        let mut s = ServerStore::open(d.path(), 1).expect("open");
        assert_eq!(s.epoch(), 0);
        s.raise_epoch(7);
        s.raise_epoch(3);
        s.commit().expect("commit");
        s.put_player("u1").expect("player");
        s.put_player("u1").expect("again");
        let row = IdemRow {
            key: "a".into(),
            at_ms: 5,
            request_hash: vec![1],
            response: vec![2],
        };
        s.put_idempotency(&row, None).expect("idem");
        s.put_idempotency(
            &IdemRow {
                key: "b".into(),
                ..row.clone()
            },
            Some(42),
        )
        .expect("index");
        drop(s);
        let s = ServerStore::open(d.path(), 2).expect("reopen");
        assert_eq!(s.epoch(), 7);
        assert_eq!(s.players().expect("players"), vec!["u1".to_owned()]);
        assert_eq!(
            s.idempotency("a").expect("a"),
            Some(ServerIdem {
                at_ms: 5,
                campaign: None,
                answer: Some((vec![1], vec![2]))
            })
        );
        assert_eq!(
            s.idempotency("b").expect("b").and_then(|i| i.campaign),
            Some(42)
        );
        s.campaign_deleted(99, 1).expect("tombstone");
        let mut known = s.known_campaigns().expect("known");
        known.sort_unstable();
        assert_eq!(known, vec![42, 99]);
        assert_eq!(s.prune_idempotency(6).expect("prune"), 2);
        assert_eq!(s.idempotency("a").expect("a"), None);
    }

    fn players_json(secret: &str, players: &str) -> String {
        format!(r#"{{"secret":"{secret}","players":{players}}}"#)
    }

    #[test]
    fn players_json_is_read_once_and_renamed() {
        let d = tempfile::tempdir().expect("dir");
        fs::write(
            d.path().join(PLAYERS_JSON),
            players_json(&"ab".repeat(32), r#"{"k":"u"}"#),
        )
        .expect("write");
        let s = ServerStore::open(d.path(), 1).expect("open");
        assert!(s.migrate_players_json(d.path()).expect("migrate"));
        assert_eq!(s.players().expect("players"), vec!["u".to_owned()]);
        assert_eq!(
            s.legacy_player_keys().expect("pairs"),
            BTreeMap::from([("k".to_owned(), "u".to_owned())])
        );
        assert!(!d.path().join(PLAYERS_JSON).exists());
        assert!(d.path().join("players.json.migrated").exists());
        assert!(!s.migrate_players_json(d.path()).expect("again"));
    }

    /// The server folder is the owner's alone, made so and set so at every
    /// open, and the migrated `players.json` is the owner's alone.
    #[cfg(unix)]
    #[test]
    fn the_server_folder_and_the_migrated_file_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        let d = tempfile::tempdir().expect("dir");
        let json = d.path().join(PLAYERS_JSON);
        fs::write(&json, players_json(&"ab".repeat(32), "{}")).expect("write");
        fs::set_permissions(&json, fs::Permissions::from_mode(0o644)).expect("chmod");
        let s = ServerStore::open(d.path(), 1).expect("open");
        assert_eq!(mode(s.dir()), 0o700);
        s.migrate_players_json(d.path()).expect("migrate");
        assert_eq!(mode(&d.path().join("players.json.migrated")), 0o600);
        drop(s);
        fs::set_permissions(d.path().join(FOLDER), fs::Permissions::from_mode(0o755))
            .expect("chmod");
        let s = ServerStore::open(d.path(), 2).expect("open again");
        assert_eq!(mode(s.dir()), 0o700, "set again at open");
    }

    /// A malformed file is an error and writes nothing.
    #[test]
    fn a_malformed_players_json_is_an_error_and_writes_nothing() {
        let d = tempfile::tempdir().expect("dir");
        let s = ServerStore::open(d.path(), 1).expect("open");
        for body in [
            "not json".to_owned(),
            r#"{"players":{}}"#.to_owned(),
            r#"{"secret":"abcd"}"#.to_owned(),
            players_json(&"ab".repeat(32), r#"{"k":1}"#),
        ] {
            fs::write(d.path().join(PLAYERS_JSON), body).expect("write");
            assert!(s.migrate_players_json(d.path()).is_err());
            assert!(d.path().join(PLAYERS_JSON).exists());
            assert!(s.players().expect("players").is_empty());
            assert!(s.legacy_player_keys().expect("pairs").is_empty());
        }
    }

    /// A file left in place after its rows were written migrates again
    /// without error and is renamed.
    #[test]
    fn a_players_json_left_after_its_rows_were_written_migrates_again() {
        let d = tempfile::tempdir().expect("dir");
        fs::write(
            d.path().join(PLAYERS_JSON),
            players_json(&"ab".repeat(32), r#"{"k":"u"}"#),
        )
        .expect("write");
        let s = ServerStore::open(d.path(), 1).expect("open");
        s.put_player("u").expect("player");
        assert!(s.migrate_players_json(d.path()).expect("migrate"));
        assert!(!d.path().join(PLAYERS_JSON).exists());
        assert!(d.path().join("players.json.migrated").exists());
        assert_eq!(s.players().expect("players"), vec!["u".to_owned()]);
    }

    /// A schema 1 store (a `player_secret` table and `player` rows keyed by
    /// the keyed hash) is backed up, then migrated in place: `player` is
    /// keyed by the ucid its rows held, `player_secret` is gone, the epoch
    /// and the idempotency rows stay, and the old pairs stay readable.
    #[test]
    fn a_schema_1_store_migrates_to_ucids_in_place() {
        let d = tempfile::tempdir().expect("dir");
        let dir = d.path().join(FOLDER);
        fs::create_dir_all(dir.join("backups")).expect("dir");
        {
            let conn = Connection::open(dir.join(STORE)).expect("v1");
            conn.execute_batch(
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value BLOB NOT NULL);
                 CREATE TABLE player_secret (id INTEGER PRIMARY KEY, secret BLOB NOT NULL);
                 CREATE TABLE player (key TEXT PRIMARY KEY, ucid TEXT NOT NULL, body BLOB NOT NULL);
                 CREATE TABLE idempotency (key TEXT PRIMARY KEY, at_ms INTEGER NOT NULL, campaign INTEGER, request_hash BLOB, response BLOB);
                 CREATE TABLE extension (name TEXT PRIMARY KEY, body BLOB NOT NULL);
                 CREATE TABLE deleted_campaign (id INTEGER PRIMARY KEY, at_ms INTEGER NOT NULL);
                 CREATE TABLE dcs_issue (boot INTEGER PRIMARY KEY, next INTEGER NOT NULL);
                 INSERT INTO player_secret (id, secret) VALUES (1, zeroblob(32));
                 INSERT INTO idempotency (key, at_ms) VALUES ('k', 5);",
            )
            .expect("tables");
            let body = enc(&Lv::Table(Vec::new())).expect("body");
            for (k, u) in [("key-a", "ucid-a"), ("key-b", "ucid-b")] {
                conn.execute(
                    "INSERT INTO player (key, ucid, body) VALUES (?1, ?2, ?3)",
                    params![k, u, body],
                )
                .expect("row");
            }
            put_meta(&conn, "schema", &Lv::Number(1.0)).expect("schema");
            put_meta(&conn, "epoch", &Lv::String(b"9".to_vec())).expect("epoch");
        }
        let s = ServerStore::open(d.path(), 3).expect("migrated");
        assert_eq!(s.epoch(), 9);
        assert_eq!(
            s.players().expect("players"),
            vec!["ucid-a".to_owned(), "ucid-b".to_owned()]
        );
        assert_eq!(
            s.legacy_player_keys().expect("pairs"),
            BTreeMap::from([
                ("key-a".to_owned(), "ucid-a".to_owned()),
                ("key-b".to_owned(), "ucid-b".to_owned()),
            ])
        );
        assert!(s.idempotency("k").expect("kept").is_some());
        let tables: Vec<String> = {
            let mut st = s
                .conn
                .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
                .expect("prepare");
            st.query_map([], |r| r.get(0))
                .expect("query")
                .map(Result::unwrap)
                .collect()
        };
        assert!(!tables.contains(&"player_secret".to_owned()), "{tables:?}");
        assert_eq!(schema_of(&s.conn).expect("schema"), SCHEMA);
        let b = s.backup_folder(7).list().expect("backups");
        assert_eq!(b.len(), 1);
        assert_eq!((b[0].schema, b[0].reason), (1, BackupReason::PreMigration));
        // Opened again, nothing moves.
        drop(s);
        let s = ServerStore::open(d.path(), 4).expect("reopen");
        assert_eq!(s.players().expect("players").len(), 2);
        assert_eq!(s.backup_folder(7).list().expect("backups").len(), 1);
    }

    #[test]
    fn the_play_copy_of_a_file_name_is_kept_and_replaced() {
        let d = tempfile::tempdir().expect("dir");
        let s = ServerStore::open(d.path(), 1).expect("open");
        assert_eq!(s.play_copy("c.miz").unwrap(), None);
        let held = PlayCopy {
            copy: b'a',
            campaign: 1_763_000_000_000,
        };
        s.set_play_copy("c.miz", held).unwrap();
        s.set_play_copy(
            "other.miz",
            PlayCopy {
                copy: b'b',
                campaign: 5,
            },
        )
        .unwrap();
        assert_eq!(s.play_copy("c.miz").unwrap(), Some(held));
        let moved = PlayCopy {
            copy: b'b',
            campaign: 7,
        };
        s.set_play_copy("c.miz", moved).unwrap();
        // The key ignores case: names that differ only in case are one file.
        assert_eq!(s.play_copy("C.MIZ").unwrap(), Some(moved));
        drop(s);
        let s = ServerStore::open(d.path(), 2).expect("reopen");
        assert_eq!(s.play_copy("c.miz").unwrap(), Some(moved));
        assert_eq!(
            s.play_copy("other.miz").unwrap().map(|p| p.copy),
            Some(b'b')
        );
    }

    /// A schema 2 file gains the `play_copy` table at its migration, after a
    /// backup, and keeps its rows.
    #[test]
    fn a_schema_2_store_gains_the_play_copy_table() {
        let d = tempfile::tempdir().expect("dir");
        let mut s = ServerStore::open(d.path(), 1).expect("open");
        s.raise_epoch(6);
        s.put_player("u1").unwrap();
        s.close().expect("close");
        drop(s);
        {
            let conn = connect(&d.path().join(FOLDER).join(STORE)).expect("conn");
            conn.execute_batch("DROP TABLE play_copy").expect("drop");
            put_meta(&conn, "schema", &Lv::Number(2.0)).expect("schema 2");
        }
        let s = ServerStore::open(d.path(), 2).expect("migrated");
        assert_eq!(schema_of(&s.conn).expect("schema"), SCHEMA);
        assert_eq!(s.epoch(), 6);
        assert_eq!(s.players().unwrap(), vec!["u1".to_owned()]);
        assert_eq!(s.play_copy("c.miz").unwrap(), None);
        let held = PlayCopy {
            copy: b'b',
            campaign: 2,
        };
        s.set_play_copy("c.miz", held).unwrap();
        assert_eq!(s.play_copy("c.miz").unwrap(), Some(held));
        let b = s.backup_folder(7).list().expect("backups");
        assert_eq!(b.len(), 1);
        assert_eq!((b[0].schema, b[0].reason), (2, BackupReason::PreMigration));
    }

    #[test]
    fn a_migration_backs_up_the_server_store_first() {
        fn step(tx: &Transaction<'_>) -> rusqlite::Result<()> {
            tx.execute_batch("CREATE TABLE later (x);")
        }
        let d = tempfile::tempdir().expect("dir");
        let mut s = ServerStore::open(d.path(), 1).expect("open");
        s.raise_epoch(4);
        s.close().expect("close");
        drop(s);
        let steps = [
            MIGRATIONS[0],
            MIGRATIONS[1],
            Migration {
                to: SCHEMA + 1,
                run: step,
            },
        ];
        let s = ServerStore::open_with(d.path(), 2, &steps).expect("migrate");
        assert_eq!(s.epoch(), 4);
        let b = s.backup_folder(7).list().expect("backups");
        assert_eq!(b.len(), 1);
        assert_eq!(
            (b[0].schema, b[0].reason),
            (SCHEMA, BackupReason::PreMigration)
        );
        drop(s);
        assert!(matches!(
            ServerStore::open(d.path(), 3),
            Err(DiskError::Newer { found: 4, known: 3 })
        ));
    }
}
