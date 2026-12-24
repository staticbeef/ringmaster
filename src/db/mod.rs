//! Storage (specs/storage.md): one small interface over SQLite (the default) and Postgres.
//! SQL is written once with `$1` placeholders and quoted names; both databases take the same text.

pub mod doc;
mod pg;
mod sqlite;

use std::cell::Cell;
use std::cmp::Ordering;
use std::sync::{Arc, Mutex};

/// A stored value. Every column is a 64-bit integer, text or a double.
#[derive(Clone, Debug)]
pub enum Val {
    Null,
    Int(i64),
    Text(String),
    Real(f64),
}

impl Val {
    fn rank(&self) -> u8 {
        match self {
            Val::Null => 0,
            Val::Int(_) => 1,
            Val::Real(_) => 2,
            Val::Text(_) => 3,
        }
    }
}

impl PartialEq for Val {
    fn eq(&self, o: &Val) -> bool {
        self.cmp(o) == Ordering::Equal
    }
}
impl Eq for Val {}
impl PartialOrd for Val {
    fn partial_cmp(&self, o: &Val) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Val {
    fn cmp(&self, o: &Val) -> Ordering {
        match (self, o) {
            (Val::Int(a), Val::Int(b)) => a.cmp(b),
            (Val::Text(a), Val::Text(b)) => a.cmp(b),
            (Val::Real(a), Val::Real(b)) => a.total_cmp(b),
            _ => self.rank().cmp(&o.rank()),
        }
    }
}

/// One open connection.
pub trait Conn: Send {
    /// Runs a statement, returns the rows changed.
    fn exec(&mut self, sql: &str, p: &[Val]) -> Result<u64, String>;
    fn query(&mut self, sql: &str, p: &[Val]) -> Result<Vec<Vec<Val>>, String>;
    /// Statements without values (transactions, table changes).
    fn batch(&mut self, sql: &str) -> Result<(), String>;
    /// The column names of a table, empty when there is no such table.
    fn columns(&mut self, table: &str) -> Result<Vec<String>, String>;
    /// Brings a dropped connection back before a transaction.
    fn ensure(&mut self) -> Result<(), String> {
        Ok(())
    }
    /// Takes the one-server-per-database lock; false when another holder has it.
    fn lock(&mut self) -> Result<bool, String>;
    /// A consistent copy of the whole database in `file`.
    fn backup(&mut self, file: &str) -> Result<(), String>;
}

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Box<dyn Conn>>>,
}

tokio::task_local! {
    /// Set when a write of this request did not reach the database (see `guard` in main.rs).
    pub static WRITE_FAILED: Cell<bool>;
}

/// Marks the running request as failed to store; it is then answered 503.
pub fn mark_failed() {
    let _ = WRITE_FAILED.try_with(|c| c.set(true));
}

/// Database calls block: inside the server's worker threads they are announced to the runtime.
fn blocking<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(f),
        _ => f(),
    }
}

/// `url` without its password, for log lines.
pub fn masked(url: &str) -> String {
    match (url.find("://"), url.rfind('@')) {
        (Some(a), Some(b)) if b > a => {
            let cred = &url[a + 3..b];
            let user = cred.split(':').next().unwrap_or("");
            format!("{}://{user}:***{}", &url[..a], &url[b..])
        }
        _ => url.to_string(),
    }
}

impl Db {
    /// `sqlite:<file>` (or `sqlite::memory:`), or a `postgres://` URL.
    pub fn open(url: &str) -> Result<Db, String> {
        if let Some(path) = url.strip_prefix("sqlite:") {
            Ok(Db { conn: Arc::new(Mutex::new(Box::new(sqlite::Sqlite::open(path)?))) })
        } else if url.starts_with("postgres://") || url.starts_with("postgresql://") {
            let c = blocking(|| pg::Pg::open(url))?;
            Ok(Db { conn: Arc::new(Mutex::new(Box::new(c))) })
        } else {
            Err("DATABASE_URL must start with sqlite: or postgres://".to_string())
        }
    }

    /// A fresh, empty database for a test: in memory, or with `TEST_DATABASE_URL` set a new
    /// schema of its own on that Postgres server.
    #[cfg(test)]
    pub fn memory() -> Db {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        match std::env::var("TEST_DATABASE_URL") {
            Ok(url) if !url.is_empty() => {
                let db = Db::open(&url).expect("test database");
                let name = format!("t{}_{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
                db.run(|c| c.batch(&format!("CREATE SCHEMA \"{name}\"; SET search_path TO \"{name}\""))).expect("test schema");
                db
            }
            _ => Db::open("sqlite::memory:").expect("in-memory database"),
        }
    }

    /// Runs `f` in one transaction: all of it is stored, or none.
    pub fn tx<T>(&self, f: impl FnOnce(&mut dyn Conn) -> Result<T, String>) -> Result<T, String> {
        blocking(|| {
            let mut c = self.conn.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            c.ensure()?;
            c.batch("BEGIN")?;
            match f(c.as_mut()) {
                Ok(v) => {
                    c.batch("COMMIT")?;
                    Ok(v)
                }
                Err(e) => {
                    let _ = c.batch("ROLLBACK");
                    Err(e)
                }
            }
        })
    }

    /// Runs `f` without a transaction (reads, table set-up).
    pub fn run<T>(&self, f: impl FnOnce(&mut dyn Conn) -> Result<T, String>) -> Result<T, String> {
        blocking(|| {
            let mut c = self.conn.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            c.ensure()?;
            f(c.as_mut())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_are_masked() {
        assert_eq!(masked("postgres://nuc:secret@db:5432/nuc"), "postgres://nuc:***@db:5432/nuc");
        assert_eq!(masked("sqlite:data/nuc.db"), "sqlite:data/nuc.db");
    }

    #[test]
    fn a_failed_transaction_stores_nothing() {
        let db = Db::memory();
        db.run(|c| c.batch(r#"CREATE TABLE "t" ("a" BIGINT PRIMARY KEY, "end" TEXT NOT NULL DEFAULT '')"#)).unwrap();
        let r: Result<(), String> = db.tx(|c| {
            c.exec(r#"INSERT INTO "t" ("a", "end") VALUES ($1, $2)"#, &[Val::Int(1), Val::Text("x".into())])?;
            Err("stop".to_string())
        });
        assert!(r.is_err());
        assert!(db.run(|c| c.query(r#"SELECT "a" FROM "t""#, &[])).unwrap().is_empty());
        db.tx(|c| c.exec(r#"INSERT INTO "t" ("a", "end") VALUES ($1, $2)"#, &[Val::Int(2), Val::Text("y".into())])).unwrap();
        let rows = db.run(|c| c.query(r#"SELECT "a", "end" FROM "t""#, &[])).unwrap();
        assert_eq!(rows, vec![vec![Val::Int(2), Val::Text("y".into())]]);
        assert_eq!(db.run(|c| c.columns("t")).unwrap(), vec!["a".to_string(), "end".to_string()]);
        assert!(db.run(|c| c.columns("nothing")).unwrap().is_empty());
    }
}
