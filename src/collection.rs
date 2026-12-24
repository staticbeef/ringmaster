//! Memories and Collection unlocks (specs/social.md section 4). Local rule: everything is open.
//! - Memories, Events tab: each past event's story scenes open when the login stage record has a
//!   `memories` entry for it listing its stages (`TMemoriesSubData.CheckMemoried`).
//! - Collection, Voice Clips: a clip opens when its item is owned (`GFunction.GetItemCount`).
//! - Collection, Limited Time and Special Memories: the bag's story items and trigger items.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use crate::pb::{model, save};
use crate::player::Player;
use crate::tables::Rd;

#[derive(Default)]
struct Data {
    /// memory id -> stage ids of its scenes (Memories_C)
    memories: BTreeMap<u32, Vec<u32>>,
    /// voice clip item ids (Sound.bytes)
    voice_items: Vec<u32>,
    /// story item ids (StoryItem_C)
    story_items: Vec<u32>,
    /// trigger story ids (AVGItem_C)
    triggers: Vec<u32>,
}

static DATA: OnceLock<Data> = OnceLock::new();

fn data() -> &'static Data {
    DATA.get_or_init(Data::default)
}

/// A stage id above every main story stage. `GData.CheckMemoried` opens a main-story scene only
/// for a recorded stage past it, and ignores ids from another chapter for event scenes.
const PAST_EVERY_STAGE: u32 = 0xffff;

fn read(dir: &Path, name: &str) -> Result<Vec<u8>, String> {
    std::fs::read(dir.join(name)).map_err(|e| format!("{name}: {e}"))
}

/// Memories_C: i32 count of (u16 event, u16 memory) pairs, then until the end: i32, u16 memory
/// id, u8 event type, i32 title, string banner, 10-byte date, i32 count of (u16, i32 title,
/// i32 story start, i32 story end) scenes, i32 count of (u16 stage, u16 scene index + 1).
fn load_memories(b: &[u8]) -> Result<BTreeMap<u32, Vec<u32>>, String> {
    let mut r = Rd { b, p: 0 };
    let n = r.i32()?;
    r.take(n.max(0) as usize * 4)?;
    let mut out = BTreeMap::new();
    while r.p < b.len() {
        r.i32()?;
        let id = r.u16()?;
        r.take(1 + 4)?;
        r.string()?;
        r.take(10)?;
        let scenes = r.i32()?;
        r.take(scenes.max(0) as usize * 14)?;
        let mut stages = Vec::new();
        for _ in 0..r.i32()? {
            let stage = r.u16()?;
            r.u16()?;
            if stage != 0 {
                stages.push(stage);
            }
        }
        stages.push(PAST_EVERY_STAGE);
        out.insert(id, stages);
    }
    Ok(out)
}

/// Sound.bytes (`GData.LoadSoundPackData`): until the end: i32, u16 ally, u16 sort, u16 banner,
/// i32 count of (u16 sort, u16 item id).
fn load_voice(b: &[u8]) -> Result<Vec<u32>, String> {
    let mut r = Rd { b, p: 0 };
    let mut out = Vec::new();
    while r.p < b.len() {
        r.take(4 + 6)?;
        for _ in 0..r.i32()? {
            r.u16()?;
            out.push(r.u16()?);
        }
    }
    Ok(out)
}

/// A table of `i32 count` rows of `size` bytes that start with a u16 id.
fn load_ids(b: &[u8], size: usize) -> Result<Vec<u32>, String> {
    let mut r = Rd { b, p: 0 };
    let mut out = Vec::new();
    for _ in 0..r.i32()? {
        out.push(r.u16()?);
        r.take(size - 2)?;
    }
    Ok(out)
}

pub fn load(dir: &Path) {
    let mut d = Data::default();
    let report = |name: &str, res: Result<usize, String>| match res {
        Ok(n) => crate::detail!("collection: {name} {n}"),
        Err(e) => crate::detail!("collection: {name} not loaded ({e})"),
    };
    let r = read(dir, "Memories_C.bytes").and_then(|b| load_memories(&b));
    report("memories", r.map(|m| { let n = m.len(); d.memories = m; n }));
    let r = read(dir, "Sound.bytes").and_then(|b| load_voice(&b));
    report("voice clips", r.map(|v| { let n = v.len(); d.voice_items = v; n }));
    // StoryItem_C (`GData.LoadStoryItemData`): u16 id, u16, u8, u16, 5 x (u16, u16)
    let r = read(dir, "StoryItem_C.bytes").and_then(|b| load_ids(&b, 27));
    report("story items", r.map(|v| { let n = v.len(); d.story_items = v; n }));
    // AVGItem_C (`GData.LoadTriggerAvgData`): u16 id, i32 story, u8, u32, u8, 2 dates, 5 x (u16, u16)
    let r = read(dir, "AVGItem_C.bytes").and_then(|b| load_ids(&b, 52));
    report("trigger stories", r.map(|v| { let n = v.len(); d.triggers = v; n }));
    let _ = DATA.set(d);
}

/// At login: every voice clip item is owned.
pub fn unlock(p: &mut Player) {
    for &id in &data().voice_items {
        let q = p.items.entry(id).or_default();
        *q = (*q).max(1);
    }
}

pub fn story_items() -> Vec<model::NegItem> {
    data().story_items.iter().map(|&id| model::NegItem { id, qty: 1 }).collect()
}

pub fn trigger_items() -> Vec<model::NegItem> {
    data().triggers.iter().map(|&id| model::NegItem { id, qty: 1 }).collect()
}

pub fn memories() -> Vec<save::stage::MemoriesRec> {
    data()
        .memories
        .iter()
        .map(|(&memories_id, stages)| save::stage::MemoriesRec { memories_id, stage_id: stages.clone() })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_voice_and_id_tables() {
        // one pack: i32, ally, sort, banner, 2 clips
        let mut b = vec![1, 0, 0, 0, 5, 0, 1, 0, 2, 0, 2, 0, 0, 0];
        b.extend([1, 0, 0x15, 1, 2, 0, 0x16, 1]);
        assert_eq!(load_voice(&b).unwrap(), vec![0x115, 0x116]);
        let mut t = vec![2, 0, 0, 0];
        t.extend([7, 0, 9, 9]);
        t.extend([8, 0, 9, 9]);
        assert_eq!(load_ids(&t, 4).unwrap(), vec![7, 8]);
    }
}
