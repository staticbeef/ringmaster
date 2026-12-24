//! The quiz event (`EEventType` 11, `UI_Quiz`; specs/quiz.md). A board of nodes on up to three
//! pages; each node costs the event's item to step on and holds one QuestionBank entry: a reward,
//! a battle, a trivia question (one right answer, a smaller reward for the others), a personality
//! question (each answer adds to one result kind's score), a story, the step to the next page or
//! the finish. At the finish the result is the kind with the highest score; the quiz can be
//! answered again (`re_quiz`) to get the other results.
//!
//! Quiz_C holds one event (85 in 5.6.0, a sub-event of box event 84). The client picks nothing at
//! random: every question and answer is fixed by the tables, and the client sends the node and the
//! answer it chose. The server keeps the cleared nodes, the scores and the results seen.
//!
//! Local rule: the step item is kept full while the event runs (`shop::top_up`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{self, decode, fail, ok};
use crate::pb::{model, stage};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::{Rd, Reward};

/// Node kinds (`UI_Quiz.QUIZ_KIND_*`): 1 start, 2 battle, 3 reward, 4 trivia question (the answer
/// with `pram` 1 is right), 5 personality question (the answer adds `pram` to the score of result
/// kind `answerType`), 6 next page, 7 story, 255 finish.
pub const START: u32 = 1;
pub const BATTLE: u32 = 2;
pub const QUESTION: u32 = 5;
pub const FINISH: u32 = 255;
/// `answerType` of a battle answer: `pram` is the Battle id
pub const BATTLE_ANSWER: u32 = 250;
/// `answerType` of the hidden answer (`TQuizAnswerData.IsShow`), and its result
pub const SECRET: u32 = 101;

/// One QuestionBank answer (`TQuizAnswerData`).
#[derive(Clone)]
pub struct Answer {
    pub id: u32,
    /// `answerType`: a result kind (question), 250 (battle), 101 (hidden answer) or 0
    pub kind: u32,
    /// `pram`: score added (question), 1 = the right answer (trivia), Battle id (battle)
    pub pram: u32,
    pub reward: Reward,
}

/// A node of a page (`TQuinNodeData`) with its QuestionBank entry (the question id is the node id).
#[derive(Clone)]
pub struct Node {
    pub id: u32,
    pub kind: u32,
    /// step items it takes (`needItemCount`)
    pub need: u32,
    pub answers: Vec<Answer>,
}

/// A page (`TQuizPageData`).
#[derive(Clone)]
pub struct Page {
    pub id: u32,
    /// the page and node that open this one (0 for the first page)
    pub pre_page: u32,
    pub pre_point: u32,
    /// the power the battles of this page are shown with, and their enemy level and rarity
    pub power: u32,
    pub battle_lv: u32,
    pub battle_rare: u32,
    /// when the page opens (table time; a rerun moves it with the event)
    pub start: i64,
    pub nodes: BTreeMap<u32, Node>,
}

/// Quiz_C and QuestionBank_C.
pub struct Quiz {
    pub event: u32,
    /// the step item (`useItemId`)
    pub item: u32,
    /// result ids (`quizResultDic`): 1 to 3 and the hidden 101
    pub results: Vec<u32>,
    pub pages: BTreeMap<u32, Page>,
}

impl Quiz {
    pub fn node(&self, id: u32) -> Option<(&Page, &Node)> {
        self.pages.values().find_map(|p| p.nodes.get(&id).map(|n| (p, n)))
    }
    /// The finish node (`quizFinishNodeId`, kind 255).
    pub fn finish(&self) -> Option<u32> {
        self.pages.values().flat_map(|p| p.nodes.values()).find(|n| n.kind == FINISH).map(|n| n.id)
    }
    /// The question nodes in table order (`quizQuestionList`), the questions of a re-quiz.
    pub fn questions(&self) -> Vec<u32> {
        self.pages.values().flat_map(|p| p.nodes.values()).filter(|n| n.kind == QUESTION).map(|n| n.id).collect()
    }
}

/// What the player has done in one quiz event.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rec {
    /// opened pages: page id -> where the player stands and the cleared nodes
    pub pages: BTreeMap<u32, PageRec>,
    /// result kind -> score (`quizScore`)
    pub scores: BTreeMap<u32, u32>,
    /// results reached (`quizLastResult`)
    pub results: BTreeSet<u32>,
    /// the node started and not yet ended (`stage/quiz_event/node`)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<Pending>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PageRec {
    /// `now_node`: the node the player stands on
    pub now: u32,
    /// cleared node -> the answer taken (0 for a node without answers)
    pub nodes: BTreeMap<u32, u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pending {
    pub sn: i64,
    pub node: u32,
    pub selection: u32,
    pub team: u32,
}

static DATA: OnceLock<Option<Quiz>> = OnceLock::new();

/// The tables as loaded at start-up; unit tests read `../local/tables` (nothing if missing).
fn data() -> Option<&'static Quiz> {
    DATA.get_or_init(|| {
        #[cfg(test)]
        if let Ok(q) = read(Path::new("../local/tables")) {
            return Some(q);
        }
        None
    })
    .as_ref()
}

pub fn load(dir: &Path) {
    let q = match read(dir) {
        Ok(q) => {
            let pages: Vec<_> = q.pages.values().map(|p| (p.id, p.nodes.len(), p.power, p.battle_lv, p.battle_rare)).collect();
            crate::detail!(
                "quiz event: {} with step item {}, results {:?}, pages (id, nodes, battle power, level, rarity) {pages:?}, {} questions, finish node {:?}",
                q.event,
                q.item,
                q.results,
                q.questions().len(),
                q.finish()
            );
            Some(q)
        }
        Err(e) => {
            crate::detail!("quiz event: not loaded ({e})");
            None
        }
    };
    let _ = DATA.set(q);
}

fn read(dir: &Path) -> Result<Quiz, String> {
    let quiz = std::fs::read(dir.join("Quiz_C.bytes")).map_err(|e| format!("Quiz_C: {e}"))?;
    let bank = std::fs::read(dir.join("QuestionBank_C.bytes")).map_err(|e| format!("QuestionBank_C: {e}"))?;
    parse(&quiz, &bank)
}

/// Quiz_C (`GData.LoadQuizEventData`): i32 (skipped), u16 event, u16 step item, i32 n and n
/// results of u8 id, u16 background, u16 frame, u16 picture, u16 string; then until the data ends
/// (or an i32 of 0 or less): i32 marker, a page of u16 id, u16 previous page, u16 previous node,
/// u16 background, u32 power, u8 battle rarity, u8 battle level, start date, u16 spine, i32 m and
/// m nodes of u16 id, u8 picture, u8 x, u8 y, u8 kind, u8 items needed, u8 links.
///
/// QuestionBank_C (`GData.LoadQuestionBankData`): until the data ends: i32 marker, u16 question
/// (= node id), i32 n and n answers of u16 id, u8 type, u16 pram and a reward (10 bytes).
fn parse(quiz: &[u8], bank: &[u8]) -> Result<Quiz, String> {
    let mut answers: BTreeMap<u32, Vec<Answer>> = BTreeMap::new();
    let mut r = Rd { b: bank, p: 0 };
    while r.more()? {
        let q = r.u16()?;
        let mut list = vec![];
        for _ in 0..r.i32()? {
            let (id, kind, pram) = (r.u16()?, r.u8()?, r.u16()?);
            list.push(Answer { id, kind, pram, reward: crate::alchemy::reward(&mut r)? });
        }
        answers.insert(q, list);
    }
    if r.p != bank.len() {
        return Err(format!("QuestionBank_C: {} bytes left over", bank.len() - r.p));
    }
    let mut r = Rd { b: quiz, p: 0 };
    r.i32()?;
    let (event, item) = (r.u16()?, r.u16()?);
    let mut results = vec![];
    for _ in 0..r.i32()? {
        results.push(r.u8()?);
        r.take(8)?;
    }
    let mut pages = BTreeMap::new();
    while r.more()? {
        let (id, pre_page, pre_point) = (r.u16()?, r.u16()?, r.u16()?);
        r.u16()?;
        let power = r.u32()?;
        let (battle_rare, battle_lv) = (r.u8()?, r.u8()?);
        let start = r.date()?;
        r.u16()?;
        let mut nodes = BTreeMap::new();
        for _ in 0..r.i32()? {
            let nid = r.u16()?;
            // picture, x, y (the client places the node and finds its neighbours from these)
            r.take(3)?;
            let (kind, need) = (r.u8()?, r.u8()?);
            // links: bits 0 to 5 name the neighbours the client draws lines to and opens
            r.u8()?;
            let answers = answers.get(&nid).cloned().unwrap_or_default();
            nodes.insert(nid, Node { id: nid, kind, need, answers });
        }
        pages.insert(id, Page { id, pre_page, pre_point, power, battle_lv, battle_rare, start, nodes });
    }
    if r.p != quiz.len() {
        return Err(format!("Quiz_C: {} bytes left over", quiz.len() - r.p));
    }
    Ok(Quiz { event, item, results, pages })
}

/// The quiz event the table holds, if it is running (its exchange week included).
/// How far the pages' opening times move: the quiz's start now (moved by a rerun, or by hosting
/// under box event 142, `event::host_quiz`) minus its first page's table time. Without a move both
/// are the table's start, so the shift is 0.
fn page_shift(q: &Quiz) -> i64 {
    let first = q.pages.values().filter(|p| p.pre_page == 0).map(|p| p.start).min();
    match (crate::event::events().get(&q.event), first) {
        (Some(row), Some(first)) => row.start - first,
        _ => 0,
    }
}

fn running() -> Option<&'static Quiz> {
    let q = data()?;
    crate::event::running(api::now()).contains(&q.event).then_some(q)
}

/// The step item of the running quiz event, kept full by `shop::top_up`.
pub fn cost_items() -> Vec<u32> {
    running().map(|q| q.item).filter(|&i| i > 0).into_iter().collect()
}

/// For a rerun: forgets the event's quiz record. Returns the pages removed.
pub fn forget(p: &mut Player, event: u32) -> usize {
    p.quiz.remove(&event).map(|r| r.pages.len()).unwrap_or(0)
}

/// The result of a set of scores (`TPlayerQuizEventRec.QuizResult`): the kind with the highest
/// score, the larger kind on a tie; 0 with no scores.
pub fn result_of(scores: &BTreeMap<u32, u32>) -> u32 {
    let (mut best, mut kind) = (0, 0);
    for (&k, &s) in scores {
        if s > best || (s == best && k > kind) {
            (best, kind) = (s, k);
        }
    }
    kind
}

/// Whether the hidden answer is offered (`TQuizAnswerData.IsShow`): every other result reached and
/// every node of every page cleared.
fn secret_open(q: &Quiz, rec: &Rec) -> bool {
    q.results.iter().filter(|&&k| k != SECRET).all(|k| rec.results.contains(k))
        && q.pages.values().all(|pg| rec.pages.get(&pg.id).is_some_and(|r| r.nodes.len() >= pg.nodes.len()))
}

fn prize(r: &Reward) -> Option<model::Prize> {
    (r.kind != 0).then(|| model::Prize { kind: r.kind, rarity: r.rarity, pra1: r.pra1, pra2: r.pra2 })
}

fn page_pb(id: u32, r: &PageRec) -> stage::QuizPage {
    stage::QuizPage {
        page_id: id,
        now_node: r.now,
        node_rec: r.nodes.iter().map(|(&n, &s)| stage::QuizNode { node_id: n, node_flag: 1, selection_id: s }).collect(),
    }
}

fn scores_pb(rec: &Rec) -> Vec<stage::QuizScore> {
    rec.scores.iter().filter(|(_, s)| **s > 0).map(|(&kind, &score)| stage::QuizScore { kind, score }).collect()
}

/// `GetQuizEventRec` for the table's event: the opened pages, the scores and the results reached.
fn record(p: &Player, q: &Quiz) -> stage::GetQuizEventRec {
    let rec = p.quiz.get(&q.event).cloned().unwrap_or_default();
    stage::GetQuizEventRec {
        event_id: q.event,
        page_rec: rec.pages.iter().map(|(&id, r)| page_pb(id, r)).collect(),
        score: scores_pb(&rec),
        result: rec.results.iter().copied().collect(),
    }
}

/// `CheckDoQuizPageResponse` for `page`: opens it if its time has come (start + `shift`) and the
/// node that leads to it is cleared. A new page starts with the player on its start node, cleared:
/// the client opens only nodes next to a cleared one.
fn open_page(p: &mut Player, q: &Quiz, page: u32, now: i64, shift: i64) -> Result<stage::CheckDoQuizPageResponse, &'static str> {
    let pg = q.pages.get(&page).ok_or("no such quiz page")?;
    let rec = p.quiz.entry(q.event).or_default();
    if let Some(r) = rec.pages.get(&page) {
        return Ok(stage::CheckDoQuizPageResponse { res: true, page_rec: Some(page_pb(page, r)) });
    }
    let timed = pg.start == 0 || pg.start + shift <= now;
    let led = pg.pre_point == 0 || rec.pages.get(&pg.pre_page).is_some_and(|r| r.nodes.contains_key(&pg.pre_point));
    if !timed || !led {
        return Ok(stage::CheckDoQuizPageResponse { res: false, page_rec: None });
    }
    let start = pg.nodes.values().find(|n| n.kind == START).map_or(0, |n| n.id);
    let r = PageRec { now: start, nodes: if start > 0 { BTreeMap::from([(start, 0)]) } else { BTreeMap::new() } };
    let out = page_pb(page, &r);
    rec.pages.insert(page, r);
    Ok(stage::CheckDoQuizPageResponse { res: true, page_rec: Some(out) })
}

/// Starts node `node` with answer `selection` (`DoQuizNodeRequest`). The node is on an opened page,
/// not cleared yet, the answer is one of its answers (0 for a node without any), and the player
/// holds the step items. Nothing is taken here.
fn start_node(p: &mut Player, q: &Quiz, node: u32, selection: u32, team: u32, sn: i64) -> Result<i64, &'static str> {
    let (pg, n) = q.node(node).ok_or("no such quiz node")?;
    let rec = p.quiz.get(&q.event).cloned().unwrap_or_default();
    let page = rec.pages.get(&pg.id).ok_or("that page is not open")?;
    if page.nodes.contains_key(&node) {
        return Err("node already cleared");
    }
    let answer = n.answers.iter().find(|a| a.id == selection);
    if answer.is_none() && !(selection == 0 && n.answers.is_empty()) {
        return Err("not an answer of this node");
    }
    if answer.is_some_and(|a| a.kind == SECRET) && !secret_open(q, &rec) {
        return Err("that answer is not open");
    }
    if answer.is_some_and(|a| a.kind == BATTLE_ANSWER) && !p.teams.contains_key(&team) {
        return Err("no such team");
    }
    if p.items.get(&q.item).copied().unwrap_or(0) < n.need {
        return Err("not enough step items");
    }
    p.quiz.entry(q.event).or_default().pending = Some(Pending { sn, node, selection, team });
    Ok(sn)
}

/// A battle is won when the player did not retreat and someone on the team still stands.
fn battle_won(res: &stage::stage_over_request::BattleResult) -> bool {
    crate::stage::team_standing(res)
}

/// Ends the started node (`QuizNodeOverRequest`). A battle node is won by the battle result; every
/// other node always. On a win: the step items go, the node is cleared and the player stands on
/// it, the answer's reward is given, and a question's answer adds to its result kind's score. The
/// finish node records the result. A lost battle changes nothing.
fn end_node(
    p: &mut Player,
    q: &Quiz,
    sn: i64,
    res: Option<&stage::stage_over_request::BattleResult>,
) -> Result<stage::QuizNodeOverResponse, &'static str> {
    let rec = p.quiz.entry(q.event).or_default();
    let pending = rec.pending.clone().filter(|x| x.sn == sn).ok_or("no such quiz node attempt")?;
    rec.pending = None;
    let (pg, n) = q.node(pending.node).ok_or("no such quiz node")?;
    let answer = n.answers.iter().find(|a| a.id == pending.selection);
    let battle = answer.is_some_and(|a| a.kind == BATTLE_ANSWER) || n.kind == BATTLE;
    if battle && !res.is_some_and(battle_won) {
        return Ok(stage::QuizNodeOverResponse::default());
    }
    let page = rec.pages.entry(pg.id).or_default();
    page.nodes.insert(n.id, pending.selection);
    page.now = n.id;
    let mut score = None;
    if let Some(a) = answer.filter(|a| n.kind == QUESTION && a.kind != 0 && a.pram > 0) {
        let s = rec.scores.entry(a.kind).or_default();
        *s = s.saturating_add(a.pram);
        score = Some(stage::QuizScore { kind: a.kind, score: *s });
    }
    if n.kind == FINISH {
        let r = result_of(&rec.scores);
        if r > 0 {
            rec.results.insert(r);
        }
    }
    let held = p.items.entry(q.item).or_default();
    *held = held.saturating_sub(n.need);
    let last_item = Some(model::Item { id: q.item, qty: *held, ..Default::default() });
    let prizes: Vec<model::Prize> = answer.and_then(|a| prize(&a.reward)).into_iter().collect();
    for z in &prizes {
        p.give(z);
    }
    Ok(stage::QuizNodeOverResponse { prizes, is_win: true, flag: 1, last_item, score })
}

/// Answers the questions again (`ReQuizQuestionRequest`): the scores start over from these answers
/// alone, and the result they give is recorded. Every question of the event is answered, each with
/// one of its answers; the hidden answer only once it is open.
fn re_quiz(p: &mut Player, q: &Quiz, questions: &[u32], selections: &[u32]) -> Result<stage::ReQuizQuestionResponse, &'static str> {
    if questions.len() != selections.len() {
        return Err("questions and answers do not pair up");
    }
    let all: BTreeSet<u32> = q.questions().into_iter().collect();
    let asked: BTreeSet<u32> = questions.iter().copied().collect();
    if asked != all || asked.len() != questions.len() {
        return Err("not the event's questions");
    }
    let rec = p.quiz.get(&q.event).cloned().unwrap_or_default();
    let mut scores: BTreeMap<u32, u32> = BTreeMap::new();
    let mut nodes = vec![];
    for (&qid, &sel) in questions.iter().zip(selections) {
        let (_, n) = q.node(qid).ok_or("no such question")?;
        let a = n.answers.iter().find(|a| a.id == sel).ok_or("not an answer of this question")?;
        if a.kind == SECRET && !secret_open(q, &rec) {
            return Err("that answer is not open");
        }
        if a.kind != 0 && a.pram > 0 {
            let s = scores.entry(a.kind).or_default();
            *s = s.saturating_add(a.pram);
        }
        nodes.push((q.node(qid).map_or(0, |(pg, _)| pg.id), qid, sel));
    }
    let rec = p.quiz.entry(q.event).or_default();
    rec.scores = scores;
    let r = result_of(&rec.scores);
    if r > 0 {
        rec.results.insert(r);
    }
    let mut node_rec = vec![];
    for (page, qid, sel) in nodes {
        // a question answered on a page not cleared yet stays as it was
        if let Some(x) = rec.pages.get_mut(&page).and_then(|pg| pg.nodes.get_mut(&qid)) {
            *x = sel;
            node_rec.push(stage::QuizNode { node_id: qid, node_flag: 1, selection_id: sel });
        }
    }
    Ok(stage::ReQuizQuestionResponse { node_rec, score: scores_pb(rec) })
}

fn refuse(call: &str, why: &str) -> axum::response::Response {
    println!("{call}: refused: {why}");
    fail(StatusCode::BAD_REQUEST, why)
}

/// `GET gs/stage/quiz_event` -> `GetQuizEventRec` (`UI_Quiz.AskEventQuizRec`, when `UI_Quiz`
/// opens). The client takes the reply only if `event_id` is the event its screen is for (else it
/// shows a message and goes back), rebuilds its record from it and shows the last opened page.
pub async fn info(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let out = players.with(id, |p| running().map(|q| record(p, q)).unwrap_or_default());
    println!("stage/quiz_event: event {} with {} pages open, results {:?}", out.event_id, out.page_rec.len(), out.result);
    Ok(ok(&out))
}

/// `POST gs/stage/quiz_event/check/page`, `CheckDoQuizPageRequest{page_id}` ->
/// `CheckDoQuizPageResponse{res, page_rec}` (`UI_Quiz.AskPageOpenRec`, for a page the client has no
/// record of). `res` false makes the client show the page's opening time.
pub async fn check_page(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: stage::CheckDoQuizPageRequest = decode(&headers, &body)?;
    let call = "stage/quiz_event/check/page";
    let q = running().ok_or_else(|| refuse(call, "no quiz event running"))?;
    let shift = page_shift(q);
    let out = players.with(id, |p| open_page(p, q, req.page_id, api::now(), shift)).map_err(|why| refuse(call, why))?;
    println!("{call}: page {} open {}", req.page_id, out.res);
    Ok(ok(&out))
}

/// `POST gs/stage/quiz_event/node`, `DoQuizNodeRequest{node_id, selection, team_idx}` ->
/// `DoQuizNodeResponse{node_sn}` (`CustomProtocol.AskPointStart`; `team_idx` is the team for a
/// battle, else 1). The client keeps `node_sn` and the answer for `node/over`.
pub async fn node(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: stage::DoQuizNodeRequest = decode(&headers, &body)?;
    let call = "stage/quiz_event/node";
    let q = running().ok_or_else(|| refuse(call, "no quiz event running"))?;
    let sn = api::now().saturating_mul(1000).saturating_add(i64::from(req.node_id % 1000));
    let node_sn = players
        .with(id, |p| start_node(p, q, req.node_id, req.selection, req.team_idx, sn))
        .map_err(|why| refuse(call, why))?;
    println!("{call}: node {} answer {} team {} as {node_sn}", req.node_id, req.selection, req.team_idx);
    Ok(ok(&stage::DoQuizNodeResponse { node_sn }))
}

/// `POST gs/stage/quiz_event/node/over`, `QuizNodeOverRequest{node_sn, battle_result}` ->
/// `QuizNodeOverResponse{prizes, is_win, flag, last_item, score}` (`CustomProtocol.AskPointEnd`).
/// On `is_win` the client sets the score, marks the node cleared when `flag` is not 0, takes the
/// step items itself and adds the prizes (`UI_Quiz.GetItem`).
pub async fn node_over(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: stage::QuizNodeOverRequest = decode(&headers, &body)?;
    let call = "stage/quiz_event/node/over";
    let q = running().ok_or_else(|| refuse(call, "no quiz event running"))?;
    let out = players.with(id, |p| end_node(p, q, req.node_sn, req.battle_result.as_ref())).map_err(|why| refuse(call, why))?;
    println!(
        "{call}: {} win {} prizes {:?} score {:?}",
        req.node_sn,
        out.is_win,
        out.prizes.iter().map(|z| (z.kind, z.pra1, z.pra2)).collect::<Vec<_>>(),
        out.score.as_ref().map(|s| (s.kind, s.score))
    );
    Ok(ok(&out))
}

/// `POST gs/stage/quiz_event/re_quiz`, `ReQuizQuestionRequest{question, selection}` ->
/// `ReQuizQuestionResponse{node_rec, score}` (`UI_Quiz.RestartQuiz`, after "Again" on the result
/// page; free). The client replaces its scores with `score` and works the result out itself.
pub async fn requiz(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: stage::ReQuizQuestionRequest = decode(&headers, &body)?;
    let call = "stage/quiz_event/re_quiz";
    let q = running().ok_or_else(|| refuse(call, "no quiz event running"))?;
    let out = players.with(id, |p| re_quiz(p, q, &req.question, &req.selection)).map_err(|why| refuse(call, why))?;
    println!("{call}: scores {:?}", out.score.iter().map(|s| (s.kind, s.score)).collect::<Vec<_>>());
    Ok(ok(&out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quiz() -> Option<&'static Quiz> {
        data()
    }

    #[test]
    fn tables_of_event_85() {
        let Some(q) = quiz() else { return };
        assert_eq!((q.event, q.item), (85, 50034));
        assert_eq!(q.results, vec![1, 2, 3, 101]);
        assert_eq!(q.pages.keys().copied().collect::<Vec<_>>(), vec![1, 2, 3]);
        let p2 = &q.pages[&2];
        assert_eq!((p2.pre_page, p2.pre_point, p2.power, p2.battle_rare, p2.battle_lv), (1, 131, 4811, 2, 20));
        assert_eq!(p2.start, crate::tables::local_to_unix(2025, 5, 1, 15, 0));
        assert_eq!(q.pages.values().map(|p| p.nodes.len()).sum::<usize>(), 93);
        assert_eq!(q.finish(), Some(331));
        assert_eq!(q.questions(), vec![104, 126, 129, 203, 221, 227, 305, 320, 323, 330]);
        let (_, n) = q.node(103).unwrap();
        assert_eq!((n.kind, n.need), (BATTLE, 1));
        let a = &n.answers[0];
        assert_eq!((a.id, a.kind, a.pram), (1031, BATTLE_ANSWER, 25479));
        assert_eq!(prize(&a.reward), Some(model::Prize { kind: 2, rarity: 1, pra1: 1, pra2: 100 }));
        let (_, n) = q.node(330).unwrap();
        assert_eq!(n.answers.iter().map(|a| (a.id, a.kind, a.pram)).collect::<Vec<_>>(), vec![(3301, 2, 1), (3302, 3, 1), (3303, 1, 1), (3304, 101, 50)]);
        // the start nodes have no QuestionBank entry; every other node has one
        assert!(q.pages.values().flat_map(|p| p.nodes.values()).all(|n| n.answers.is_empty() == (n.kind == START)));
    }

    #[test]
    fn truncated_tables_are_refused() {
        let dir = Path::new("../local/tables");
        let (Ok(a), Ok(b)) = (std::fs::read(dir.join("Quiz_C.bytes")), std::fs::read(dir.join("QuestionBank_C.bytes"))) else { return };
        assert!(parse(&a[..a.len() - 3], &b).is_err());
        assert!(parse(&a, &b[..b.len() - 1]).is_err());
    }

    #[test]
    fn results_follow_the_client() {
        let s = |v: &[(u32, u32)]| v.iter().copied().collect::<BTreeMap<_, _>>();
        assert_eq!(result_of(&s(&[])), 0);
        assert_eq!(result_of(&s(&[(1, 3), (2, 5), (3, 2)])), 2);
        // a tie goes to the larger kind
        assert_eq!(result_of(&s(&[(1, 4), (2, 1), (3, 4)])), 3);
        assert_eq!(result_of(&s(&[(1, 4), (101, 50)])), 101);
    }

    /// Plays a node: start, then end with `res`.
    fn play(p: &mut Player, q: &Quiz, node: u32, sel: u32, res: Option<&stage::stage_over_request::BattleResult>) -> stage::QuizNodeOverResponse {
        let sn = start_node(p, q, node, sel, 1, i64::from(node)).unwrap_or_else(|e| panic!("node {node}: {e}"));
        end_node(p, q, sn, res).unwrap()
    }

    fn won() -> stage::stage_over_request::BattleResult {
        stage::stage_over_request::BattleResult {
            char_infos: vec![stage::stage_over_request::battle_result::CharInfo { last_hp: 5, ..Default::default() }],
            ..Default::default()
        }
    }

    #[test]
    fn pages_open_by_time_and_by_the_node_before() {
        let Some(q) = quiz() else { return };
        let mut p = Player::default();
        let t1 = q.pages[&1].start;
        assert!(!open_page(&mut p, q, 1, t1 - 1, 0).unwrap().res, "before its time");
        // a rerun moves the page times with the event
        let r = open_page(&mut p, q, 1, t1 - 1, -10).unwrap();
        assert!(r.res);
        let pg = r.page_rec.unwrap();
        assert_eq!((pg.page_id, pg.now_node), (1, 101));
        assert_eq!(pg.node_rec, vec![stage::QuizNode { node_id: 101, node_flag: 1, selection_id: 0 }]);
        // page 2 needs node 131 cleared, and its own time
        let late = q.pages[&3].start + 1;
        assert!(!open_page(&mut p, q, 2, late, 0).unwrap().res);
        p.quiz.get_mut(&85).unwrap().pages.get_mut(&1).unwrap().nodes.insert(131, 1311);
        assert!(!open_page(&mut p, q, 2, q.pages[&2].start - 1, 0).unwrap().res);
        assert!(open_page(&mut p, q, 2, late, 0).unwrap().res);
        assert!(open_page(&mut p, q, 9, late, 0).is_err());
        // an opened page comes back as it is
        let again = open_page(&mut p, q, 1, 0, 0).unwrap();
        assert_eq!(again.page_rec.unwrap().node_rec.len(), 2);
    }

    #[test]
    fn nodes_cost_items_and_pay_rewards() {
        let Some(q) = quiz() else { return };
        let mut p = Player::default();
        p.items.insert(50034, 3);
        p.teams.insert(1, vec![12002]);
        assert!(start_node(&mut p, q, 102, 1022, 1, 1).is_err(), "page not open");
        open_page(&mut p, q, 1, i64::MAX / 2, 0).unwrap();
        assert!(start_node(&mut p, q, 101, 0, 1, 1).is_err(), "the start node is cleared");
        assert!(start_node(&mut p, q, 102, 1031, 1, 1).is_err(), "another node's answer");
        // trivia: a wrong answer pays its (smaller) reward too
        let out = play(&mut p, q, 102, 1021, None);
        assert!(out.is_win && out.flag == 1 && out.score.is_none());
        assert_eq!(out.prizes, vec![model::Prize { kind: 4, rarity: 3, pra1: 21002, pra2: 20 }]);
        assert_eq!(out.last_item, Some(model::Item { id: 50034, qty: 2, ..Default::default() }));
        assert_eq!(p.items[&21002], 20);
        assert!(start_node(&mut p, q, 102, 1022, 1, 1).is_err(), "cleared");
        // a question adds to its result kind's score
        let out = play(&mut p, q, 104, 1042, None);
        assert_eq!(out.score, Some(stage::QuizScore { kind: 1, score: 1 }));
        assert_eq!(p.money, 5000);
        // a lost battle changes nothing; a won one clears the node and pays 100 gems
        let sn = start_node(&mut p, q, 103, 1031, 1, 7).unwrap();
        assert!(end_node(&mut p, q, 8, None).is_err(), "wrong node_sn");
        let sn = start_node(&mut p, q, 103, 1031, 1, sn).unwrap();
        let lost = end_node(&mut p, q, sn, Some(&stage::stage_over_request::BattleResult { retreat: true, ..won() })).unwrap();
        assert!(!lost.is_win && lost.prizes.is_empty());
        assert_eq!(p.items[&50034], 1);
        assert!(start_node(&mut p, q, 103, 1031, 2, 9).is_err(), "no such team");
        let out = play(&mut p, q, 103, 1031, Some(&won()));
        assert!(out.is_win);
        assert_eq!(p.gamept_free, 100);
        assert_eq!(p.items[&50034], 0);
        assert!(start_node(&mut p, q, 105, 1051, 1, 1).is_err(), "no step items left");
        let rec = record(&p, q);
        assert_eq!(rec.event_id, 85);
        let pg = &rec.page_rec[0];
        assert_eq!(pg.now_node, 103);
        assert_eq!(pg.node_rec.iter().map(|n| (n.node_id, n.selection_id)).collect::<Vec<_>>(), vec![(101, 0), (102, 1021), (103, 1031), (104, 1042)]);
        assert_eq!(rec.score, vec![stage::QuizScore { kind: 1, score: 1 }]);
    }

    /// Clears every node of every page, answering each question with answer `pick` (1 to 3).
    fn finish_all(p: &mut Player, q: &Quiz, pick: impl Fn(&Node) -> u32) {
        p.items.insert(50034, 1000);
        p.teams.insert(1, vec![12002]);
        for pg in q.pages.values() {
            let out = open_page(p, q, pg.id, i64::MAX / 2, 0).unwrap();
            assert!(out.res, "page {}", pg.id);
            for n in pg.nodes.values().filter(|n| n.kind != START) {
                let sel = pick(n);
                let res = (n.kind == BATTLE).then(won);
                assert!(play(p, q, n.id, sel, res.as_ref()).is_win);
            }
        }
    }

    #[test]
    fn the_finish_records_the_result_and_re_quiz_starts_over() {
        let Some(q) = quiz() else { return };
        let mut p = Player::default();
        // each question answered with its kind-3 answer
        let kind3 = |n: &Node| n.answers.iter().find(|a| n.kind != QUESTION || a.kind == 3).map_or(0, |a| a.id);
        finish_all(&mut p, q, kind3);
        let rec = &p.quiz[&85];
        assert_eq!(rec.scores, BTreeMap::from([(3, 10)]));
        assert_eq!(rec.results, BTreeSet::from([3]));
        assert!(!secret_open(q, rec), "results 1 and 2 not reached");
        let qs = q.questions();
        let answer = |kind: u32| -> Vec<u32> {
            qs.iter().map(|&id| q.node(id).unwrap().1.answers.iter().find(|a| a.kind == kind).unwrap().id).collect()
        };
        let out = re_quiz(&mut p, q, &qs, &answer(1)).unwrap();
        assert_eq!(out.score, vec![stage::QuizScore { kind: 1, score: 10 }]);
        assert_eq!(out.node_rec.len(), 10);
        assert_eq!(p.quiz[&85].pages[&1].nodes[&104], 1042);
        assert!(re_quiz(&mut p, q, &qs[1..], &answer(1)[1..]).is_err(), "every question");
        assert!(re_quiz(&mut p, q, &qs, &answer(1)[1..]).is_err(), "pairs");
        let mut wrong = answer(1);
        wrong[0] = 1021;
        assert!(re_quiz(&mut p, q, &qs, &wrong).is_err(), "an answer of another node");
        // the hidden answer of node 330 opens once results 1, 2 and 3 are reached
        let mut secret = answer(2);
        secret[9] = 3304;
        assert!(re_quiz(&mut p, q, &qs, &secret).is_err());
        re_quiz(&mut p, q, &qs, &answer(2)).unwrap();
        assert_eq!(p.quiz[&85].results, BTreeSet::from([1, 2, 3]));
        let out = re_quiz(&mut p, q, &qs, &secret).unwrap();
        assert_eq!(out.score, vec![stage::QuizScore { kind: 2, score: 9 }, stage::QuizScore { kind: 101, score: 50 }]);
        assert_eq!(p.quiz[&85].results, BTreeSet::from([1, 2, 3, 101]));
        let rec = record(&p, q);
        assert_eq!(rec.result, vec![1, 2, 3, 101]);
        assert_eq!(rec.page_rec.iter().map(|x| (x.page_id, x.node_rec.len())).collect::<Vec<_>>(), vec![(1, 31), (2, 31), (3, 31)]);
        // a rerun forgets it all
        assert_eq!(forget(&mut p, 85), 3);
        assert!(p.quiz.is_empty());
    }
}
