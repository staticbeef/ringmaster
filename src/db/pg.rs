//! Postgres backend, used when `DATABASE_URL` in `.env` names one.

use postgres::types::private::BytesMut;
use postgres::types::{IsNull, ToSql, Type};

use super::{Conn, Val};

pub struct Pg {
    client: postgres::Client,
    url: String,
    locked: bool,
}

/// Any number below 2^63; the same for every server so two servers on one database collide.
const LOCK_ID: i64 = 0x6e75_635f_7372_7631;

type BoxErr = Box<dyn std::error::Error + Sync + Send>;

impl ToSql for Val {
    fn to_sql(&self, ty: &Type, out: &mut BytesMut) -> Result<IsNull, BoxErr> {
        match self {
            Val::Null => Ok(IsNull::Yes),
            Val::Int(v) => match *ty {
                Type::INT4 => (*v as i32).to_sql(ty, out),
                Type::INT2 => (*v as i16).to_sql(ty, out),
                Type::BOOL => (*v != 0).to_sql(ty, out),
                Type::TEXT | Type::VARCHAR => v.to_string().to_sql(ty, out),
                _ => v.to_sql(ty, out),
            },
            Val::Text(s) => s.to_sql(ty, out),
            Val::Real(f) => match *ty {
                Type::FLOAT4 => (*f as f32).to_sql(ty, out),
                _ => f.to_sql(ty, out),
            },
        }
    }

    fn accepts(_: &Type) -> bool {
        true
    }

    postgres::types::to_sql_checked!();
}

/// Errors never carry the connection text, so the password cannot leak into a log.
fn e(x: postgres::Error) -> String {
    match x.as_db_error() {
        Some(d) => format!("postgres: {}", d.message()),
        None => match std::error::Error::source(&x) {
            // the cause says why, for example a certificate that is not trusted
            Some(cause) => format!("postgres: {x}: {cause}"),
            None => format!("postgres: {x}"),
        },
    }
}

fn params(p: &[Val]) -> Vec<&(dyn ToSql + Sync)> {
    p.iter().map(|v| v as &(dyn ToSql + Sync)).collect()
}

/// Whether the address asks for an encrypted connection: `sslmode=require` (or the stricter
/// names other tools use, which mean the same here).
fn wants_tls(url: &str) -> bool {
    url.split(['?', '&', ' ']).any(|p| matches!(p.trim(), "sslmode=require" | "sslmode=verify-ca" | "sslmode=verify-full"))
}

/// The TLS settings for an encrypted connection. The server's certificate is always checked,
/// name included: against the public authorities, plus the certificates in the file that
/// `DATABASE_CA_FILE` names (PEM), for a database with a private authority.
#[allow(deprecated)] // the same provider the HTTPS listener uses
fn tls() -> Result<tokio_postgres_rustls::MakeRustlsConnect, String> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Ok(file) = std::env::var("DATABASE_CA_FILE") {
        let file = file.trim();
        if !file.is_empty() {
            let pem = std::fs::read(file).map_err(|x| format!("DATABASE_CA_FILE {file}: {x}"))?;
            let mut n = 0;
            for cert in rustls_pemfile::certs(&mut pem.as_slice()) {
                let cert = cert.map_err(|x| format!("DATABASE_CA_FILE {file}: {x}"))?;
                roots.add(cert).map_err(|x| format!("DATABASE_CA_FILE {file}: {x}"))?;
                n += 1;
            }
            if n == 0 {
                return Err(format!("DATABASE_CA_FILE {file}: no certificate in it"));
            }
        }
    }
    let config = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|x| x.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(tokio_postgres_rustls::MakeRustlsConnect::new(config))
}

/// Connects, encrypted when the address says `sslmode=require`. The stricter names are passed
/// on as `require`, the only one the client library knows; the check is the same full one.
fn connect(url: &str) -> Result<postgres::Client, String> {
    if wants_tls(url) {
        let url = url.replace("sslmode=verify-ca", "sslmode=require").replace("sslmode=verify-full", "sslmode=require");
        postgres::Client::connect(&url, tls()?).map_err(e)
    } else {
        postgres::Client::connect(url, postgres::NoTls).map_err(e)
    }
}

impl Pg {
    pub fn open(url: &str) -> Result<Pg, String> {
        let client = connect(url)?;
        Ok(Pg { client, url: url.to_string(), locked: false })
    }
}

impl Conn for Pg {
    fn exec(&mut self, sql: &str, p: &[Val]) -> Result<u64, String> {
        self.client.execute(sql, &params(p)).map_err(e)
    }

    fn query(&mut self, sql: &str, p: &[Val]) -> Result<Vec<Vec<Val>>, String> {
        let rows = self.client.query(sql, &params(p)).map_err(e)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let mut row = Vec::with_capacity(r.len());
            for (i, c) in r.columns().iter().enumerate() {
                let t = c.type_();
                let g = |x: Result<Val, postgres::Error>| x.map_err(e);
                row.push(if *t == Type::INT8 {
                    g(r.try_get::<_, Option<i64>>(i).map(|v| v.map_or(Val::Null, Val::Int)))?
                } else if *t == Type::INT4 {
                    g(r.try_get::<_, Option<i32>>(i).map(|v| v.map_or(Val::Null, |v| Val::Int(v.into()))))?
                } else if *t == Type::INT2 {
                    g(r.try_get::<_, Option<i16>>(i).map(|v| v.map_or(Val::Null, |v| Val::Int(v.into()))))?
                } else if *t == Type::BOOL {
                    g(r.try_get::<_, Option<bool>>(i).map(|v| v.map_or(Val::Null, |v| Val::Int(v.into()))))?
                } else if *t == Type::FLOAT8 {
                    g(r.try_get::<_, Option<f64>>(i).map(|v| v.map_or(Val::Null, Val::Real)))?
                } else if *t == Type::FLOAT4 {
                    g(r.try_get::<_, Option<f32>>(i).map(|v| v.map_or(Val::Null, |v| Val::Real(v.into()))))?
                } else if *t == Type::TEXT || *t == Type::VARCHAR || *t == Type::NAME || *t == Type::BPCHAR {
                    g(r.try_get::<_, Option<String>>(i).map(|v| v.map_or(Val::Null, Val::Text)))?
                } else {
                    return Err(format!("postgres: column {} has a type this server does not read ({t})", c.name()));
                });
            }
            out.push(row);
        }
        Ok(out)
    }

    fn batch(&mut self, sql: &str) -> Result<(), String> {
        self.client.batch_execute(sql).map_err(e)
    }

    fn columns(&mut self, table: &str) -> Result<Vec<String>, String> {
        let rows = self.query(
            "SELECT column_name::text FROM information_schema.columns WHERE table_schema = current_schema() AND table_name = $1 ORDER BY ordinal_position",
            &[Val::Text(table.to_string())],
        )?;
        Ok(rows.into_iter().filter_map(|r| match r.into_iter().next() { Some(Val::Text(s)) => Some(s), _ => None }).collect())
    }

    fn ensure(&mut self) -> Result<(), String> {
        if self.client.is_closed() {
            println!("database: connection lost, connecting again");
            self.client = connect(&self.url)?;
            if self.locked {
                self.locked = false;
                if !self.lock()? {
                    return Err("postgres: another server took this database".to_string());
                }
            }
        }
        Ok(())
    }

    fn lock(&mut self) -> Result<bool, String> {
        if self.locked {
            return Ok(true);
        }
        let rows = self.query("SELECT pg_try_advisory_lock($1)", &[Val::Int(LOCK_ID)])?;
        self.locked = rows.first().and_then(|r| r.first()) == Some(&Val::Int(1));
        Ok(self.locked)
    }

    fn backup(&mut self, _file: &str) -> Result<(), String> {
        Err("on Postgres make backups with pg_dump (see README)".to_string())
    }
}
