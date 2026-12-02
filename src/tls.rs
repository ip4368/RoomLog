//! Optional TLS (with mutual TLS) for cluster traffic, from the environment:
//!
//! * `CLUSTER_TLS_CERT` / `CLUSTER_TLS_KEY`: this process's certificate chain
//!   and key (PEM). Servers present it; clients present it for mTLS. Issue one
//!   per node/router/control with `serverAuth`+`clientAuth` from your
//!   internal CA — that certificate *is* the per-node identity.
//! * `CLUSTER_TLS_CA`: CA bundle (PEM). Clients trust only it; servers require
//!   client certificates signed by it (mTLS).
//! * `CLUSTER_REQUIRE_TLS=1`: refuse to start cluster processes without TLS.
//!
//! With none of these set, cluster traffic stays plain HTTP (HMAC identities
//! in `cluster` still authenticate requests) and startup warns. User-facing
//! HTTPS remains Caddy's job; this module covers control/node/router hops,
//! plus the node app listener when a certificate is configured.

use std::io::BufReader;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

#[derive(Clone, Debug)]
pub struct TlsFiles {
    pub cert: PathBuf,
    pub key: PathBuf,
    pub ca: Option<PathBuf>,
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty()).map(PathBuf::from)
}

pub fn require_tls() -> bool {
    matches!(std::env::var("CLUSTER_REQUIRE_TLS").as_deref(), Ok("1" | "true" | "yes"))
}

/// The configured certificate files, if any. Both cert and key, or neither.
pub fn tls_files_from_env() -> Result<Option<TlsFiles>, String> {
    match (env_path("CLUSTER_TLS_CERT"), env_path("CLUSTER_TLS_KEY")) {
        (Some(cert), Some(key)) => Ok(Some(TlsFiles { cert, key, ca: env_path("CLUSTER_TLS_CA") })),
        (None, None) => {
            if require_tls() {
                Err("CLUSTER_REQUIRE_TLS=1 but CLUSTER_TLS_CERT/CLUSTER_TLS_KEY are not set".into())
            } else {
                Ok(None)
            }
        }
        _ => Err("Set both CLUSTER_TLS_CERT and CLUSTER_TLS_KEY (or neither)".into()),
    }
}

pub fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn read(path: &PathBuf, what: &str) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("Can't read {what} {}: {e}", path.display()))
}

pub fn load_certs(path: &PathBuf) -> Result<Vec<CertificateDer<'static>>, String> {
    let bytes = read(path, "certificate")?;
    let mut reader = BufReader::new(&bytes[..]);
    rustls_pemfile::certs(&mut reader).collect::<Result<Vec<_>, _>>().map_err(|e| format!("{}: {e}", path.display()))
}

fn load_key(path: &PathBuf) -> Result<PrivateKeyDer<'static>, String> {
    let bytes = read(path, "private key")?;
    let mut reader = BufReader::new(&bytes[..]);
    rustls_pemfile::private_key(&mut reader)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .ok_or_else(|| format!("{}: no private key found", path.display()))
}

fn load_roots(ca: &PathBuf) -> Result<RootCertStore, String> {
    let mut roots = RootCertStore::empty();
    for cert in load_certs(ca)? {
        roots.add(cert).map_err(|e| format!("{}: {e}", ca.display()))?;
    }
    Ok(roots)
}

/// Server side: this process's certificate. With `require_client` and a CA,
/// clients must present a certificate from that CA (mTLS — cluster hops).
/// Without it (browser-facing listeners), no client certificate is asked for.
pub fn server_config(files: &TlsFiles, require_client: bool) -> Result<Arc<ServerConfig>, String> {
    let certs = load_certs(&files.cert)?;
    if certs.is_empty() {
        return Err(format!("{}: no certificates found", files.cert.display()));
    }
    let key = load_key(&files.key)?;
    let builder = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?;
    let config = match (&files.ca, require_client) {
        (Some(ca), true) => {
            let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(load_roots(ca)?), provider())
                .build()
                .map_err(|e| e.to_string())?;
            builder.with_client_cert_verifier(verifier).with_single_cert(certs, key)
        }
        _ => builder.with_no_client_auth().with_single_cert(certs, key),
    }
    .map_err(|e| e.to_string())?;
    Ok(Arc::new(config))
}

/// Client side: trust the configured CA (system roots when unset) and
/// present this process's certificate when one is configured.
pub fn client_config(files: Option<&TlsFiles>) -> Result<Arc<ClientConfig>, String> {
    let roots = match files.and_then(|f| f.ca.as_ref()) {
        Some(ca) => load_roots(ca)?,
        None => {
            let mut roots = RootCertStore::empty();
            let native = rustls_native_certs::load_native_certs();
            for cert in native.certs {
                let _ = roots.add(cert);
            }
            if roots.is_empty() && !native.errors.is_empty() {
                return Err(format!("loading system root certificates: {:?}", native.errors[0]));
            }
            roots
        }
    };
    let builder = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots);
    let config = match files {
        Some(f) => builder
            .with_client_auth_cert(load_certs(&f.cert)?, load_key(&f.key)?)
            .map_err(|e| e.to_string())?,
        None => builder.with_no_client_auth(),
    };
    Ok(Arc::new(config))
}

/// `ureq` version of [`client_config`] for the (blocking) control client.
pub fn ureq_tls_config(files: Option<&TlsFiles>) -> Result<Option<ureq::tls::TlsConfig>, String> {
    use ureq::tls::{Certificate, ClientCert, PrivateKey, RootCerts, TlsConfig};
    let Some(files) = files else { return Ok(None) };
    if files.ca.is_none() {
        // Client cert only: still worth presenting to an mTLS control service.
    }
    let mut builder = TlsConfig::builder();
    if let Some(ca_path) = &files.ca {
        let pem = read(ca_path, "CA bundle")?;
        let mut certs: Vec<Certificate<'static>> = Vec::new();
        // Certificate::from_pem takes the first cert; split bundles per block.
        let text = String::from_utf8_lossy(&pem);
        for part in text.split("-----BEGIN CERTIFICATE-----").skip(1) {
            let block = format!("-----BEGIN CERTIFICATE-----{part}");
            certs.push(Certificate::from_pem(block.as_bytes()).map_err(|e| format!("{}: {e}", ca_path.display()))?);
        }
        if certs.is_empty() {
            return Err(format!("{}: no certificates found", ca_path.display()));
        }
        builder = builder.root_certs(RootCerts::new_with_certs(&certs));
    }
    let cert_pem = read(&files.cert, "certificate")?;
    let mut chain: Vec<Certificate<'static>> = Vec::new();
    let text = String::from_utf8_lossy(&cert_pem);
    for part in text.split("-----BEGIN CERTIFICATE-----").skip(1) {
        let block = format!("-----BEGIN CERTIFICATE-----{part}");
        chain.push(Certificate::from_pem(block.as_bytes()).map_err(|e| format!("{}: {e}", files.cert.display()))?);
    }
    let key_pem = read(&files.key, "private key")?;
    let key = PrivateKey::from_pem(&key_pem).map_err(|e| format!("{}: {e}", files.key.display()))?;
    builder = builder.client_cert(Some(ClientCert::new_with_certs(&chain, key)));
    Ok(Some(builder.build()))
}

/// An axum listener that terminates TLS (mTLS when a CA is configured).
pub struct TlsListener {
    tcp: TcpListener,
    acceptor: TlsAcceptor,
}

impl TlsListener {
    pub async fn bind(bind: &str, config: Arc<ServerConfig>) -> std::io::Result<Self> {
        Ok(TlsListener { tcp: TcpListener::bind(bind).await?, acceptor: TlsAcceptor::from(config) })
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (stream, addr) = match self.tcp.accept().await {
                Ok(v) => v,
                Err(e) => {
                    tracing::error!("tls accept: {e}");
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    continue;
                }
            };
            match self.acceptor.accept(stream).await {
                Ok(tls) => return (tls, addr),
                Err(e) => tracing::debug!("tls handshake from {addr} failed: {e}"),
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}
