use std::sync::{Arc, Once, OnceLock};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};

pub fn tls_roots() -> Arc<RootCertStore> {
    static ROOTS: OnceLock<Arc<RootCertStore>> = OnceLock::new();
    ROOTS
        .get_or_init(|| {
            let mut roots = RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let loaded = rustls_native_certs::load_native_certs();
            let added = add_system_certs(&mut roots, loaded.certs);
            tracing::debug!("added {added} system certificates to the TLS roots");
            if added == 0 {
                if let Some(error) = loaded.errors.first() {
                    tracing::warn!("could not read the system certificate store: {error}");
                }
            }
            Arc::new(roots)
        })
        .clone()
}

fn add_system_certs(roots: &mut RootCertStore, certs: Vec<CertificateDer<'static>>) -> usize {
    certs
        .into_iter()
        .filter_map(|cert| roots.add(cert).ok())
        .count()
}

pub(crate) fn install_crypto_provider() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

// Verifying configurations are shared by every client; one that accepts anything is never cached
pub(crate) fn client_config(accept_invalid_certs: bool, http1_only: bool) -> Arc<ClientConfig> {
    static VERIFIED: [OnceLock<Arc<ClientConfig>>; 2] = [OnceLock::new(), OnceLock::new()];
    if accept_invalid_certs {
        return Arc::new(build(true, http1_only));
    }
    VERIFIED[usize::from(http1_only)]
        .get_or_init(|| Arc::new(build(false, http1_only)))
        .clone()
}

fn build(accept_invalid_certs: bool, http1_only: bool) -> ClientConfig {
    install_crypto_provider();
    let mut config = ClientConfig::builder()
        .with_root_certificates(tls_roots())
        .with_no_client_auth();
    config.alpn_protocols = if http1_only {
        vec![b"http/1.1".to_vec()]
    } else {
        vec![b"h2".to_vec(), b"http/1.1".to_vec()]
    };
    if accept_invalid_certs {
        config
            .dangerous()
            .set_certificate_verifier(Arc::new(AcceptAnyCertificate));
    }
    config
}

#[derive(Debug)]
struct AcceptAnyCertificate;

impl ServerCertVerifier for AcceptAnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roots_are_built_once_and_hold_the_bundled_authorities() {
        assert!(tls_roots().len() >= webpki_roots::TLS_SERVER_ROOTS.len());
        assert!(Arc::ptr_eq(&tls_roots(), &tls_roots()));
    }

    #[test]
    fn certificates_that_are_not_trust_anchors_are_skipped() {
        let mut roots = RootCertStore::empty();
        let garbage = CertificateDer::from(vec![0u8, 1, 2, 3]);
        assert_eq!(add_system_certs(&mut roots, vec![garbage]), 0);
        assert!(roots.is_empty());
    }

    #[test]
    fn alpn_offers_h2_unless_limited_to_http11() {
        assert_eq!(
            client_config(false, false).alpn_protocols,
            vec![b"h2".to_vec(), b"http/1.1".to_vec()]
        );
        assert_eq!(
            client_config(false, true).alpn_protocols,
            vec![b"http/1.1".to_vec()]
        );
    }
}
