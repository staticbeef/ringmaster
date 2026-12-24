//! Reads the game APK and writes the patched copy (spec: `specs/client_patch.md`).
//!
//! What changes in the copy:
//! - `lib/arm64-v8a/libmain.so` becomes our helper, with the server's address, ports and key in
//!   its settings block; the original is kept beside it as `libmain_orig.so`.
//! - the account SDK's bundled host list says http instead of https.
//! - Firebase's start-up provider is switched off in the manifest (`axml.rs`), so nothing reaches
//!   out before the helper is loaded.
//! - the old signature files are left out, entries that are stored without compression are
//!   aligned, and the file is signed again (`sign.rs`).
//!
//! The ZIP reading and writing here is the small part of the format an APK uses: no ZIP64, no
//! encryption, methods "stored" and "deflate".

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::sign::{self, SignKey};

pub const HELPER: &[u8] = include_bytes!("../../client-helper/libnuchelper.so");
const MARK: &[u8] = b"NUCCFG1:";
const CFG_SIZE: usize = 1024;
const LIB: &str = "lib/arm64-v8a/";
const SDK_MARK: &[u8] = b"erolabs_domain_v1";
const MANIFEST: &str = "AndroidManifest.xml";
/// Firebase's start-up provider: it runs before the helper is loaded, so it is switched off.
const EARLY_PROVIDER: &str = "com.google.firebase.provider.FirebaseInitProvider";

/// Where the patched game connects.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// IPv4 address, already looked up.
    pub addr: String,
    pub http: u16,
    pub https: u16,
    /// 540 upper-case hex characters: the server's public key.
    pub pin: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Read,
    Helper,
    Hosts,
    Write,
    Sign,
}

/// One entry of the source APK's central directory.
#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    flags: u16,
    method: u16,
    time: u16,
    date: u16,
    crc: u32,
    csize: u32,
    pub usize: u32,
    made_by: u16,
    attr_in: u16,
    attr_ex: u32,
    header: u32,
}

fn u16le(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32le(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// The entries of an APK, in central-directory order.
pub fn entries(f: &mut File) -> Result<Vec<Entry>, String> {
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    if len < 22 {
        return Err("this is not an APK (too small)".into());
    }
    if len >= u32::MAX as u64 {
        return Err("this file is too large to be the game".into());
    }
    let tail_len = len.min(22 + 65535) as usize;
    let mut tail = vec![0u8; tail_len];
    f.seek(SeekFrom::Start(len - tail_len as u64)).map_err(|e| e.to_string())?;
    f.read_exact(&mut tail).map_err(|e| e.to_string())?;
    let at = (0..=tail_len - 22)
        .rev()
        .find(|&i| tail[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
        .ok_or("this is not an APK (no ZIP directory)")?;
    let count = u16le(&tail, at + 10) as usize;
    let cd_size = u32le(&tail, at + 12) as usize;
    let cd_off = u32le(&tail, at + 16) as u64;
    if cd_off + cd_size as u64 > len {
        return Err("this APK is damaged (directory outside the file)".into());
    }
    let mut cd = vec![0u8; cd_size];
    f.seek(SeekFrom::Start(cd_off)).map_err(|e| e.to_string())?;
    f.read_exact(&mut cd).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(count);
    let mut p = 0;
    for _ in 0..count {
        if p + 46 > cd.len() || cd[p..p + 4] != [0x50, 0x4b, 0x01, 0x02] {
            return Err("this APK is damaged (bad directory entry)".into());
        }
        let (n, x, c) = (u16le(&cd, p + 28) as usize, u16le(&cd, p + 30) as usize, u16le(&cd, p + 32) as usize);
        if p + 46 + n + x + c > cd.len() {
            return Err("this APK is damaged (short directory entry)".into());
        }
        let e = Entry {
            made_by: u16le(&cd, p + 4),
            flags: u16le(&cd, p + 8),
            method: u16le(&cd, p + 10),
            time: u16le(&cd, p + 12),
            date: u16le(&cd, p + 14),
            crc: u32le(&cd, p + 16),
            csize: u32le(&cd, p + 20),
            usize: u32le(&cd, p + 24),
            attr_in: u16le(&cd, p + 36),
            attr_ex: u32le(&cd, p + 38),
            header: u32le(&cd, p + 42),
            name: String::from_utf8_lossy(&cd[p + 46..p + 46 + n]).into_owned(),
        };
        if e.flags & 1 != 0 || (e.method != 0 && e.method != 8) {
            return Err(format!("this APK uses a packing this tool does not know ({})", e.name));
        }
        out.push(e);
        p += 46 + n + x + c;
    }
    Ok(out)
}

/// The packed bytes of one entry, as they sit in the file.
fn raw(f: &mut File, e: &Entry) -> Result<Vec<u8>, String> {
    let mut h = [0u8; 30];
    f.seek(SeekFrom::Start(e.header as u64)).map_err(|e| e.to_string())?;
    f.read_exact(&mut h).map_err(|_| format!("this APK is damaged ({})", e.name))?;
    if h[..4] != [0x50, 0x4b, 0x03, 0x04] {
        return Err(format!("this APK is damaged ({})", e.name));
    }
    let skip = u16le(&h, 26) as i64 + u16le(&h, 28) as i64;
    f.seek(SeekFrom::Current(skip)).map_err(|e| e.to_string())?;
    let mut data = vec![0u8; e.csize as usize];
    f.read_exact(&mut data).map_err(|_| format!("this APK is damaged ({})", e.name))?;
    Ok(data)
}

fn unpack(e: &Entry, packed: &[u8]) -> Result<Vec<u8>, String> {
    if e.method == 0 {
        return Ok(packed.to_vec());
    }
    let mut out = Vec::with_capacity(e.usize as usize);
    flate2::read::DeflateDecoder::new(packed)
        .read_to_end(&mut out)
        .map_err(|_| format!("this APK is damaged ({})", e.name))?;
    Ok(out)
}

fn pack(method: u16, data: &[u8]) -> Vec<u8> {
    if method == 0 {
        return data.to_vec();
    }
    let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::new(6));
    z.write_all(data).expect("writing to memory");
    z.finish().expect("writing to memory")
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = flate2::Crc::new();
    c.update(data);
    c.sum()
}

/// The helper with its settings block filled in.
pub fn helper_with(s: &Settings) -> Result<Vec<u8>, String> {
    let hits: Vec<usize> = HELPER.windows(MARK.len()).enumerate().filter(|(_, w)| *w == MARK).map(|(i, _)| i).collect();
    if hits.len() != 1 {
        return Err("the helper does not hold exactly one settings block".into());
    }
    let text = format!("host={}\nhttp_port={}\nhttps_port={}\npin={}\n", s.addr, s.http, s.https, s.pin);
    if text.len() >= CFG_SIZE {
        return Err("settings too long".into());
    }
    let start = hits[0] + MARK.len();
    let mut out = HELPER.to_vec();
    out[start..start + CFG_SIZE].fill(0);
    out[start..start + text.len()].copy_from_slice(text.as_bytes());
    Ok(out)
}

/// `"https://x"` becomes `"http://x" ` everywhere: same length, plain http.
fn plain_hosts(data: &[u8]) -> Option<Vec<u8>> {
    let pat = b"\"https://";
    let mut out = data.to_vec();
    let (mut i, mut changed) = (0, false);
    while i + pat.len() <= data.len() {
        if &data[i..i + pat.len()] == pat {
            if let Some(end) = data[i + pat.len()..].iter().position(|&b| b == b'"') {
                let close = i + pat.len() + end;
                // drop the "s", move the rest one to the left, pad with a space after the quote
                out.copy_within(i + 6..=close, i + 5);
                out[close] = b' ';
                changed = true;
                i = close + 1;
                continue;
            }
        }
        i += 1;
    }
    changed.then_some(out)
}

fn is_signature_file(name: &str) -> bool {
    name.starts_with("META-INF/")
        && matches!(name.rsplit('.').next(), Some("SF" | "RSA" | "DSA" | "EC" | "MF"))
}

/// What the form shows about a chosen file.
pub struct Info {
    pub size: u64,
    pub files: usize,
}

/// Checks that a file is a game APK this tool can patch.
pub fn inspect(path: &Path) -> Result<Info, String> {
    let mut f = File::open(path).map_err(|e| format!("cannot open the file: {e}"))?;
    let list = entries(&mut f)?;
    let has = |n: &str| list.iter().any(|e| e.name == n);
    if has(&format!("{LIB}libmain_orig.so")) {
        return Err("this file is already patched: pick the original game file".into());
    }
    if !has(&format!("{LIB}libmain.so")) {
        return Err("this is not the game (no arm64 libmain.so inside)".into());
    }
    Ok(Info { size: f.metadata().map_err(|e| e.to_string())?.len(), files: list.len() })
}

struct Written {
    name: String,
    flags: u16,
    method: u16,
    time: u16,
    date: u16,
    crc: u32,
    csize: u32,
    usize: u32,
    made_by: u16,
    attr_in: u16,
    attr_ex: u32,
    header: u32,
}

struct Out<W: Write> {
    w: W,
    pos: u64,
    done: Vec<Written>,
}

impl<W: Write> Out<W> {
    fn put(&mut self, e: &Entry, name: &str, crc: u32, usize: u32, packed: &[u8]) -> Result<(), String> {
        let flags = e.flags & !8; // sizes go in the header, not after the data
        // Stored entries are read straight from the file by Android: their data starts on a
        // 4-byte boundary (a page for libraries), filled with zero bytes in the extra field.
        let align: u64 = match (e.method, name.ends_with(".so")) {
            (0, true) => 4096,
            (0, false) => 4,
            _ => 1,
        };
        let base = self.pos + 30 + name.len() as u64;
        let pad = ((align - base % align) % align) as usize;
        if self.pos + pad as u64 + packed.len() as u64 + 30 + name.len() as u64 >= u32::MAX as u64 {
            return Err("the patched file would be too large".into());
        }
        let mut h = Vec::with_capacity(30 + name.len() + pad);
        h.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
        h.extend_from_slice(&20u16.to_le_bytes());
        h.extend_from_slice(&flags.to_le_bytes());
        h.extend_from_slice(&e.method.to_le_bytes());
        h.extend_from_slice(&e.time.to_le_bytes());
        h.extend_from_slice(&e.date.to_le_bytes());
        h.extend_from_slice(&crc.to_le_bytes());
        h.extend_from_slice(&(packed.len() as u32).to_le_bytes());
        h.extend_from_slice(&usize.to_le_bytes());
        h.extend_from_slice(&(name.len() as u16).to_le_bytes());
        h.extend_from_slice(&(pad as u16).to_le_bytes());
        h.extend_from_slice(name.as_bytes());
        h.resize(h.len() + pad, 0);
        self.done.push(Written {
            name: name.to_string(),
            flags,
            method: e.method,
            time: e.time,
            date: e.date,
            crc,
            csize: packed.len() as u32,
            usize,
            made_by: e.made_by,
            attr_in: e.attr_in,
            attr_ex: e.attr_ex,
            header: self.pos as u32,
        });
        self.w.write_all(&h).and_then(|_| self.w.write_all(packed)).map_err(|e| format!("cannot write: {e}"))?;
        self.pos += (h.len() + packed.len()) as u64;
        Ok(())
    }

    fn directory(&self) -> Vec<u8> {
        let mut cd = Vec::new();
        for d in &self.done {
            cd.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
            cd.extend_from_slice(&d.made_by.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&d.flags.to_le_bytes());
            cd.extend_from_slice(&d.method.to_le_bytes());
            cd.extend_from_slice(&d.time.to_le_bytes());
            cd.extend_from_slice(&d.date.to_le_bytes());
            cd.extend_from_slice(&d.crc.to_le_bytes());
            cd.extend_from_slice(&d.csize.to_le_bytes());
            cd.extend_from_slice(&d.usize.to_le_bytes());
            cd.extend_from_slice(&(d.name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&[0; 6]); // extra, comment, disk
            cd.extend_from_slice(&d.attr_in.to_le_bytes());
            cd.extend_from_slice(&d.attr_ex.to_le_bytes());
            cd.extend_from_slice(&d.header.to_le_bytes());
            cd.extend_from_slice(d.name.as_bytes());
        }
        cd
    }
}

fn end_record(count: usize, cd_len: usize, cd_off: u64) -> Vec<u8> {
    let mut e = vec![0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0];
    e.extend_from_slice(&(count as u16).to_le_bytes());
    e.extend_from_slice(&(count as u16).to_le_bytes());
    e.extend_from_slice(&(cd_len as u32).to_le_bytes());
    e.extend_from_slice(&(cd_off as u32).to_le_bytes());
    e.extend_from_slice(&[0, 0]);
    e
}

/// Writes the patched, signed copy of `src` to `out`. `progress(step, done, total)` is called as
/// it goes; setting `cancel` stops it and removes the unfinished file.
pub fn patch(
    src: &Path,
    out: &Path,
    settings: &Settings,
    key: &SignKey,
    progress: &dyn Fn(Step, u64, u64),
    cancel: &AtomicBool,
) -> Result<(), String> {
    if src == out {
        return Err("save the patched game under another name than the original".into());
    }
    let part = out.with_extension("apk.part");
    let r = patch_to(src, &part, settings, key, progress, cancel);
    match r {
        Ok(()) => std::fs::rename(&part, out).or_else(|_| {
            // rename fails when the target exists on some systems
            let _ = std::fs::remove_file(out);
            std::fs::rename(&part, out)
        }).map_err(|e| format!("cannot write {}: {e}", out.display())),
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            Err(e)
        }
    }
}

fn patch_to(
    src: &Path,
    part: &Path,
    settings: &Settings,
    key: &SignKey,
    progress: &dyn Fn(Step, u64, u64),
    cancel: &AtomicBool,
) -> Result<(), String> {
    let stopped = || cancel.load(Ordering::Relaxed).then_some("cancelled".to_string());
    progress(Step::Read, 0, 1);
    let mut f = File::open(src).map_err(|e| format!("cannot open the game file: {e}"))?;
    let list = entries(&mut f)?;
    let main = format!("{LIB}libmain.so");
    let orig = format!("{LIB}libmain_orig.so");
    if list.iter().any(|e| e.name == orig) {
        return Err("this file is already patched: pick the original game file".into());
    }
    if !list.iter().any(|e| e.name == main) {
        return Err("this is not the game (no arm64 libmain.so inside)".into());
    }
    if list.len() + 1 > u16::MAX as usize {
        return Err("this APK has too many files for this tool".into());
    }
    progress(Step::Helper, 0, 1);
    let helper = helper_with(settings)?;

    // The account SDK's host list is one small file under assets/bin/Data.
    progress(Step::Hosts, 0, 1);
    let mut hosts: Option<(usize, Vec<u8>)> = None;
    for (i, e) in list.iter().enumerate() {
        if !e.name.starts_with("assets/bin/Data/") || e.usize > 64 << 20 {
            continue;
        }
        if let Some(why) = stopped() {
            return Err(why);
        }
        let data = unpack(e, &raw(&mut f, e)?)?;
        if data.windows(SDK_MARK.len()).any(|w| w == SDK_MARK) && data.windows(8).any(|w| w == b"https://") {
            let new = plain_hosts(&data).ok_or("could not rewrite the account host list")?;
            if hosts.is_some() {
                return Err("this APK holds more than one account host list".into());
            }
            hosts = Some((i, new));
        }
    }
    let (hosts_at, hosts_data) = hosts.ok_or("the account host list was not found in this APK")?;
    let manifest_entry = list.iter().find(|e| e.name == MANIFEST).ok_or("this APK has no manifest")?;
    let manifest = crate::axml::disable_provider(&unpack(manifest_entry, &raw(&mut f, manifest_entry)?)?, EARLY_PROVIDER)?;

    let total: u64 = list.iter().map(|e| e.csize as u64).sum();
    let file = File::create(part).map_err(|e| format!("cannot write {}: {e}", part.display()))?;
    let mut o = Out { w: BufWriter::with_capacity(1 << 20, file), pos: 0, done: Vec::new() };
    let mut copied = 0u64;
    for (i, e) in list.iter().enumerate() {
        if let Some(why) = stopped() {
            return Err(why);
        }
        if is_signature_file(&e.name) {
            continue;
        }
        let packed = raw(&mut f, e)?;
        copied += e.csize as u64;
        if e.name == main {
            o.put(e, &orig, e.crc, e.usize, &packed)?;
            o.put(e, &main, crc32(&helper), helper.len() as u32, &pack(e.method, &helper))?;
        } else if e.name == MANIFEST && manifest.is_some() {
            let data = manifest.as_deref().expect("checked");
            o.put(e, &e.name, crc32(data), data.len() as u32, &pack(e.method, data))?;
        } else if i == hosts_at {
            o.put(e, &e.name, crc32(&hosts_data), hosts_data.len() as u32, &pack(e.method, &hosts_data))?;
        } else {
            o.put(e, &e.name, e.crc, e.usize, &packed)?;
        }
        progress(Step::Write, copied, total);
    }
    let cd = o.directory();
    let (count, body_len) = (o.done.len(), o.pos);
    o.w.flush().map_err(|e| format!("cannot write: {e}"))?;
    let mut file = o.w.into_inner().map_err(|e| format!("cannot write: {e}"))?;

    progress(Step::Sign, 0, 1);
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut body = File::open(part).map_err(|e| e.to_string())?;
    let block = sign::signing_block(&mut body, body_len, &cd, &end_record(count, cd.len(), body_len), key, cancel)?;
    file.seek(SeekFrom::Start(body_len)).map_err(|e| e.to_string())?;
    file.write_all(&block)
        .and_then(|_| file.write_all(&cd))
        .and_then(|_| file.write_all(&end_record(count, cd.len(), body_len + block.len() as u64)))
        .and_then(|_| file.sync_all())
        .map_err(|e| format!("cannot write: {e}"))?;
    progress(Step::Sign, 1, 1);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_list_keeps_its_length() {
        let src = br#"{"erolabs_domain_v1":["https://a.example","https://bb.example/x"],"n":1}"#;
        let new = plain_hosts(src).unwrap();
        assert_eq!(new.len(), src.len());
        assert_eq!(new, br#"{"erolabs_domain_v1":["http://a.example" ,"http://bb.example/x" ],"n":1}"#.to_vec());
        assert!(plain_hosts(b"nothing here").is_none());
    }

    #[test]
    fn the_helper_takes_the_settings() {
        let s = Settings { addr: "10.1.2.3".into(), http: 9090, https: 9443, pin: "AB".repeat(270) };
        let h = helper_with(&s).unwrap();
        assert_eq!(h.len(), HELPER.len());
        let at = h.windows(MARK.len()).position(|w| w == MARK).unwrap() + MARK.len();
        let text = format!("host=10.1.2.3\nhttp_port=9090\nhttps_port=9443\npin={}\n", "AB".repeat(270));
        assert_eq!(&h[at..at + text.len()], text.as_bytes());
        assert!(h[at + text.len()..at + CFG_SIZE].iter().all(|&b| b == 0));
    }

    #[test]
    fn signature_files_are_recognised() {
        assert!(is_signature_file("META-INF/BB.RSA"));
        assert!(is_signature_file("META-INF/MANIFEST.MF"));
        assert!(!is_signature_file("META-INF/services/x"));
        assert!(!is_signature_file("assets/a.MF"));
    }
}
