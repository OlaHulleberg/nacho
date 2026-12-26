use rustls::{ClientConfig, RootCertStore};
use std::sync::Arc;

fn with_fallback(mut roots: RootCertStore) -> RootCertStore {
    if roots.is_empty() {
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    }
    roots
}

fn config(roots: RootCertStore) -> Result<ClientConfig, String> {
    ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|err| err.to_string())
        .map(|builder| {
            builder
                .with_root_certificates(with_fallback(roots))
                .with_no_client_auth()
        })
}

pub(super) fn websocket() -> Result<Arc<ClientConfig>, String> {
    let mut roots = RootCertStore::empty();
    if !cfg!(any(target_os = "android", feature = "mobile")) {
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    }
    config(roots).map(Arc::new)
}

pub(super) fn http() -> Result<reqwest::ClientBuilder, String> {
    let builder = reqwest::Client::builder();
    if cfg!(any(target_os = "android", feature = "mobile")) {
        let mut tls = config(RootCertStore::empty())?;
        tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        return Ok(builder.tls_backend_preconfigured(tls));
    }
    Ok(builder)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn websocket_without_native_certs_uses_webpki() {
        let roots = with_fallback(RootCertStore::empty());
        assert!(!roots.is_empty());
        assert_eq!(roots.len(), webpki_roots::TLS_SERVER_ROOTS.len());
        assert!(websocket().is_ok());
    }
}
