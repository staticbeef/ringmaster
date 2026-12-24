//! Admin commands (specs/storage.md section 7): `nuc-server admin <command>`. They work on the
//! same database as the server. Commands that change saves refuse to run while a server has the
//! database open, since the server keeps saves in memory.

use crate::accounts::Accounts;
use crate::db::Db;
use crate::player::{Player, Players};
use crate::sdk::Sdk;

pub const HELP: &str = "admin commands:
  admin players                 list every save
  admin password <name> --clear take the password off a login name (forgotten password)
  admin export <id> [file]      one save as JSON (to the screen without a file)
  admin import <file>           store a save from JSON, replacing the save with its id
  admin delete <id> --yes       remove a save and its game account
  admin backup <file>           a consistent copy of the database (SQLite)";

fn id_of(s: Option<&String>) -> Result<u64, String> {
    s.and_then(|s| s.parse().ok()).ok_or_else(|| "give a player id (a number)".to_string())
}

fn own(db: &Db) -> Result<(), String> {
    if db.run(|c| c.lock())? {
        Ok(())
    } else {
        Err("a server is using this database: stop it first".to_string())
    }
}

pub fn run(cmd: &[String], db: &Db, players: &Players, accounts: &Accounts, sdk: &Sdk) -> Result<(), String> {
    match cmd.first().map(String::as_str) {
        Some("players") => {
            let names = accounts.list();
            println!("{:>8}  {:<24} {:>3}  {:<12} account", "id", "name", "lv", "last login");
            for id in players.ids() {
                let acc: Vec<&str> = names.iter().filter(|(_, p)| *p == id).map(|(n, _)| n.as_str()).collect();
                if let Some((name, lv, last)) = players.peek(id, |p| (p.name.clone(), p.lv, p.last_login)) {
                    println!("{id:>8}  {name:<24} {lv:>3}  {last:<12} {}", acc.join(", "));
                }
            }
            let users = sdk.list();
            println!("{} login names ({} guests)", users.len(), users.iter().filter(|u| u.2).count());
            for (name, protected) in sdk.protection() {
                println!("  {name:<24} {}", if protected { "password" } else { "open (no password)" });
            }
            Ok(())
        }
        Some("password") => {
            let name = cmd.get(1).ok_or("give the login name")?;
            if !cmd.iter().any(|a| a == "--clear") {
                return Err("add --clear: the password is taken off and the name's devices are signed out; the next password typed for the name on the login page becomes its new one".into());
            }
            own(db)?;
            if !sdk.clear_password(name) {
                return Err(format!("{name} has no password (or is not a login name)"));
            }
            println!("{name}: password removed and devices signed out. Until a new one is typed on the login page, anyone can take the name.");
            Ok(())
        }
        Some("export") => {
            let id = id_of(cmd.get(1))?;
            let json = players.peek(id, |p| serde_json::to_string_pretty(p)).ok_or(format!("no save {id}"))?.map_err(|e| e.to_string())?;
            match cmd.get(2) {
                Some(file) => std::fs::write(file, json).map_err(|e| format!("{file}: {e}")).map(|()| println!("save {id} written to {file}")),
                None => {
                    println!("{json}");
                    Ok(())
                }
            }
        }
        Some("import") => {
            let file = cmd.get(1).ok_or("give the JSON file of one save")?;
            let text = std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
            let p: Player = serde_json::from_str(&text).map_err(|e| format!("{file}: {e}"))?;
            if p.id == 0 {
                return Err(format!("{file}: the save has no id"));
            }
            own(db)?;
            let id = p.id;
            players.put(p)?;
            println!("save {id} stored");
            Ok(())
        }
        Some("delete") => {
            let id = id_of(cmd.get(1))?;
            if !cmd.iter().any(|a| a == "--yes") {
                return Err(format!("this removes save {id} for good; add --yes to go ahead"));
            }
            own(db)?;
            let had = players.delete(id)?;
            accounts.forget(id);
            println!("{}", if had { format!("save {id} and its game account removed") } else { format!("no save {id}; its game account, if any, removed") });
            Ok(())
        }
        Some("backup") => {
            let file = cmd.get(1).ok_or("give the file to write the copy to")?;
            db.run(|c| c.backup(file))?;
            println!("database copied to {file}");
            Ok(())
        }
        _ => Err(HELP.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &str) -> Vec<String> {
        s.split(' ').map(String::from).collect()
    }

    #[test]
    fn export_import_delete() {
        let db = Db::memory();
        let sdk = Sdk::open(&db).unwrap();
        let accounts = Accounts::open(&db, sdk.clone()).unwrap();
        let players = Players::open(&db).unwrap();
        players.with(100_001, |p| p.name = "Ann".into());
        let file = std::env::temp_dir().join(format!("nuc-admin-{}.json", std::process::id()));
        let f = file.to_string_lossy().to_string();
        run(&words(&format!("export 100001 {f}")), &db, &players, &accounts, &sdk).unwrap();
        let edited = std::fs::read_to_string(&file).unwrap().replace("\"Ann\"", "\"Bea\"");
        std::fs::write(&file, edited).unwrap();
        run(&words(&format!("import {f}")), &db, &players, &accounts, &sdk).unwrap();
        let _ = std::fs::remove_file(&file);
        assert_eq!(players.peek(100_001, |p| p.name.clone()).as_deref(), Some("Bea"));
        assert!(run(&words("delete 100001"), &db, &players, &accounts, &sdk).is_err(), "needs --yes");
        run(&words("delete 100001 --yes"), &db, &players, &accounts, &sdk).unwrap();
        assert!(!players.exists(100_001));
        assert!(run(&words("nonsense"), &db, &players, &accounts, &sdk).is_err());
    }
}
