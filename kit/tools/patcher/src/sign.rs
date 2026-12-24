//! Signs the patched APK with APK Signature Scheme v2 (RSA 2048, PKCS #1 v1.5, SHA-256), and
//! keeps this computer's signing key.
//!
//! The game needs Android 8 or newer, and every Android from 7 on checks the v2 signature, so the
//! older JAR signature is not written. The key is made on first use and kept: an update of an
//! installed game must be signed with the same key, or Android refuses it.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey, EncodePublicKey};
use rsa::{Pkcs1v15Sign, RsaPrivateKey};
use sha2::{Digest, Sha256};

const KEY_FILE: &str = "sign-key.der";
const CERT_FILE: &str = "sign-cert.der";
const CHUNK: usize = 1 << 20;
const V2_BLOCK_ID: u32 = 0x7109_871a;
const RSA_PKCS1_SHA256: u32 = 0x0103;

pub struct SignKey {
    key: RsaPrivateKey,
    cert: Vec<u8>,
}

/// The folder that holds this computer's signing key.
pub fn default_dir() -> PathBuf {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if cfg!(windows) {
        env("APPDATA").unwrap_or_else(|| PathBuf::from(".")).join("Ringmaster")
    } else if cfg!(target_os = "macos") {
        env("HOME").unwrap_or_else(|| PathBuf::from(".")).join("Library/Application Support/Ringmaster")
    } else {
        env("XDG_CONFIG_HOME")
            .or_else(|| env("HOME").map(|h| h.join(".config")))
            .unwrap_or_else(|| PathBuf::from("."))
            .join("ringmaster")
    }
}

impl SignKey {
    /// Reads the key from `dir`, or makes one there. The flag says whether it was made now.
    pub fn load_or_make(dir: &Path) -> Result<(SignKey, bool), String> {
        let (kp, cp) = (dir.join(KEY_FILE), dir.join(CERT_FILE));
        if kp.exists() && cp.exists() {
            let der = std::fs::read(&kp).map_err(|e| format!("cannot read the signing key: {e}"))?;
            let key = RsaPrivateKey::from_pkcs8_der(&der).map_err(|_| "the signing key file is damaged".to_string())?;
            let cert = std::fs::read(&cp).map_err(|e| format!("cannot read the signing key: {e}"))?;
            return Ok((SignKey { key, cert }, false));
        }
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
        let made = SignKey::make()?;
        let der = made.key.to_pkcs8_der().map_err(|e| e.to_string())?;
        write_private(&kp, der.as_bytes()).map_err(|e| format!("cannot save the signing key: {e}"))?;
        std::fs::write(&cp, &made.cert).map_err(|e| format!("cannot save the signing key: {e}"))?;
        Ok((made, true))
    }

    fn make() -> Result<SignKey, String> {
        let key = RsaPrivateKey::new(&mut rand::thread_rng(), 2048).map_err(|e| e.to_string())?;
        let cert = certificate(&key)?;
        Ok(SignKey { key, cert })
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, String> {
        self.key.sign(Pkcs1v15Sign::new::<Sha256>(), &Sha256::digest(message)).map_err(|e| e.to_string())
    }

    fn public_der(&self) -> Result<Vec<u8>, String> {
        Ok(self.key.to_public_key().to_public_key_der().map_err(|e| e.to_string())?.as_bytes().to_vec())
    }
}

#[cfg(unix)]
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?.write_all(data)
}

#[cfg(not(unix))]
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, data)
}

// ---- a self-signed certificate, written by hand (DER) ------------------------------------------

fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let n = body.len();
    if n < 0x80 {
        out.push(n as u8);
    } else {
        let bytes: Vec<u8> = n.to_be_bytes().iter().copied().skip_while(|&b| b == 0).collect();
        out.push(0x80 | bytes.len() as u8);
        out.extend_from_slice(&bytes);
    }
    out.extend_from_slice(body);
    out
}

/// Year, month, day, hour, minute, second of a Unix time (UTC).
fn civil(secs: u64) -> (u64, u64, u64, u64, u64, u64) {
    let (days, rest) = (secs / 86400, secs % 86400);
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + u64::from(m <= 2);
    (y, m, d, rest / 3600, rest % 3600 / 60, rest % 60)
}

fn time(secs: u64) -> Vec<u8> {
    let (y, m, d, h, mi, s) = civil(secs);
    if (1950..2050).contains(&y) {
        tlv(0x17, format!("{:02}{m:02}{d:02}{h:02}{mi:02}{s:02}Z", y % 100).as_bytes())
    } else {
        tlv(0x18, format!("{y:04}{m:02}{d:02}{h:02}{mi:02}{s:02}Z").as_bytes())
    }
}

fn certificate(key: &RsaPrivateKey) -> Result<Vec<u8>, String> {
    const SHA256_RSA: [u8; 11] = [0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b];
    let alg = tlv(0x30, &[&SHA256_RSA[..], &[0x05, 0x00]].concat());
    let cn = tlv(0x30, &[&[0x06, 0x03, 0x55, 0x04, 0x03][..], &tlv(0x0c, b"Ringmaster local")].concat());
    let name = tlv(0x30, &tlv(0x31, &cn));
    let mut serial: [u8; 8] = rand::random();
    serial[0] = serial[0] & 0x7f | 0x40;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())?.as_secs();
    let validity = tlv(0x30, &[time(now.saturating_sub(86400)), time(now + 30 * 365 * 86400)].concat());
    let spki = key.to_public_key().to_public_key_der().map_err(|e| e.to_string())?;
    let tbs = tlv(
        0x30,
        &[
            tlv(0xa0, &tlv(0x02, &[2])),
            tlv(0x02, &serial),
            alg.clone(),
            name.clone(),
            validity,
            name,
            spki.as_bytes().to_vec(),
        ]
        .concat(),
    );
    let sig = key.sign(Pkcs1v15Sign::new::<Sha256>(), &Sha256::digest(&tbs)).map_err(|e| e.to_string())?;
    Ok(tlv(0x30, &[tbs, alg, tlv(0x03, &[&[0u8][..], &sig].concat())].concat()))
}

// ---- APK Signature Scheme v2 --------------------------------------------------------------------

/// `data` with its length in front (u32, little endian).
fn lp(data: &[u8]) -> Vec<u8> {
    let mut out = (data.len() as u32).to_le_bytes().to_vec();
    out.extend_from_slice(data);
    out
}

fn chunk_digest(chunk: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update([0xa5]);
    h.update((chunk.len() as u32).to_le_bytes());
    h.update(chunk);
    h.finalize().into()
}

/// The digest of the three parts of the file the signature covers: the entries, the central
/// directory and the end record (whose directory offset points at where the block will go).
fn content_digest(body: &mut File, body_len: u64, cd: &[u8], end: &[u8], cancel: &AtomicBool) -> Result<[u8; 32], String> {
    let mut digests = Vec::new();
    let mut count = 0u32;
    let mut buf = vec![0u8; CHUNK];
    let mut left = body_len;
    while left > 0 {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let n = left.min(CHUNK as u64) as usize;
        body.read_exact(&mut buf[..n]).map_err(|e| format!("cannot read back the new file: {e}"))?;
        digests.extend_from_slice(&chunk_digest(&buf[..n]));
        count += 1;
        left -= n as u64;
    }
    for part in [cd, end] {
        for c in part.chunks(CHUNK) {
            digests.extend_from_slice(&chunk_digest(c));
            count += 1;
        }
    }
    let mut h = Sha256::new();
    h.update([0x5a]);
    h.update(count.to_le_bytes());
    h.update(&digests);
    Ok(h.finalize().into())
}

/// The APK Signing Block that goes between the entries and the central directory. `body` is the
/// new file, read from its start for `body_len` bytes; `end` is the end record as it would be
/// with the directory right after the entries.
pub fn signing_block(
    body: &mut File,
    body_len: u64,
    cd: &[u8],
    end: &[u8],
    key: &SignKey,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, String> {
    let digest = content_digest(body, body_len, cd, end, cancel)?;
    let alg = RSA_PKCS1_SHA256.to_le_bytes();
    let digests = lp(&lp(&[&alg[..], &lp(&digest)].concat()));
    let certs = lp(&lp(&key.cert));
    let signed = [digests, certs, lp(&[])].concat();
    let signature = key.sign(&signed)?;
    let signatures = lp(&lp(&[&alg[..], &lp(&signature)].concat()));
    let signer = [lp(&signed), signatures, lp(&key.public_der()?)].concat();
    let value = lp(&lp(&signer));

    let mut pair = ((4 + value.len()) as u64).to_le_bytes().to_vec();
    pair.extend_from_slice(&V2_BLOCK_ID.to_le_bytes());
    pair.extend_from_slice(&value);
    let size = (pair.len() + 8 + 16) as u64;
    let mut block = size.to_le_bytes().to_vec();
    block.extend_from_slice(&pair);
    block.extend_from_slice(&size.to_le_bytes());
    block.extend_from_slice(b"APK Sig Block 42");
    Ok(block)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_right() {
        assert_eq!(civil(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(civil(951_782_400), (2000, 2, 29, 0, 0, 0));
        assert_eq!(civil(1_798_104_602), (2026, 12, 24, 9, 30, 2));
        assert_eq!(time(1_798_104_602), [&[0x17, 13][..], b"261224093002Z"].concat());
        assert_eq!(time(2_600_000_000)[0], 0x18);
    }

    #[test]
    fn lengths_are_written_the_der_way() {
        assert_eq!(tlv(0x04, &[7; 3]), vec![0x04, 3, 7, 7, 7]);
        assert_eq!(tlv(0x04, &[0; 200])[..3], [0x04, 0x81, 200]);
        assert_eq!(tlv(0x04, &[0; 300])[..4], [0x04, 0x82, 1, 44]);
    }

    #[test]
    fn the_key_is_made_once_and_read_back() {
        let dir = std::env::current_dir().unwrap().join("target").join(format!("key-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (a, made) = SignKey::load_or_make(&dir).unwrap();
        assert!(made);
        let (b, made) = SignKey::load_or_make(&dir).unwrap();
        assert!(!made);
        assert_eq!(a.cert, b.cert);
        assert_eq!(a.sign(b"x").unwrap(), b.sign(b"x").unwrap());
        assert_eq!(a.cert[0], 0x30);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
