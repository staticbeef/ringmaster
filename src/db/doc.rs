//! Saves as tables (specs/storage.md section 3). A `Schema` says, field by field, which table and
//! column each part of a saved structure lives in. From that one description come the tables,
//! the rows of a save, the save rebuilt from its rows, and the writes for what changed.
//!
//! A field of the saved structure that the schema does not name is an error, never dropped.

use std::collections::BTreeMap;

use serde_json::{Map as JMap, Number, Value};

use super::{Conn, Val};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ty {
    Int,
    Text,
    Real,
    /// stored as 0 or 1
    Bool,
}

pub enum Node {
    /// one column
    S(Ty),
    /// a structure: its fields are columns of the current row, named `<field>_<inner field>`
    Obj(Vec<(&'static str, Node)>),
    /// an optional value: a `<name>_set` column says whether it is there
    Opt(Box<Node>),
    /// a tuple or fixed array: columns `<name>_0`, `<name>_1`, ...
    Tup(Vec<Ty>),
    /// a map: one row per entry in `table`, keyed by the columns so far plus `key`
    Map { table: &'static str, key: &'static str, kty: Ty, val: Box<Node> },
    /// a list: one row per element in `table`, keyed by the columns so far plus `pos` (`pos2`
    /// for a list inside a list)
    List { table: &'static str, val: Box<Node> },
    /// a set: one row per member in `table`, keyed by the columns so far plus `value`
    Set { table: &'static str, ty: Ty },
}

pub fn int() -> Node {
    Node::S(Ty::Int)
}
pub fn text() -> Node {
    Node::S(Ty::Text)
}
pub fn flag() -> Node {
    Node::S(Ty::Bool)
}
pub fn obj(fields: Vec<(&'static str, Node)>) -> Node {
    Node::Obj(fields)
}
pub fn opt(n: Node) -> Node {
    Node::Opt(Box::new(n))
}
pub fn ints(n: usize) -> Node {
    Node::Tup(vec![Ty::Int; n])
}
pub fn map(table: &'static str, key: &'static str, val: Node) -> Node {
    Node::Map { table, key, kty: Ty::Int, val: Box::new(val) }
}
pub fn text_map(table: &'static str, key: &'static str, val: Node) -> Node {
    Node::Map { table, key, kty: Ty::Text, val: Box::new(val) }
}
pub fn list(table: &'static str, val: Node) -> Node {
    Node::List { table, val: Box::new(val) }
}
pub fn set(table: &'static str) -> Node {
    Node::Set { table, ty: Ty::Int }
}
pub fn text_set(table: &'static str) -> Node {
    Node::Set { table, ty: Ty::Text }
}

#[derive(Debug)]
pub struct Table {
    pub name: &'static str,
    pub keys: Vec<(String, Ty)>,
    pub cols: Vec<(String, Ty)>,
}

/// table -> key columns -> value columns
pub type Rows = BTreeMap<&'static str, BTreeMap<Vec<Val>, Vec<Val>>>;

pub struct Schema {
    root: &'static str,
    root_key: &'static str,
    /// the field of the structure that repeats the root key (a player's `id`), if any
    id_field: Option<&'static str>,
    node: Node,
    /// the root table first
    pub tables: Vec<Table>,
}

fn join(prefix: &str, name: &str) -> String {
    if prefix.is_empty() { name.to_string() } else { format!("{prefix}_{name}") }
}

/// The columns a node puts into its own row, in the order `put` fills them.
fn cols(n: &Node, prefix: &str, out: &mut Vec<(String, Ty)>) {
    match n {
        Node::S(t) => out.push((prefix.to_string(), *t)),
        Node::Tup(ts) => out.extend(ts.iter().enumerate().map(|(i, t)| (format!("{prefix}_{i}"), *t))),
        Node::Opt(inner) => {
            out.push((format!("{prefix}_set"), Ty::Bool));
            cols(inner, prefix, out);
        }
        Node::Obj(fs) => fs.iter().for_each(|(name, c)| cols(c, &join(prefix, name), out)),
        Node::Map { .. } | Node::List { .. } | Node::Set { .. } => {}
    }
}

/// The column prefix of a map or list value: its fields directly, or `value`.
fn val_prefix(n: &Node) -> &'static str {
    if matches!(n, Node::Obj(_)) { "" } else { "value" }
}

fn tables(n: &Node, keys: &[(String, Ty)], out: &mut Vec<Table>) {
    let child = |name: &'static str, key: &str, kty: Ty, val: Option<&Node>, out: &mut Vec<Table>| {
        let mut k = keys.to_vec();
        // a list inside a list: the inner position is `pos2`
        let taken = keys.iter().filter(|(n, _)| n.trim_end_matches(char::is_numeric) == key).count();
        k.push((if taken == 0 { key.to_string() } else { format!("{key}{}", taken + 1) }, kty));
        let mut c = Vec::new();
        if let Some(v) = val {
            cols(v, val_prefix(v), &mut c);
        }
        out.push(Table { name, keys: k.clone(), cols: c });
        if let Some(v) = val {
            tables(v, &k, out);
        }
    };
    match n {
        Node::S(_) | Node::Tup(_) => {}
        Node::Opt(inner) => tables(inner, keys, out),
        Node::Obj(fs) => fs.iter().for_each(|(_, c)| tables(c, keys, out)),
        Node::Map { table, key, kty, val } => child(table, key, *kty, Some(val), out),
        Node::List { table, val } => child(table, "pos", Ty::Int, Some(val), out),
        Node::Set { table, ty } => child(table, "value", *ty, None, out),
    }
}

fn default(t: Ty) -> Val {
    match t {
        Ty::Int | Ty::Bool => Val::Int(0),
        Ty::Text => Val::Text(String::new()),
        Ty::Real => Val::Real(0.0),
    }
}

fn to_val(t: Ty, v: Option<&Value>, path: &str) -> Result<Val, String> {
    let bad = || format!("{path}: {} does not fit a {t:?} column", v.map(|v| v.to_string()).unwrap_or_default());
    Ok(match (t, v) {
        (_, None | Some(Value::Null)) => default(t),
        (Ty::Int, Some(Value::Number(n))) => match (n.as_i64(), n.as_u64()) {
            (Some(i), _) => Val::Int(i),
            (None, Some(u)) => Val::Int(i64::try_from(u).map_err(|_| bad())?),
            _ => return Err(bad()),
        },
        (Ty::Bool, Some(Value::Bool(b))) => Val::Int((*b).into()),
        (Ty::Text, Some(Value::String(s))) => Val::Text(s.clone()),
        (Ty::Real, Some(Value::Number(n))) => Val::Real(n.as_f64().ok_or_else(bad)?),
        _ => return Err(bad()),
    })
}

fn key_val(t: Ty, k: &str, path: &str) -> Result<Val, String> {
    match t {
        Ty::Text => Ok(Val::Text(k.to_string())),
        _ => k.parse().map(Val::Int).map_err(|_| format!("{path}: key {k} is not a number")),
    }
}

fn to_json(t: Ty, v: &Val) -> Value {
    match (t, v) {
        (Ty::Bool, Val::Int(i)) => Value::Bool(*i != 0),
        (Ty::Int, Val::Int(i)) => Value::Number((*i).into()),
        (Ty::Real, Val::Real(f)) => Number::from_f64(*f).map_or(Value::Null, Value::Number),
        (Ty::Real, Val::Int(i)) => Number::from_f64(*i as f64).map_or(Value::Null, Value::Number),
        (Ty::Text, Val::Text(s)) => Value::String(s.clone()),
        (Ty::Text, _) => Value::String(String::new()),
        (Ty::Bool, _) => Value::Bool(false),
        _ => Value::Number(0.into()),
    }
}

/// Fills `row` with the node's own columns and adds the rows of every table below it.
fn put(n: &Node, v: Option<&Value>, row: &mut Vec<Val>, keys: &[Val], rows: &mut Rows, path: &str) -> Result<(), String> {
    let v = v.filter(|v| !v.is_null());
    let child = |table: &'static str, key: Val, val: Option<(&Node, &Value)>, sub: String, rows: &mut Rows| -> Result<(), String> {
        let mut k = keys.to_vec();
        k.push(key);
        let mut r = Vec::new();
        if let Some((node, value)) = val {
            put(node, Some(value), &mut r, &k, rows, &sub)?;
        }
        if rows.entry(table).or_default().insert(k, r).is_some() {
            return Err(format!("{sub}: two entries with one key"));
        }
        Ok(())
    };
    match n {
        Node::S(t) => row.push(to_val(*t, v, path)?),
        Node::Tup(ts) => {
            let items = match v {
                None => None,
                Some(Value::Array(a)) if a.len() == ts.len() => Some(a),
                Some(_) => return Err(format!("{path}: expected {} values", ts.len())),
            };
            for (i, t) in ts.iter().enumerate() {
                row.push(to_val(*t, items.map(|a| &a[i]), path)?);
            }
        }
        Node::Opt(inner) => {
            row.push(Val::Int(v.is_some().into()));
            put(inner, v, row, keys, rows, path)?;
        }
        Node::Obj(fs) => {
            let o = match v {
                None => None,
                Some(Value::Object(o)) => Some(o),
                Some(_) => return Err(format!("{path}: expected a structure")),
            };
            if let Some(o) = o {
                if let Some(k) = o.keys().find(|k| !fs.iter().any(|(name, _)| name == k)) {
                    return Err(format!("{path}.{k}: this field has no place in the database schema"));
                }
            }
            for (name, c) in fs {
                put(c, o.and_then(|o| o.get(*name)), row, keys, rows, &format!("{path}.{name}"))?;
            }
        }
        Node::Map { table, kty, val, .. } => match v {
            None => {}
            Some(Value::Object(o)) => {
                for (k, x) in o {
                    let sub = format!("{path}[{k}]");
                    child(table, key_val(*kty, k, &sub)?, Some((val, x)), sub, rows)?;
                }
            }
            Some(_) => return Err(format!("{path}: expected a map")),
        },
        Node::List { table, val } => match v {
            None => {}
            Some(Value::Array(a)) => {
                for (i, x) in a.iter().enumerate() {
                    child(table, Val::Int(i as i64), Some((val, x)), format!("{path}[{i}]"), rows)?;
                }
            }
            Some(_) => return Err(format!("{path}: expected a list")),
        },
        Node::Set { table, ty } => match v {
            None => {}
            Some(Value::Array(a)) => {
                for x in a {
                    child(table, to_val(*ty, Some(x), path)?, None, path.to_string(), rows)?;
                }
            }
            Some(_) => return Err(format!("{path}: expected a set")),
        },
    }
    Ok(())
}

/// The rows of `table` right below `keys`, in key order.
fn below<'a>(rows: &'a Rows, table: &str, keys: &'a [Val]) -> impl Iterator<Item = (&'a Vec<Val>, &'a Vec<Val>)> {
    rows.get(table)
        .into_iter()
        .flat_map(move |t| t.range(keys.to_vec()..))
        .take_while(move |(k, _)| k.starts_with(keys))
        .filter(move |(k, _)| k.len() == keys.len() + 1)
}

/// The reverse of `put`: takes the node's columns from `row` and its tables from `rows`.
fn get(n: &Node, row: &mut std::slice::Iter<Val>, keys: &[Val], rows: &Rows) -> Value {
    let mut next = |t: Ty| row.next().map_or_else(|| to_json(t, &default(t)), |v| to_json(t, v));
    match n {
        Node::S(t) => next(*t),
        Node::Tup(ts) => Value::Array(ts.iter().map(|t| next(*t)).collect()),
        Node::Opt(inner) => {
            let there = next(Ty::Bool) == Value::Bool(true);
            let v = get(inner, row, keys, rows);
            if there { v } else { Value::Null }
        }
        Node::Obj(fs) => Value::Object(fs.iter().map(|(name, c)| (name.to_string(), get(c, row, keys, rows))).collect()),
        Node::Map { table, val, .. } => {
            let mut o = JMap::new();
            for (k, r) in below(rows, table, keys) {
                let name = match k.last() {
                    Some(Val::Int(i)) => i.to_string(),
                    Some(Val::Text(s)) => s.clone(),
                    _ => continue,
                };
                o.insert(name, get(val, &mut r.iter(), k, rows));
            }
            Value::Object(o)
        }
        Node::List { table, val } => Value::Array(below(rows, table, keys).map(|(k, r)| get(val, &mut r.iter(), k, rows)).collect()),
        Node::Set { table, ty } => Value::Array(below(rows, table, keys).filter_map(|(k, _)| k.last().map(|v| to_json(*ty, v))).collect()),
    }
}

fn sql_type(t: Ty) -> &'static str {
    match t {
        Ty::Int | Ty::Bool => "BIGINT NOT NULL DEFAULT 0",
        Ty::Text => "TEXT NOT NULL DEFAULT ''",
        Ty::Real => "DOUBLE PRECISION NOT NULL DEFAULT 0",
    }
}

fn names<'a>(cols: impl Iterator<Item = &'a (String, Ty)>) -> Vec<String> {
    cols.map(|(n, _)| format!("\"{n}\"")).collect()
}

impl Schema {
    /// `node` must be an `Obj`: the saved structure. `id_field` names the field that holds the
    /// root key itself.
    pub fn new(root: &'static str, root_key: &'static str, id_field: Option<&'static str>, node: Node) -> Schema {
        let keys = vec![(root_key.to_string(), Ty::Int)];
        let mut c = Vec::new();
        cols(&node, "", &mut c);
        let mut t = vec![Table { name: root, keys: keys.clone(), cols: c }];
        tables(&node, &keys, &mut t);
        for (i, a) in t.iter().enumerate() {
            assert!(!t[..i].iter().any(|b| b.name == a.name), "table {} is declared twice", a.name);
            let all: Vec<&String> = a.keys.iter().chain(&a.cols).map(|(n, _)| n).collect();
            for (j, n) in all.iter().enumerate() {
                assert!(!all[..j].contains(n), "table {} has two columns named {n}", a.name);
            }
        }
        Schema { root, root_key, id_field, node, tables: t }
    }

    /// The rows of one saved structure. Every table is present, empty or not.
    pub fn rows(&self, id: i64, value: &Value) -> Result<Rows, String> {
        let mut value = value.clone();
        if let (Some(f), Some(o)) = (self.id_field, value.as_object_mut()) {
            o.remove(f);
        }
        let mut rows: Rows = self.tables.iter().map(|t| (t.name, BTreeMap::new())).collect();
        let keys = vec![Val::Int(id)];
        let mut row = Vec::new();
        put(&self.node, Some(&value), &mut row, &keys, &mut rows, self.root)?;
        rows.entry(self.root).or_default().insert(keys, row);
        Ok(rows)
    }

    /// The saved structure of `id` rebuilt from its rows; None when it has no root row.
    pub fn value(&self, id: i64, rows: &Rows) -> Option<Value> {
        let keys = vec![Val::Int(id)];
        let row = rows.get(self.root)?.get(&keys)?;
        let mut v = get(&self.node, &mut row.iter(), &keys, rows);
        if let (Some(f), Some(o)) = (self.id_field, v.as_object_mut()) {
            o.insert(f.to_string(), Value::Number(id.into()));
        }
        Some(v)
    }

    /// A structure with every field filled and two entries in every map, list and set: material
    /// for the check that each declared field survives the tables.
    pub fn sample(&self) -> Value {
        fn scalar(t: Ty, n: &mut i64) -> Value {
            *n += 1;
            match t {
                Ty::Int => Value::Number((*n).into()),
                Ty::Bool => Value::Bool(true),
                Ty::Text => Value::String(format!("t{n}")),
                Ty::Real => Number::from_f64(*n as f64 + 0.5).map(Value::Number).unwrap(),
            }
        }
        fn fill(n: &Node, i: &mut i64) -> Value {
            match n {
                Node::S(t) => scalar(*t, i),
                Node::Tup(ts) => Value::Array(ts.iter().map(|t| scalar(*t, i)).collect()),
                Node::Opt(inner) => fill(inner, i),
                Node::Obj(fs) => Value::Object(fs.iter().map(|(name, c)| (name.to_string(), fill(c, i))).collect()),
                Node::Map { kty, val, .. } => Value::Object(
                    (0..2)
                        .map(|k| (if *kty == Ty::Text { format!("k{k}") } else { (k + 1).to_string() }, fill(val, i)))
                        .collect(),
                ),
                Node::List { val, .. } => Value::Array((0..2).map(|_| fill(val, i)).collect()),
                Node::Set { ty, .. } => Value::Array((0..2).map(|_| scalar(*ty, i)).collect()),
            }
        }
        fill(&self.node, &mut 0)
    }

    /// Makes the tables, and adds any column a newer server declares.
    pub fn ensure(&self, c: &mut dyn Conn) -> Result<(), String> {
        for t in &self.tables {
            let have = c.columns(t.name)?;
            if have.is_empty() {
                let mut defs: Vec<String> = t.keys.iter().chain(&t.cols).map(|(n, ty)| format!("\"{n}\" {}", sql_type(*ty))).collect();
                defs.push(format!("PRIMARY KEY ({})", names(t.keys.iter()).join(", ")));
                if t.name != self.root {
                    defs.push(format!("FOREIGN KEY (\"{k}\") REFERENCES \"{}\" (\"{k}\") ON DELETE CASCADE", self.root, k = self.root_key));
                }
                c.batch(&format!("CREATE TABLE \"{}\" ({})", t.name, defs.join(", ")))?;
                continue;
            }
            for (n, ty) in t.keys.iter().chain(&t.cols) {
                if !have.contains(n) {
                    println!("database: adding column {}.{n}", t.name);
                    c.batch(&format!("ALTER TABLE \"{}\" ADD COLUMN \"{n}\" {}", t.name, sql_type(*ty)))?;
                }
            }
        }
        Ok(())
    }

    /// Every row of `id`; None when it has no root row.
    pub fn load(&self, c: &mut dyn Conn, id: i64) -> Result<Option<Rows>, String> {
        let mut rows = Rows::new();
        for t in &self.tables {
            let sql = format!(
                "SELECT {} FROM \"{}\" WHERE \"{}\" = $1",
                names(t.keys.iter().chain(&t.cols)).join(", "),
                t.name,
                self.root_key
            );
            let mut out = BTreeMap::new();
            for mut r in c.query(&sql, &[Val::Int(id)])? {
                let vals = r.split_off(t.keys.len());
                out.insert(r, vals);
            }
            if t.name == self.root && out.is_empty() {
                return Ok(None);
            }
            rows.insert(t.name, out);
        }
        Ok(Some(rows))
    }

    /// Writes what differs between `old` and `new`; returns the rows written and deleted.
    pub fn write(&self, c: &mut dyn Conn, old: Option<&Rows>, new: &Rows) -> Result<(u64, u64), String> {
        let empty = BTreeMap::new();
        let (mut put, mut del) = (0, 0);
        for t in &self.tables {
            let was = old.and_then(|o| o.get(t.name)).unwrap_or(&empty);
            let now = new.get(t.name).unwrap_or(&empty);
            let all = names(t.keys.iter().chain(&t.cols));
            let marks: Vec<String> = (1..=all.len()).map(|i| format!("${i}")).collect();
            let keys = names(t.keys.iter()).join(", ");
            let on = if t.cols.is_empty() {
                "DO NOTHING".to_string()
            } else {
                format!("DO UPDATE SET {}", names(t.cols.iter()).iter().map(|n| format!("{n} = excluded.{n}")).collect::<Vec<_>>().join(", "))
            };
            let sql = format!("INSERT INTO \"{}\" ({}) VALUES ({}) ON CONFLICT ({keys}) DO {}", t.name, all.join(", "), marks.join(", "), &on[3..]);
            for (k, v) in now {
                if was.get(k) != Some(v) {
                    let p: Vec<Val> = k.iter().chain(v).cloned().collect();
                    c.exec(&sql, &p)?;
                    put += 1;
                }
            }
        }
        for t in self.tables.iter().rev() {
            let was = old.and_then(|o| o.get(t.name)).unwrap_or(&empty);
            let now = new.get(t.name).unwrap_or(&empty);
            let cond: Vec<String> = t.keys.iter().enumerate().map(|(i, (n, _))| format!("\"{n}\" = ${}", i + 1)).collect();
            let sql = format!("DELETE FROM \"{}\" WHERE {}", t.name, cond.join(" AND "));
            for k in was.keys().filter(|k| !now.contains_key(*k)) {
                c.exec(&sql, k)?;
                del += 1;
            }
        }
        Ok((put, del))
    }

    /// Removes `id` and everything below it.
    pub fn delete(&self, c: &mut dyn Conn, id: i64) -> Result<u64, String> {
        c.exec(&format!("DELETE FROM \"{}\" WHERE \"{}\" = $1", self.root, self.root_key), &[Val::Int(id)])
    }

    /// The ids that have a root row.
    pub fn ids(&self, c: &mut dyn Conn) -> Result<Vec<i64>, String> {
        let rows = c.query(&format!("SELECT \"{k}\" FROM \"{}\" ORDER BY \"{k}\"", self.root, k = self.root_key), &[])?;
        Ok(rows.into_iter().filter_map(|r| match r.first() { Some(Val::Int(i)) => Some(*i), _ => None }).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use serde_json::json;

    fn schema() -> Schema {
        Schema::new(
            "things",
            "thing_id",
            Some("id"),
            obj(vec![
                ("name", text()),
                ("on", flag()),
                ("pos", opt(Node::Tup(vec![Ty::Real, Ty::Real]))),
                ("run", opt(obj(vec![("sn", text()), ("end", int())]))),
                ("pair", Node::Tup(vec![Ty::Int, Ty::Text])),
                ("inner", obj(vec![("level", int()), ("tags", text_set("thing_tags"))])),
                ("items", map("thing_items", "item_id", int())),
                ("events", map("thing_events", "event_id", obj(vec![("score", int()), ("nodes", map("thing_event_nodes", "node_id", int())), ("turns", list("thing_event_turns", int()))]))),
                ("empty", map("thing_empty", "k", map("thing_empty_in", "k2", int()))),
                ("layout", list("thing_layout", ints(3))),
            ]),
        )
    }

    fn sample() -> Value {
        json!({
            "id": 7, "name": "a", "on": true, "pos": [1.5, -2.25], "run": null, "pair": [3, "x"],
            "inner": {"level": 4, "tags": ["b", "c"]},
            "items": {"1": 10, "20": 5},
            "events": {"142": {"score": 9, "nodes": {"1": 1, "2": 0}, "turns": [3, 1, 2]}, "9": {"score": 0, "nodes": {}, "turns": []}},
            "empty": {"5": {}},
            "layout": [[1, -2, 3], [4, 5, 6]],
        })
    }

    #[test]
    fn a_structure_comes_back_the_same() {
        let s = schema();
        let rows = s.rows(7, &sample()).unwrap();
        assert_eq!(s.value(7, &rows).unwrap(), sample());
        assert_eq!(rows["thing_event_nodes"].len(), 2);
        assert_eq!(s.tables.iter().find(|t| t.name == "thing_event_turns").unwrap().keys.len(), 3);
    }

    #[test]
    fn an_unknown_field_is_refused() {
        let mut v = sample();
        v["inner"]["extra"] = json!(1);
        assert!(schema().rows(7, &v).unwrap_err().contains("inner.extra"));
    }

    #[test]
    fn only_what_changed_is_written() {
        let (s, db) = (schema(), Db::memory());
        db.run(|c| s.ensure(c)).unwrap();
        db.run(|c| s.ensure(c)).unwrap();
        let first = s.rows(7, &sample()).unwrap();
        db.tx(|c| s.write(c, None, &first)).unwrap();
        let mut v = sample();
        v["items"]["1"] = json!(11);
        v["items"].as_object_mut().unwrap().remove("20");
        v["events"]["142"]["turns"] = json!([3, 1]);
        v["run"] = json!({"sn": "s", "end": 5});
        let second = s.rows(7, &v).unwrap();
        // the root row and one item changed; one item and one turn went away
        assert_eq!(db.tx(|c| s.write(c, Some(&first), &second)).unwrap(), (2, 2));
        let loaded = db.run(|c| s.load(c, 7)).unwrap().unwrap();
        assert_eq!(loaded, second);
        assert_eq!(s.value(7, &loaded).unwrap(), v);
        assert!(db.run(|c| s.load(c, 8)).unwrap().is_none());
        assert_eq!(db.run(|c| s.ids(c)).unwrap(), vec![7]);
        assert_eq!(db.tx(|c| s.delete(c, 7)).unwrap(), 1);
        assert!(db.run(|c| c.query(r#"SELECT * FROM "thing_event_turns""#, &[])).unwrap().is_empty());
    }

    #[test]
    fn a_new_column_is_added_to_an_old_table() {
        let db = Db::memory();
        let old = Schema::new("things", "thing_id", None, obj(vec![("name", text())]));
        db.run(|c| old.ensure(c)).unwrap();
        db.tx(|c| old.write(c, None, &old.rows(1, &json!({"name": "a"})).unwrap())).unwrap();
        let new = Schema::new("things", "thing_id", None, obj(vec![("name", text()), ("level", int())]));
        db.run(|c| new.ensure(c)).unwrap();
        let v = new.value(1, &db.run(|c| new.load(c, 1)).unwrap().unwrap()).unwrap();
        assert_eq!(v, json!({"name": "a", "level": 0}));
    }
}
