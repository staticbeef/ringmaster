//! TLS setup: one listener, two certificates.
//!
//! - Names the device resolves to us (CDN discovery, SDK hosts) get `hosts.crt`, signed by our own CA,
//!   which the device trusts as a system CA. These clients check the CA and the host name normally.
//! - Everything else, in practice the game and login servers reached as `https://127.0.0.1/...` (no
//!   server name is sent for an IP address), gets `server.crt`. The client checks only its public
//!   key, against the key put in place of a built-in one at launch (see the README).

use std::path::Path;
use std::sync::Arc;

use rustls::crypto::ring::sign::any_supported_type;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;

#[derive(Debug)]
struct ByName {
    names: Vec<String>,
    hosts: Arc<CertifiedKey>,
    pinned: Arc<CertifiedKey>,
}

impl ResolvesServerCert for ByName {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        match hello.server_name() {
            Some(n) if self.names.iter().any(|h| h.eq_ignore_ascii_case(n)) => Some(self.hosts.clone()),
            _ => Some(self.pinned.clone()),
        }
    }
}

fn load(dir: &Path, crt: &str, key: &str) -> Result<Arc<CertifiedKey>, String> {
    let crt_path = dir.join(crt);
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(&crt_path)
        .map_err(|e| format!("{}: {e}", crt_path.display()))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("{}: {e}", crt_path.display()))?;
    let key_path = dir.join(key);
    let key = PrivateKeyDer::from_pem_file(&key_path).map_err(|e| format!("{}: {e}", key_path.display()))?;
    let signer = any_supported_type(&key).map_err(|e| format!("{}: {e}", key_path.display()))?;
    Ok(Arc::new(CertifiedKey::new(chain, signer)))
}

pub fn server_config(dir: &Path, names: Vec<String>) -> Result<rustls::ServerConfig, String> {
    let resolver = ByName {
        names,
        hosts: load(dir, "hosts.crt", "hosts.key")?,
        pinned: load(dir, "server.crt", "server.key")?,
    };
    // ring needs no C toolchain on Windows; its missing post-quantum key exchange does not matter here.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let mut cfg = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(resolver));
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(cfg)
}
