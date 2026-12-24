//! One small edit in the APK's binary AndroidManifest.xml: switching a content provider off.
//!
//! The game's only provider is Firebase's start-up provider. Android runs providers before any
//! other code of the app, so Firebase starts, and tries to reach Google, before our helper is
//! loaded. With the provider switched off nothing of Firebase runs that early; if the game asks
//! for Firebase later, that happens under the helper's connection filter.
//!
//! The edit keeps the file's size: in that provider's tag the attribute `android:exported=false`
//! becomes `android:enabled=false` (only the attribute's name changes; "not exported" is the
//! default for a provider anyway). Attributes stay in the order Android wants (by resource id).

const RES_NAME: u32 = 0x0101_0003;
const RES_ENABLED: u32 = 0x0101_000e;
const RES_EXPORTED: u32 = 0x0101_0010;
const CHUNK_STRINGS: u16 = 0x0001;
const CHUNK_RES_MAP: u16 = 0x0180;
const CHUNK_START_TAG: u16 = 0x0102;
const TYPE_STRING: u8 = 0x03;
const TYPE_BOOL: u8 = 0x12;

fn u16le(b: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?) as usize)
}

fn u32le(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// The strings of a string pool chunk that starts at `at`.
fn strings(b: &[u8], at: usize) -> Option<Vec<String>> {
    let count = u32le(b, at + 8)? as usize;
    let utf8 = u32le(b, at + 16)? & 0x100 != 0;
    let start = at + u32le(b, at + 20)? as usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let mut p = start + u32le(b, at + 28 + 4 * i)? as usize;
        if utf8 {
            // two lengths, each one or two bytes: characters, then bytes
            p += if *b.get(p)? & 0x80 != 0 { 2 } else { 1 };
            let mut n = *b.get(p)? as usize;
            p += 1;
            if n & 0x80 != 0 {
                n = (n & 0x7f) << 8 | *b.get(p)? as usize;
                p += 1;
            }
            out.push(String::from_utf8_lossy(b.get(p..p + n)?).into_owned());
        } else {
            let mut n = u16le(b, p)?;
            p += 2;
            if n & 0x8000 != 0 {
                n = (n & 0x7fff) << 16 | u16le(b, p)?;
                p += 2;
            }
            let units: Vec<u16> = (0..n).map(|k| u16le(b, p + 2 * k).map(|v| v as u16)).collect::<Option<_>>()?;
            out.push(String::from_utf16_lossy(&units));
        }
    }
    Some(out)
}

/// The manifest with the provider of class `class` switched off. `Ok(None)` when it already is.
pub fn disable_provider(manifest: &[u8], class: &str) -> Result<Option<Vec<u8>>, String> {
    let bad = || "the game's manifest has a layout this tool does not know".to_string();
    let mut names: Vec<String> = Vec::new();
    let mut res_map: Vec<u32> = Vec::new();
    let mut at = u16le(manifest, 2).ok_or_else(bad)?;
    while at + 8 <= manifest.len() {
        let kind = u16le(manifest, at).ok_or_else(bad)? as u16;
        let head = u16le(manifest, at + 2).ok_or_else(bad)?;
        let size = u32le(manifest, at + 4).ok_or_else(bad)? as usize;
        if size < 8 || at + size > manifest.len() {
            return Err(bad());
        }
        match kind {
            CHUNK_STRINGS => names = strings(manifest, at).ok_or_else(bad)?,
            CHUNK_RES_MAP => res_map = (0..(size - head) / 4).map(|i| u32le(manifest, at + head + 4 * i)).collect::<Option<_>>().ok_or_else(bad)?,
            CHUNK_START_TAG => {
                let body = at + head;
                let tag = u32le(manifest, body + 4).ok_or_else(bad)? as usize;
                if names.get(tag).map(String::as_str) == Some("provider") {
                    let first = body + u16le(manifest, body + 8).ok_or_else(bad)?;
                    let each = u16le(manifest, body + 10).ok_or_else(bad)?;
                    let count = u16le(manifest, body + 12).ok_or_else(bad)?;
                    if each < 20 || first + each * count > at + size {
                        return Err(bad());
                    }
                    // (position, resource id, value type, value)
                    let mut attrs = Vec::with_capacity(count);
                    for i in 0..count {
                        let p = first + each * i;
                        let name = u32le(manifest, p + 4).ok_or_else(bad)? as usize;
                        let res = res_map.get(name).copied().unwrap_or(0);
                        attrs.push((p, res, manifest[p + 15], u32le(manifest, p + 16).ok_or_else(bad)?));
                    }
                    let is_ours = attrs.iter().any(|&(_, res, kind, data)| {
                        res == RES_NAME && kind == TYPE_STRING && names.get(data as usize).map(String::as_str) == Some(class)
                    });
                    if is_ours {
                        if let Some(&(_, _, kind, data)) = attrs.iter().find(|a| a.1 == RES_ENABLED) {
                            return if kind == TYPE_BOOL && data == 0 { Ok(None) } else { Err(bad()) };
                        }
                        let enabled = res_map.iter().position(|&r| r == RES_ENABLED).ok_or_else(bad)?;
                        let &(p, _, kind, data) = attrs.iter().find(|a| a.1 == RES_EXPORTED).ok_or_else(bad)?;
                        if kind != TYPE_BOOL || data != 0 {
                            return Err(bad());
                        }
                        let mut out = manifest.to_vec();
                        out[p + 4..p + 8].copy_from_slice(&(enabled as u32).to_le_bytes());
                        return Ok(Some(out));
                    }
                }
            }
            _ => {}
        }
        at += size;
    }
    Err(format!("the game's manifest has no provider {class}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(kind: u16, head: &[u8], body: &[u8]) -> Vec<u8> {
        let mut c = kind.to_le_bytes().to_vec();
        c.extend_from_slice(&((8 + head.len()) as u16).to_le_bytes());
        c.extend_from_slice(&((8 + head.len() + body.len()) as u32).to_le_bytes());
        c.extend_from_slice(head);
        c.extend_from_slice(body);
        c
    }

    fn attr(name: u32, kind: u8, data: u32) -> Vec<u8> {
        let mut a = [0u32.to_le_bytes(), name.to_le_bytes(), u32::MAX.to_le_bytes()].concat();
        a.extend_from_slice(&[8, 0, 0, kind]);
        a.extend_from_slice(&data.to_le_bytes());
        a
    }

    /// A manifest with one provider tag: strings 0 name, 1 enabled, 2 exported, 3 provider, 4 the class.
    fn sample(utf8: bool, third: Vec<u8>) -> Vec<u8> {
        let words = ["name", "enabled", "exported", "provider", "a.B"];
        let (mut offsets, mut data) = (Vec::new(), Vec::new());
        for w in words {
            offsets.extend_from_slice(&(data.len() as u32).to_le_bytes());
            if utf8 {
                data.extend_from_slice(&[w.len() as u8, w.len() as u8]);
                data.extend_from_slice(w.as_bytes());
                data.push(0);
            } else {
                data.extend_from_slice(&(w.len() as u16).to_le_bytes());
                data.extend(w.encode_utf16().flat_map(u16::to_le_bytes));
                data.extend_from_slice(&[0, 0]);
            }
        }
        let head = [5u32, 0, if utf8 { 0x100 } else { 0 }, 28 + 20, 0].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>();
        let pool = chunk(CHUNK_STRINGS, &head, &[offsets, data].concat());
        let map = chunk(CHUNK_RES_MAP, &[], &[RES_NAME, RES_ENABLED, RES_EXPORTED].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>());
        let mut ext = [u32::MAX.to_le_bytes(), 3u32.to_le_bytes()].concat();
        ext.extend([20u16, 20, 2, 0, 0, 0].iter().flat_map(|v| v.to_le_bytes()));
        ext.extend(attr(0, TYPE_STRING, 4));
        ext.extend(third);
        let tag = chunk(CHUNK_START_TAG, &[0; 8], &ext);
        let body = [pool, map, tag].concat();
        let mut file = vec![3, 0, 8, 0];
        file.extend_from_slice(&((8 + body.len()) as u32).to_le_bytes());
        file.extend(body);
        file
    }

    #[test]
    fn the_provider_is_switched_off_in_place() {
        for utf8 in [false, true] {
            let src = sample(utf8, attr(2, TYPE_BOOL, 0));
            let out = disable_provider(&src, "a.B").unwrap().unwrap();
            assert_eq!(out.len(), src.len());
            let changed: Vec<usize> = (0..src.len()).filter(|&i| src[i] != out[i]).collect();
            assert_eq!(changed.len(), 1);
            assert_eq!((src[changed[0]], out[changed[0]]), (2, 1));
            assert_eq!(disable_provider(&out, "a.B"), Ok(None));
            assert!(disable_provider(&src, "a.C").is_err());
        }
    }

    #[test]
    fn an_unexpected_tag_is_refused() {
        assert!(disable_provider(&sample(false, attr(2, TYPE_BOOL, u32::MAX)), "a.B").is_err());
        assert!(disable_provider(&sample(false, attr(1, TYPE_BOOL, u32::MAX)), "a.B").is_err());
        assert!(disable_provider(&[3, 0, 8, 0, 9, 0, 0, 0, 1], "a.B").is_err());
        assert!(disable_provider(&[], "a.B").is_err());
    }
}
