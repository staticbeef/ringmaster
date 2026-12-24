//! Where every saved field lives in the database (specs/storage.md section 3): the schema of a
//! player's save, of the game accounts and of the login-page users. A field added to a saved
//! structure must be added here too; saving refuses a field it has no place for, and the test
//! at the end fills every field to prove none is lost.

use crate::db::doc::{Node, Schema, Ty, flag, int, ints, list, map, obj, opt, set, text, text_map, text_set};

fn stand_in() -> Node {
    obj(vec![
        ("id", int()),
        ("name", text()),
        ("char_pic", int()),
        ("lv", int()),
        ("title", int()),
        ("last_login", int()),
        ("week_activity", int()),
        ("activity", int()),
    ])
}

fn try_of(second: &'static str) -> Node {
    opt(obj(vec![("event", int()), (second, int()), ("sn", int())]))
}

/// One player's save: table `players` and the `player_*` tables below it.
pub fn player() -> Schema {
    let fields = vec![
        ("name", text()),
        ("char_pic", int()),
        ("lv", int()),
        ("exp", int()),
        ("money", int()),
        ("gamept_free", int()),
        ("gamept_paid", int()),
        ("newhand_step", int()),
        ("newhand_flag", int()),
        ("now_energy", int()),
        ("last_energy_rec", int()),
        ("last_femdom_rec", int()),
        ("now_femdom", int()),
        ("background", int()),
        ("home_ed_id", int()),
        ("intro", text()),
        ("bgm", int()),
        ("card_bg", int()),
        ("card_frame", int()),
        ("logindays", int()),
        ("login_day", int()),
        ("bonus_day", int()),
        ("vip_lv", int()),
        ("vip_exp", int()),
        ("vip_renew_day", int()),
        ("vip_renews", int()),
        ("first_cash", set("player_first_cash")),
        ("pay_login", map("player_pay_login", "gift_key", obj(vec![("id", int()), ("sn", int()), ("start", int()), ("day", int())]))),
        ("sp_days", map("player_sp_days", "bonus_id", int())),
        ("passes", map("player_passes", "pass_id", obj(vec![("start", int()), ("renew", int()), ("day", int()), ("last", int())]))),
        ("backs", map("player_backs", "back_id", obj(vec![("start", int()), ("days", int()), ("last", int())]))),
        ("spending", map("player_spending", "row_id", obj(vec![("since", int()), ("total", int()), ("claimed", list("player_spending_claimed", int()))]))),
        ("hexagons", map("player_hexagons", "event_id", obj(vec![("map", int()), ("now", int()), ("flags", list("player_hexagon_flags", int()))]))),
        ("bonus_month", int()),
        ("bonus_days", int()),
        ("bonus_resign", int()),
        ("created", int()),
        ("last_login", int()),
        ("teams", map("player_teams", "team_idx", list("player_team_chars", int()))),
        ("items", map("player_items", "item_id", int())),
        (
            "chars",
            map(
                "player_chars",
                "char_id",
                obj(vec![
                    ("flag", int()),
                    ("lv", int()),
                    ("exp", int()),
                    ("rank", int()),
                    ("crystal", int()),
                    ("femdom_lv", int()),
                    ("femdom_exp", int()),
                    ("potential_lv", int()),
                    ("potential_flag", int()),
                    ("style", int()),
                ]),
            ),
        ),
        ("stages", map("player_stages", "stage_id", int())),
        ("home_pics", map("player_home_pics", "event_id", int())),
        ("event_stages", map("player_event_stages", "stage_id", int())),
        ("missions", map("player_missions", "mission_id", int())),
        ("mission_claimed", set("player_mission_claimed")),
        ("event_points", map("player_event_points", "event_id", int())),
        ("event_exchanges", map("player_exchange_events", "event_id", map("player_exchanges", "exchange_id", int()))),
        ("chat_unlocks", map("player_chat_events", "event_id", list("player_chat_unlocks", int()))),
        ("board_points", map("player_board_events", "event_id", map("player_board_points", "point_id", int()))),
        ("catch_scores", map("player_catch_events", "event_id", map("player_catch_scores", "stage", int()))),
        ("catch_run", opt(obj(vec![("sn", text()), ("event", int()), ("stage", int()), ("cap", int())]))),
        ("shooting", map("player_shooting", "event_id", obj(vec![("star", int()), ("score", int())]))),
        ("shooting_try", Node::Tup(vec![Ty::Int, Ty::Text])),
        (
            "music",
            map(
                "player_music",
                "event_id",
                obj(vec![
                    ("total", int()),
                    ("best", map("player_music_best", "sheet_id", obj(vec![("score", int()), ("good", int()), ("great", int()), ("bonus", int()), ("miss", int())]))),
                    ("skills", map("player_music_skills", "skill_id", int())),
                    ("star", int()),
                ]),
            ),
        ),
        ("music_run", try_of("sheet")),
        ("sokoban", map("player_sokoban", "event_id", obj(vec![("entrances", set("player_sokoban_entrances")), ("cleared", set("player_sokoban_cleared"))]))),
        (
            "explore",
            map(
                "player_explore",
                "event_id",
                obj(vec![("pos", opt(Node::Tup(vec![Ty::Real, Ty::Real]))), ("talks", text_set("player_explore_talks")), ("branches", set("player_explore_branches"))]),
            ),
        ),
        (
            "eight_bits",
            map(
                "player_eight_bits",
                "event_id",
                obj(vec![("owned", set("player_eight_bits_owned")), ("slots", map("player_eight_bits_slots", "slot", int())), ("anim_shown", flag())]),
            ),
        ),
        ("scenario_vals", map("player_scenario_vals", "deed_id", int())),
        ("scenario_claimed", set("player_scenario_claimed")),
        ("chapter_flags", map("player_chapter_flags", "chapter_id", int())),
        ("rerun_seen", map("player_rerun_seen", "event_id", int())),
        ("box_parts", map("player_box_parts", "chapter_id", obj(vec![("count", int()), ("claimed", flag())]))),
        ("votes", map("player_vote_events", "event_id", map("player_votes", "group_id", obj(vec![("score", int()), ("pic", int())])))),
        (
            "ninebox",
            map(
                "player_ninebox_events",
                "event_id",
                map(
                    "player_ninebox",
                    "group_id",
                    obj(vec![("flag", int()), ("taken", map("player_ninebox_taken", "slot", int())), ("slots", map("player_ninebox_slots", "slot", int()))]),
                ),
            ),
        ),
        (
            "quiz",
            map(
                "player_quiz",
                "event_id",
                obj(vec![
                    ("pages", map("player_quiz_pages", "page_id", obj(vec![("now", int()), ("nodes", map("player_quiz_nodes", "node_id", int()))]))),
                    ("scores", map("player_quiz_scores", "result_kind", int())),
                    ("results", set("player_quiz_results")),
                    ("pending", opt(obj(vec![("sn", int()), ("node", int()), ("selection", int()), ("team", int())]))),
                ]),
            ),
        ),
        (
            "rowing",
            map(
                "player_rowing",
                "event_id",
                obj(vec![("best", map("player_rowing_best", "course", int())), ("passed", int()), ("played", int()), ("play_day", int()), ("reward_day", int())]),
            ),
        ),
        ("rowing_try", try_of("course")),
        ("make_item", map("player_make_item", "event_id", obj(vec![("flag", int()), ("best", int()), ("total", int())]))),
        ("make_item_try", try_of("auto")),
        ("rank_rewards", map("player_rank_rewards", "event_id", int())),
        (
            "fund",
            map(
                "player_fund",
                "event_id",
                obj(vec![
                    ("ed", int()),
                    ("found", list("player_fund_found", int())),
                    ("read", list("player_fund_read", int())),
                    ("claimed", list("player_fund_claimed", int())),
                    ("locs", map("player_fund_locs", "loc_id", obj(vec![("lv", int()), ("character", int()), ("time_idx", int()), ("end", int()), ("egg", int())]))),
                ]),
            ),
        ),
        ("buildings", map("player_building_events", "event_id", map("player_buildings", "building_id", int()))),
        (
            "item_coll",
            map(
                "player_item_coll",
                "event_id",
                obj(vec![("queue", list("player_item_coll_queue", int())), ("finished", int()), ("start", int()), ("got", map("player_item_coll_got", "item_id", int())), ("team", int())]),
            ),
        ),
        ("multi_teams", map("player_multi_teams", "stage_id", list("player_multi_team_chars", int()))),
        ("relics", map("player_relics", "relic_id", obj(vec![("progress", int()), ("prize", flag()), ("turns", list("player_relic_turns", int())), ("best", int())]))),
        ("daily_end", int()),
        ("weekly_end", int()),
        ("monthly_end", int()),
        ("stage_sn", text()),
        ("stage_id", int()),
        ("stage_team", int()),
        (
            "gacha",
            map(
                "player_gacha",
                "banner_id",
                obj(vec![
                    ("count", int()),
                    ("total", int()),
                    ("step", int()),
                    ("target", int()),
                    ("bond", int()),
                    ("pay", int()),
                    ("pay_day", int()),
                    ("end", int()),
                    ("free_day_cnt", int()),
                    ("free_day", int()),
                    ("free_total", int()),
                ]),
            ),
        ),
        (
            "roulette",
            map(
                "player_roulette",
                "group_id",
                obj(vec![
                    ("count", int()),
                    ("discount", ints(2)),
                    ("step", int()),
                    ("disks", map("player_roulette_disks", "disk_id", obj(vec![("drawn", map("player_roulette_drawn", "prize_idx", int())), ("next", list("player_roulette_next", int()))]))),
                ]),
            ),
        ),
        ("cards", map("player_cards", "card_id", obj(vec![("rank", int()), ("shard", int()), ("flag", int())]))),
        ("card_gacha", map("player_card_gacha", "contract_id", obj(vec![("count", int()), ("pity", int()), ("step", int())]))),
        ("daily_buys", obj(vec![("end", int()), ("counts", map("player_daily_buys", "buy_id", int()))])),
        ("pieces", map("player_pieces", "char_id", int())),
        ("friend_pt", int()),
        ("guild_pt", int()),
        (
            "social",
            obj(vec![
                ("friends", map("player_friends", "friend_id", int())),
                ("requests", list("player_friend_requests", int())),
                ("pt_today", int()),
                ("invited", int()),
                ("invitees", list("player_invitees", int())),
                ("invitees_month", int()),
                ("claimed", ints(4)),
            ]),
        ),
        (
            "mails",
            list(
                "player_mails",
                obj(vec![("sn", int()), ("subject", text()), ("text", text()), ("prizes", list("player_mail_prizes", ints(4))), ("received", int()), ("claimed", int())]),
            ),
        ),
        (
            "guild",
            obj(vec![
                ("membership", text()),
                ("name", text()),
                ("bulletin", text()),
                ("pic_id", int()),
                ("audited", flag()),
                ("charm_claimed", int()),
                ("charm_week", int()),
                ("members", list("player_guild_members", stand_in())),
                ("applicants", list("player_guild_applicants", stand_in())),
                ("stand_ins_made", int()),
            ]),
        ),
        (
            "house",
            obj(vec![
                ("seeded", flag()),
                ("coins", int()),
                ("mana", int()),
                ("items", map("player_house_items", "bag_id", int())),
                ("furnitures", map("player_house_furnitures", "furniture_id", int())),
                ("poses", map("player_house_poses", "pose_id", list("player_house_pose_chars", int()))),
                ("rooms", map("player_house_rooms", "room_idx", obj(vec![("char_id", int()), ("layout", list("player_house_layout", ints(5)))]))),
                ("clothes", map("player_house_clothes", "char_id", int())),
                ("hcount", int()),
                ("energy", int()),
                ("lv", int()),
                ("lv_rewarded", list("player_house_lv_rewarded", int())),
                ("favorite_room", int()),
                ("deeds", map("player_house_deeds", "deed_id", int())),
                ("claimed", set("player_house_claimed")),
                ("deeds_tracked", flag()),
            ]),
        ),
        (
            "exploration",
            obj(vec![
                ("teams", list("player_dispatch_teams", obj(vec![("idx", int()), ("room", int()), ("start", int())]))),
                ("areas", map("player_dispatch_areas", "area", obj(vec![("lv", int()), ("exp", int())]))),
            ]),
        ),
        (
            "workshop",
            obj(vec![
                ("mixes", list("player_workshop_mixes", obj(vec![("id", int()), ("idx", int()), ("target", int()), ("received", int()), ("start", int())]))),
                ("orders", list("player_workshop_orders", ints(2))),
                ("order_sn", int()),
                ("order_refresh", int()),
            ]),
        ),
        (
            "phase_packs",
            map(
                "player_phase_packs",
                "group_id",
                obj(vec![("listing", int()), ("bought", int()), ("claimed", set("player_phase_pack_claimed")), ("seen", flag()), ("mailed", flag())]),
            ),
        ),
        ("mail_got", list("player_mail_got", text())),
        ("codes_used", list("player_codes_used", text())),
        ("mail_sn", int()),
        ("mail_version", int()),
    ];
    Schema::new("players", "player_id", Some("id"), obj(fields))
}

/// Game accounts and their tokens (src/accounts.rs). One state row; passwords and tokens are
/// stored hashed.
pub fn accounts() -> Schema {
    Schema::new(
        "account_state",
        "state_id",
        None,
        obj(vec![
            ("accounts", text_map("accounts", "accname", obj(vec![("password", text()), ("id", int()), ("sdk_user", text())]))),
            ("auth_tokens", text_map("auth_tokens", "token_hash", int())),
            ("game_tokens", text_map("game_tokens", "token_hash", ints(2))),
            ("dcodes", map("device_codes", "account_player_id", text())),
            ("next_id", int()),
        ]),
    )
}

/// Login-page users (src/sdk.rs). One state row; tokens are stored hashed.
pub fn sdk() -> Schema {
    Schema::new(
        "sdk_state",
        "state_id",
        None,
        obj(vec![("users", text_map("sdk_users", "name", text())), ("tokens", text_map("sdk_tokens", "token_hash", text())), ("next_id", int()), ("guests", text_set("sdk_guests")), ("passwords", text_map("sdk_passwords", "name", text()))]),
    )
}

/// The key of the one state row of `accounts()` and `sdk()`.
pub const STATE: i64 = 1;

use std::sync::{Arc, Mutex};

use crate::db::doc::Rows;
use crate::db::Db;

/// The guard against a save field without a place in the tables. Run at every start (and by
/// the tests): the server refuses to start instead of dropping or refusing data later.
///
/// A save with every declared field filled is read as a `Player` and written out again. A field
/// the declaration has but the save lacks is gone after that step; a field the save has but
/// the declaration lacks appears in it. Either way the two differ and the field is named.
pub fn check_player_schema() -> Result<(), String> {
    fn diff(path: &str, a: &serde_json::Value, b: &serde_json::Value, out: &mut Vec<String>) {
        match (a, b) {
            (serde_json::Value::Object(x), serde_json::Value::Object(y)) => {
                for k in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                    match (x.get(k), y.get(k)) {
                        (Some(p), Some(q)) => diff(&format!("{path}.{k}"), p, q, out),
                        (Some(_), None) => out.push(format!("{path}.{k} is declared in src/store.rs but is not a field of the save")),
                        _ => out.push(format!("{path}.{k} is a field of the save without a line in src/store.rs")),
                    }
                }
            }
            (serde_json::Value::Array(x), serde_json::Value::Array(y)) if x.len() == y.len() => {
                for (p, q) in x.iter().zip(y).take(1) {
                    diff(path, p, q, out);
                }
            }
            _ if a != b => out.push(format!("{path} is declared with another type than the save has")),
            _ => {}
        }
    }
    let s = player();
    let mut filled = s.sample();
    filled["guild"]["membership"] = "local".into();
    // the id is the key of every table, not a column of its own
    filled["id"] = 1.into();
    let typed: crate::player::Player =
        serde_json::from_value(filled.clone()).map_err(|e| format!("src/store.rs does not match the save's types: {e}"))?;
    let back = serde_json::to_value(&typed).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    diff("player", &filled, &back, &mut out);
    out.dedup();
    if !out.is_empty() {
        return Err(out.join("\n"));
    }
    s.rows(1, &back)?;
    s.rows(1, &serde_json::to_value(crate::player::Player::default()).map_err(|e| e.to_string())?)?;
    Ok(())
}

/// One saved structure kept whole in memory and written through to its tables on every change
/// (the account and login-page stores).
#[derive(Clone)]
pub struct Saved {
    db: Db,
    schema: Arc<Schema>,
    last: Arc<Mutex<Option<Rows>>>,
}

impl Saved {
    pub fn open(db: &Db, schema: Schema) -> Result<Saved, String> {
        db.run(|c| schema.ensure(c))?;
        Ok(Saved { db: db.clone(), schema: Arc::new(schema), last: Arc::default() })
    }

    pub fn load<T: serde::de::DeserializeOwned + Default>(&self) -> Result<T, String> {
        let rows = self.db.run(|c| self.schema.load(c, STATE))?;
        let v = match rows.as_ref().and_then(|r| self.schema.value(STATE, r)) {
            Some(v) => serde_json::from_value(v).map_err(|e| format!("{}: {e}", self.schema.tables[0].name))?,
            None => T::default(),
        };
        *self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = rows;
        Ok(v)
    }

    /// Writes what changed. A failure is logged and fails the running request (503), and `v`
    /// is put back to what the database holds, so a change the client was told had failed is
    /// not written later with someone else's.
    pub fn save<T: serde::Serialize + serde::de::DeserializeOwned + Default>(&self, v: &mut T) {
        let mut last = self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let r = serde_json::to_value(&*v).map_err(|e| e.to_string()).and_then(|v| self.schema.rows(STATE, &v)).and_then(|new| {
            self.db.tx(|c| self.schema.write(c, last.as_ref(), &new))?;
            *last = Some(new);
            Ok(())
        });
        if let Err(e) = r {
            println!("database: {} not stored: {e}", self.schema.tables[0].name);
            crate::db::mark_failed();
            *v = last
                .as_ref()
                .and_then(|rows| self.schema.value(STATE, rows))
                .and_then(|value| serde_json::from_value(value).ok())
                .unwrap_or_default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_schemas_are_well_formed() {
        let p = player();
        assert!(p.tables.len() > 90, "{} tables", p.tables.len());
        assert_eq!(p.tables[0].name, "players");
        assert_eq!(accounts().tables.len(), 5);
        assert_eq!(sdk().tables.len(), 5);
    }

    /// Fills every declared field, reads the result as a real save and writes it out again. A
    /// field of `Player` (or of a structure inside it) that the schema lacks would be refused
    /// by `rows`; a field the schema has but the save lacks would be gone after the typed step.
    #[test]
    fn the_start_up_check_passes() {
        check_player_schema().unwrap();
    }

    #[test]
    fn every_save_field_has_a_place() {
        let s = player();
        let mut filled = s.sample();
        filled["guild"]["membership"] = "local".into();
        filled["id"] = 77.into();
        let typed: crate::player::Player = serde_json::from_value(filled.clone()).expect("the schema matches the save's types");
        let back = serde_json::to_value(&typed).unwrap();
        assert_eq!(back, filled, "a declared field is not a field of the save");
        let db = Db::memory();
        db.run(|c| s.ensure(c)).unwrap();
        let rows = s.rows(77, &back).expect("every field of the save is declared");
        db.tx(|c| s.write(c, None, &rows)).unwrap();
        let loaded = db.run(|c| s.load(c, 77)).unwrap().unwrap();
        assert_eq!(s.value(77, &loaded).unwrap(), back);
        // and a default save, which carries every field name with its empty value
        let empty = serde_json::to_value(crate::player::Player::default()).unwrap();
        let rows = s.rows(0, &empty).expect("every field of the save is declared");
        assert_eq!(s.value(0, &rows).unwrap(), empty);
    }

    #[test]
    fn account_and_login_stores_come_back() {
        let db = Db::memory();
        for schema in [accounts(), sdk()] {
            let saved = Saved::open(&db, schema).unwrap();
            let v = saved.schema.sample();
            let mut v = v;
            saved.save(&mut v);
            assert_eq!(saved.load::<serde_json::Value>().unwrap(), v);
        }
    }

    #[test]
    fn a_failed_write_is_undone_in_memory() {
        let db = Db::memory();
        let saved = Saved::open(&db, sdk()).unwrap();
        let mut v = saved.schema.sample();
        saved.save(&mut v);
        let stored = v.clone();
        db.run(|c| c.batch("ALTER TABLE \"sdk_users\" RENAME TO \"gone\"")).unwrap();
        v["users"]["late"] = "99".into();
        saved.save(&mut v);
        assert_eq!(v, stored, "the change that could not be written is gone");
        db.run(|c| c.batch("ALTER TABLE \"gone\" RENAME TO \"sdk_users\"")).unwrap();
        v["users"]["next"] = "100".into();
        saved.save(&mut v);
        let back = saved.load::<serde_json::Value>().unwrap();
        assert!(back["users"].get("late").is_none() && back["users"]["next"] == "100");
    }
}
