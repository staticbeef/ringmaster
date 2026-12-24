//! SQLite backend (the default): one file, write-ahead log, every commit synced to disk.

use rusqlite::types::{ToSqlOutput, ValueRef};

use super::{Conn, Val};

pub struct Sqlite {
    conn: rusqlite::Connection,
    path: String,
    /// held open and locked while this server owns the database
    lock: Option<std::fs::File>,
}

impl rusqlite::ToSql for Val {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(match self {
            Val::Null => ToSqlOutput::from(rusqlite::types::Null),
            Val::Int(v) => ToSqlOutput::from(*v),
            Val::Text(s) => ToSqlOutput::from(s.as_str()),
            Val::Real(f) => ToSqlOutput::from(*f),
        })
    }
}

fn e(x: impl std::fmt::Display) -> String {
    format!("sqlite: {x}")
}

impl Sqlite {
    pub fn open(path: &str) -> Result<Sqlite, String> {
        let conn = if path == ":memory:" { rusqlite::Connection::open_in_memory() } else { rusqlite::Connection::open(path) }.map_err(e)?;
        conn.busy_timeout(std::time::Duration::from_secs(5)).map_err(e)?;
        if path != ":memory:" {
            conn.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(())).map_err(e)?;
        }
        conn.execute_batch("PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;").map_err(e)?;
        Ok(Sqlite { conn, path: path.to_string(), lock: None })
    }
}

/// `$1` becomes `?1`.
fn local(sql: &str) -> String {
    sql.replace('$', "?")
}

impl Conn for Sqlite {
    fn exec(&mut self, sql: &str, p: &[Val]) -> Result<u64, String> {
        let mut st = self.conn.prepare_cached(&local(sql)).map_err(e)?;
        st.execute(rusqlite::params_from_iter(p.iter())).map(|n| n as u64).map_err(e)
    }

    fn query(&mut self, sql: &str, p: &[Val]) -> Result<Vec<Vec<Val>>, String> {
        let mut st = self.conn.prepare_cached(&local(sql)).map_err(e)?;
        let n = st.column_count();
        let mut rows = st.query(rusqlite::params_from_iter(p.iter())).map_err(e)?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().map_err(e)? {
            let mut row = Vec::with_capacity(n);
            for i in 0..n {
                row.push(match r.get_ref(i).map_err(e)? {
                    ValueRef::Null => Val::Null,
                    ValueRef::Integer(v) => Val::Int(v),
                    ValueRef::Real(f) => Val::Real(f),
                    ValueRef::Text(t) => Val::Text(String::from_utf8_lossy(t).into_owned()),
                    ValueRef::Blob(_) => return Err("sqlite: unexpected blob column".to_string()),
                });
            }
            out.push(row);
        }
        Ok(out)
    }

    fn batch(&mut self, sql: &str) -> Result<(), String> {
        self.conn.execute_batch(sql).map_err(e)
    }

    fn columns(&mut self, table: &str) -> Result<Vec<String>, String> {
        let rows = self.query(&format!("PRAGMA table_info(\"{table}\")"), &[])?;
        Ok(rows.into_iter().filter_map(|r| match r.get(1) { Some(Val::Text(s)) => Some(s.clone()), _ => None }).collect())
    }

    fn lock(&mut self) -> Result<bool, String> {
        if self.path == ":memory:" || self.lock.is_some() {
            return Ok(true);
        }
        let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(format!("{}.lock", self.path)).map_err(e)?;
        match f.try_lock() {
            Ok(()) => {
                self.lock = Some(f);
                Ok(true)
            }
            Err(std::fs::TryLockError::WouldBlock) => Ok(false),
            Err(std::fs::TryLockError::Error(x)) => Err(e(x)),
        }
    }

    fn backup(&mut self, file: &str) -> Result<(), String> {
        if std::path::Path::new(file).exists() {
            return Err(format!("{file} is already there"));
        }
        self.conn.execute("VACUUM INTO ?1", [file]).map(|_| ()).map_err(e)
    }
}
