//! The SQLite index. Contract: `docs/architecture.md` ("Index contract").
//!
//! `open` and the schema (`schema.rs`) are T2.1; `refresh` (in `scan.rs`) is T2.2.
//!
//! Cache path: `<cache root>/sous-chef/<key>/index.sqlite`, where `<cache root>` is
//! `$XDG_CACHE_HOME` (if set to an absolute path) or else `$HOME/.cache`, and `<key>` is the
//! first 16 hex digits of the sha256 of the workspace roots (see [`workspace_key`]).
//!
//! Writes: use [`Index::write`], which runs the closure in a `BEGIN IMMEDIATE` transaction
//! so two server processes on one workspace serialise their writes instead of failing
//! halfway through.

pub mod query;
pub mod scan;
pub mod schema;

use std::any::Any;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::types::Loc;
use crate::workspace::Workspace;

/// File name of the database inside the workspace cache directory.
pub const INDEX_FILE: &str = "index.sqlite";

/// Handle on the index database. Not `Sync`: shared through a mutex in `mcp::Ctx`.
#[derive(Debug)]
pub struct Index {
    conn: rusqlite::Connection,
    path: PathBuf,
    memo: Memo,
}

/// What [`Index::memo`] keeps: the stamp it was made at, and the value.
#[derive(Default)]
struct Memo(Mutex<Option<(Stamp, Arc<dyn Any + Send + Sync>)>>);

impl std::fmt::Debug for Memo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Memo")
    }
}

/// The state of the database as this connection sees it, and the workspace's roots by layer
/// name (what `Workspace::abs_path` reads).
#[derive(PartialEq)]
struct Stamp {
    /// Rows written by this connection.
    own: u64,
    /// `PRAGMA data_version`: changes when another connection commits.
    others: i64,
    roots: Vec<(String, PathBuf)>,
    build_dir: Option<PathBuf>,
}

/// What a refresh did. `reindexed` lists the files whose content changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RefreshReport {
    pub scanned: u32,
    pub reindexed: Vec<Loc>,
    pub removed: u32,
    pub millis: u64,
}

/// What [`Index::refresh_file`] did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum FileRefresh {
    /// The rows were already current (same stat, or same content).
    Unchanged,
    /// The file was (re)parsed and its rows replaced; the pointer spans the whole file.
    Reindexed(Loc),
    /// The file is gone (or unreadable) and its rows were deleted.
    Removed(Loc),
    /// Not a file the index holds: not BitBake metadata, outside every layer, or in a
    /// directory the full scan skips.
    NotIndexed,
}

impl Index {
    /// Opens (creating if needed) the index for this workspace under
    /// `$XDG_CACHE_HOME/sous-chef/<16 hex>/index.sqlite`.
    pub fn open(ws: &Workspace) -> Result<Index> {
        Index::open_at(&cache_dir(ws)?.join(INDEX_FILE))
    }

    /// Like [`Index::open`], with an explicit cache root in place of `$XDG_CACHE_HOME`
    /// (the database is at `<cache_root>/sous-chef/<16 hex>/index.sqlite`).
    pub fn open_in(cache_root: &Path, ws: &Workspace) -> Result<Index> {
        Index::open_at(&cache_dir_in(cache_root, ws).join(INDEX_FILE))
    }

    /// Opens the database file at `path`: creates parent directories, applies the pragmas,
    /// and deletes and recreates the file if its `user_version` is not
    /// [`schema::SCHEMA_VERSION`].
    pub fn open_at(path: &Path) -> Result<Index> {
        let conn = schema::open_db(path)?;
        Ok(Index {
            conn,
            path: path.to_path_buf(),
            memo: Memo::default(),
        })
    }

    /// Opens an existing database read-only, for hooks (T7.1): never creates the file, never
    /// rebuilds it, never writes. A missing file, a schema version other than
    /// [`schema::SCHEMA_VERSION`], or a lock held longer than `busy` is an error.
    pub fn open_read_only(path: &Path, busy: std::time::Duration) -> Result<Index> {
        let conn = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(busy)?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version != schema::SCHEMA_VERSION {
            return Err(Error::Invalid {
                msg: format!(
                    "index {} has schema version {version}, expected {}",
                    path.display(),
                    schema::SCHEMA_VERSION
                ),
            });
        }
        Ok(Index {
            conn,
            path: path.to_path_buf(),
            memo: Memo::default(),
        })
    }

    /// Opens an existing database for reading and writing, for the edit hook (T7.4): never
    /// creates the file and never rebuilds it. A missing file, a schema version other than
    /// [`schema::SCHEMA_VERSION`] is an error; a lock held longer than `busy` makes the write
    /// fail (the caller fails open).
    pub fn open_existing(path: &Path, busy: std::time::Duration) -> Result<Index> {
        if !path.is_file() {
            return Err(Error::NotFound {
                what: format!("index {}", path.display()),
            });
        }
        let conn = schema::connect(path)?;
        conn.busy_timeout(busy)?;
        let version = schema::user_version(&conn)?;
        if version != schema::SCHEMA_VERSION {
            return Err(Error::Invalid {
                msg: format!(
                    "index {} has schema version {version}, expected {}",
                    path.display(),
                    schema::SCHEMA_VERSION
                ),
            });
        }
        Ok(Index {
            conn,
            path: path.to_path_buf(),
            memo: Memo::default(),
        })
    }

    /// Brings the index up to date with the files on disk. Call at the start of every tool.
    pub fn refresh(&mut self, ws: &Workspace) -> Result<RefreshReport> {
        scan::refresh(self, ws)
    }

    /// Reindexes exactly one file (absolute path) without walking the layers: hash check,
    /// reparse, its rows replaced in one transaction, and the edges that depend on it
    /// recomputed. See [`scan::refresh_file`] for which edges.
    pub fn refresh_file(&mut self, ws: &Workspace, abs: &Path) -> Result<FileRefresh> {
        scan::refresh_file(self, ws, abs)
    }

    /// The database file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The workspace cache directory holding the database (the handle store lives in
    /// `<cache dir>/handles`).
    pub fn cache_dir(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("."))
    }

    /// The connection, for reads (`query.rs`). Writes go through [`Index::write`].
    pub fn conn(&self) -> &rusqlite::Connection {
        &self.conn
    }

    /// A value computed from the index and the workspace, kept until either changes (one
    /// value per index: the last type asked for). Inside a transaction nothing is kept or
    /// reused, as a rollback would undo what was read without changing the stamp.
    pub(crate) fn memo<T: Any + Send + Sync>(
        &self,
        ws: &Workspace,
        make: impl FnOnce() -> Result<T>,
    ) -> Result<Arc<T>> {
        if !self.conn.is_autocommit() {
            return make().map(Arc::new);
        }
        let stamp = Stamp {
            own: self.conn.total_changes(),
            others: self
                .conn
                .query_row("PRAGMA data_version", [], |r| r.get(0))?,
            roots: ws
                .layers
                .iter()
                .map(|l| (l.name.clone(), l.root.clone()))
                .collect(),
            build_dir: ws.build_dir.clone(),
        };
        let kept = || self.memo.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at, v)) = kept().as_ref()
            && *at == stamp
            && let Ok(v) = Arc::clone(v).downcast::<T>()
        {
            return Ok(v);
        }
        // Stamped before it is computed: a commit by another process in between makes the
        // next call compute it again.
        let v = Arc::new(make()?);
        *kept() = Some((stamp, v.clone()));
        Ok(v)
    }

    /// Runs `f` in a `BEGIN IMMEDIATE` transaction and commits if it returns `Ok`; on `Err`
    /// the transaction is rolled back. The write lock is taken up front (waiting up to the
    /// 30 s busy timeout), so a second process never fails mid-transaction on an upgrade.
    pub fn write<T>(
        &mut self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }
}

/// The workspace key: first 16 hex digits of the sha256 of the workspace roots. The roots are
/// the build directory (if any) and every layer root, sorted and deduplicated, each written
/// as its path bytes followed by `\n`. Paths are used as given (`Layer.root` is absolute).
pub fn workspace_key(ws: &Workspace) -> String {
    let mut roots: Vec<&Path> = ws.layers.iter().map(|l| l.root.as_path()).collect();
    if let Some(b) = &ws.build_dir {
        roots.push(b.as_path());
    }
    roots.sort();
    roots.dedup();
    let mut h = Sha256::new();
    for r in roots {
        h.update(r.as_os_str().as_encoded_bytes());
        h.update(b"\n");
    }
    h.finalize()
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The cache root from the environment: `$XDG_CACHE_HOME`, else `$HOME/.cache`.
pub fn cache_root() -> Result<PathBuf> {
    cache_root_from(std::env::var_os("XDG_CACHE_HOME"), std::env::var_os("HOME"))
}

/// [`cache_root`] with the two variables given explicitly. `XDG_CACHE_HOME` is ignored when
/// empty or relative, as the XDG base directory spec requires.
pub fn cache_root_from(
    xdg_cache_home: Option<OsString>,
    home: Option<OsString>,
) -> Result<PathBuf> {
    if let Some(x) = xdg_cache_home.map(PathBuf::from)
        && x.is_absolute()
    {
        return Ok(x);
    }
    match home.map(PathBuf::from) {
        Some(h) if h.is_absolute() => Ok(h.join(".cache")),
        _ => Err(Error::Config {
            msg: "cannot locate a cache directory; set XDG_CACHE_HOME or HOME".into(),
        }),
    }
}

/// `<cache_root>/sous-chef/<workspace key>`.
pub fn cache_dir_in(cache_root: &Path, ws: &Workspace) -> PathBuf {
    cache_root.join("sous-chef").join(workspace_key(ws))
}

/// The workspace cache directory under [`cache_root`]. Not created here.
pub fn cache_dir(ws: &Workspace) -> Result<PathBuf> {
    Ok(cache_dir_in(&cache_root()?, ws))
}

#[cfg(test)]
mod memo_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// A kept value is dropped when this or another connection writes, and is neither made
    /// nor used inside a transaction.
    #[test]
    fn memo_follows_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ws");
        let cfg = crate::config::Config {
            layers: vec![root.join("meta-core"), root.join("meta-mine")],
            ..Default::default()
        };
        let ws = Workspace::discover(&cfg).unwrap();
        let mut a = Index::open_in(dir.path(), &ws).unwrap();
        a.refresh(&ws).unwrap();
        let files = |i: &Index| -> i64 {
            *i.memo(&ws, || {
                Ok(i.conn()
                    .query_row("SELECT count(*) FROM files", [], |r| r.get::<_, i64>(0))?)
            })
            .unwrap()
        };
        let n = files(&a);
        assert!(n > 1);
        assert_eq!(*a.memo(&ws, || Ok(-1i64)).unwrap(), n, "kept");
        let b = Index::open_in(dir.path(), &ws).unwrap();
        let drop_one = "DELETE FROM files WHERE id = (SELECT max(id) FROM files)";
        b.conn().execute(drop_one, []).unwrap();
        assert_eq!(files(&a), n - 1, "another connection wrote");
        a.conn().execute(drop_one, []).unwrap();
        assert_eq!(files(&a), n - 2, "this connection wrote");
        a.conn().execute_batch("BEGIN").unwrap();
        a.conn().execute(drop_one, []).unwrap();
        assert_eq!(files(&a), n - 3, "inside the transaction");
        a.conn().execute_batch("ROLLBACK").unwrap();
        assert_eq!(files(&a), n - 2, "rolled back");
        let mut moved = ws.clone();
        moved.layers.pop();
        assert_eq!(*a.memo(&moved, || Ok(-1i64)).unwrap(), -1, "other layers");
    }
}
