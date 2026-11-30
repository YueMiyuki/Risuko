use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::timeout;
use tokio_rustls::rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_rustls::rustls::{self, ClientConfig, DigitallySignedStruct, SignatureScheme};

pub(super) trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}

pub(super) type Stream = Box<dyn Io>;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Security {
    Plain,
    Tls { keyprint: Option<[u8; 32]> },
}

// hubs and peers present self-signed certificates; a keyprint, when one is known, pins the exact one
#[derive(Debug)]
struct Keyprint(Option<[u8; 32]>);

impl ServerCertVerifier for Keyprint {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match self.0 {
            Some(expected) if Sha256::digest(end_entity.as_ref()).as_slice() != expected => Err(
                rustls::Error::General("the certificate does not match the keyprint".into()),
            ),
            _ => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        if self.0.is_none() {
            return Ok(HandshakeSignatureValid::assertion());
        }
        verify_with_certificate_key(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        if self.0.is_none() {
            return Ok(HandshakeSignatureValid::assertion());
        }
        verify_with_certificate_key(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn der_item(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (first as usize, rest)
    } else {
        let count = (first & 0x7f) as usize;
        if count == 0 || count > 4 || rest.len() < count {
            return None;
        }
        let len = rest[..count]
            .iter()
            .fold(0usize, |acc, byte| (acc << 8) | *byte as usize);
        (len, &rest[count..])
    };
    (rest.len() >= len).then(|| (tag, &rest[..len], &rest[len..]))
}

fn public_key_of(certificate: &[u8]) -> Option<(&[u8], &[u8])> {
    let (0x30, certificate, _) = der_item(certificate)? else {
        return None;
    };
    let (0x30, mut fields, _) = der_item(certificate)? else {
        return None;
    };
    if let (0xa0, _, rest) = der_item(fields)? {
        fields = rest;
    }
    for expected in [0x02, 0x30, 0x30, 0x30, 0x30] {
        let (tag, _, rest) = der_item(fields)?;
        if tag != expected {
            return None;
        }
        fields = rest;
    }
    let (0x30, key_info, _) = der_item(fields)? else {
        return None;
    };
    let (0x30, algorithm, rest) = der_item(key_info)? else {
        return None;
    };
    let (0x03, bits, _) = der_item(rest)? else {
        return None;
    };
    let (&unused, key) = bits.split_first()?;
    (unused == 0).then_some((algorithm, key))
}

// peers still present X.509 v1 certificates, which the stock verifier refuses to read
fn verify_with_certificate_key(
    message: &[u8],
    cert: &CertificateDer<'_>,
    dss: &DigitallySignedStruct,
) -> Result<HandshakeSignatureValid, rustls::Error> {
    let (algorithm, key) = public_key_of(cert.as_ref())
        .ok_or_else(|| rustls::Error::General("the certificate could not be read".into()))?;
    let provider = rustls::crypto::ring::default_provider();
    let proven = provider
        .signature_verification_algorithms
        .mapping
        .iter()
        .filter(|(scheme, _)| *scheme == dss.scheme)
        .flat_map(|(_, candidates)| candidates.iter())
        .any(|candidate| {
            candidate.public_key_alg_id().as_ref() == algorithm
                && candidate
                    .verify_signature(key, message, dss.signature())
                    .is_ok()
        });
    if proven {
        Ok(HandshakeSignatureValid::assertion())
    } else {
        Err(rustls::Error::InvalidCertificate(
            rustls::CertificateError::BadSignature,
        ))
    }
}

fn tls_config(keyprint: Option<[u8; 32]>) -> Result<ClientConfig, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| error.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Keyprint(keyprint)))
        .with_no_client_auth();
    Ok(config)
}

pub(super) async fn open(
    proxy: &risuko_http::ProxyConnector,
    host: &str,
    port: u16,
    security: &Security,
) -> Result<Stream, String> {
    let stream = timeout(CONNECT_TIMEOUT, proxy.connect_tcp(host, port))
        .await
        .map_err(|_| format!("connecting to {host}:{port} timed out"))?
        .map_err(|error| format!("connecting to {host}:{port}: {error}"))?;
    let Security::Tls { keyprint } = security else {
        return Ok(Box::new(stream));
    };
    let name = ServerName::try_from(host.to_string())
        .or_else(|_| ServerName::try_from("adc.invalid".to_string()))
        .map_err(|error| error.to_string())?;
    let connector = tokio_rustls::TlsConnector::from(Arc::new(tls_config(*keyprint)?));
    let secured = timeout(CONNECT_TIMEOUT, connector.connect(name, stream))
        .await
        .map_err(|_| format!("the TLS handshake with {host}:{port} timed out"))?
        .map_err(|error| format!("TLS with {host}:{port}: {error}"))?;
    Ok(Box::new(secured))
}

pub(super) fn parse_keyprint(value: &str) -> Option<[u8; 32]> {
    let (algorithm, encoded) = value.split_once('/')?;
    if !algorithm.eq_ignore_ascii_case("SHA256") {
        return None;
    }
    data_encoding::BASE32_NOPAD
        .decode(encoded.to_ascii_uppercase().as_bytes())
        .ok()?
        .try_into()
        .ok()
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;
    use tokio_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
    use tokio_rustls::rustls::server::{ClientHello, ResolvesServerCert};
    use tokio_rustls::rustls::sign::CertifiedKey;
    use tokio_rustls::rustls::ServerConfig;

    use super::*;

    fn der(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        if content.len() < 0x80 {
            out.push(content.len() as u8);
        } else {
            let len = (content.len() as u32).to_be_bytes();
            let skip = len.iter().take_while(|byte| **byte == 0).count();
            out.push(0x80 | (4 - skip) as u8);
            out.extend_from_slice(&len[skip..]);
        }
        out.extend_from_slice(content);
        out
    }

    fn certificate(key_info: &[u8], version: Option<u8>) -> Vec<u8> {
        let algorithm = der(
            0x30,
            &[
                0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b, 0x05, 0x00,
            ],
        );
        let time = der(0x17, b"250101000000Z");
        let mut fields = Vec::new();
        if let Some(version) = version {
            fields.extend(der(0xa0, &der(0x02, &[version])));
        }
        fields.extend(der(0x02, &[1]));
        fields.extend(&algorithm);
        fields.extend(der(0x30, &[]));
        fields.extend(der(0x30, &[time.clone(), time].concat()));
        fields.extend(der(0x30, &[]));
        fields.extend(key_info);
        der(
            0x30,
            &[der(0x30, &fields), algorithm, der(0x03, &[0, 1, 2, 3])].concat(),
        )
    }

    #[derive(Debug)]
    struct Fixed(Arc<CertifiedKey>);

    impl ResolvesServerCert for Fixed {
        fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
            Some(self.0.clone())
        }
    }

    async fn serve(certificate: Vec<u8>, private_key: Vec<u8>) -> u16 {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(private_key));
        let signer = rustls::crypto::ring::sign::any_supported_type(&key).unwrap();
        let certified = CertifiedKey::new(vec![CertificateDer::from(certificate)], signer);
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(Fixed(Arc::new(certified))));
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(stream) = acceptor.accept(sock).await {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        drop(stream);
                    }
                });
            }
        });
        port
    }

    async fn handshake(port: u16, keyprint: Option<[u8; 32]>) -> Result<(), String> {
        let proxy = risuko_http::ProxyConnector::direct();
        open(&proxy, "127.0.0.1", port, &Security::Tls { keyprint })
            .await
            .map(|_| ())
    }

    #[test]
    fn the_key_is_read_from_old_and_current_certificate_layouts() {
        let key_info = der(
            0x30,
            &[der(0x30, &[0x06, 0x01, 0x2a]), der(0x03, &[0, 9, 8, 7])].concat(),
        );
        for version in [None, Some(2)] {
            let cert = certificate(&key_info, version);
            assert_eq!(
                public_key_of(&cert),
                Some((&[0x06, 0x01, 0x2a][..], &[9, 8, 7][..])),
                "{version:?}"
            );
        }
        let long = der(0x04, &[7u8; 300]);
        assert_eq!(
            der_item(&long).map(|(tag, content, rest)| (tag, content.len(), rest.len())),
            Some((0x04, 300, 0))
        );
        assert_eq!(public_key_of(&[0x30, 0x03, 0x02, 0x01]), None);
        assert_eq!(public_key_of(b"not a certificate"), None);
        assert_eq!(public_key_of(&[]), None);
    }

    #[tokio::test]
    async fn an_old_style_certificate_passes_only_with_its_keyprint_and_its_own_key() {
        let key = rcgen::KeyPair::generate().unwrap();
        let other = rcgen::KeyPair::generate().unwrap();
        let cert = certificate(&rcgen::PublicKeyData::subject_public_key_info(&key), None);
        let print: [u8; 32] = Sha256::digest(&cert).into();

        let honest = serve(cert.clone(), key.serialize_der()).await;
        handshake(honest, Some(print)).await.unwrap();
        handshake(honest, None).await.unwrap();
        let wrong = handshake(honest, Some([0u8; 32])).await.unwrap_err();
        assert!(wrong.contains("keyprint"), "{wrong}");

        let impostor = serve(cert, other.serialize_der()).await;
        let forged = handshake(impostor, Some(print)).await.unwrap_err();
        assert!(forged.contains("BadSignature"), "{forged}");
    }

    #[test]
    fn keyprints_are_sha256_in_base32() {
        let print = [9u8; 32];
        let text = format!("SHA256/{}", data_encoding::BASE32_NOPAD.encode(&print));
        assert_eq!(parse_keyprint(&text), Some(print));
        assert_eq!(parse_keyprint(&text.to_ascii_lowercase()), Some(print));
        assert_eq!(parse_keyprint("SHA1/AAAA"), None);
        assert_eq!(parse_keyprint("SHA256/AAAA"), None);
        assert_eq!(parse_keyprint("nothing"), None);
    }

    #[test]
    fn a_pinned_certificate_must_match_and_an_unpinned_one_is_accepted() {
        let cert = CertificateDer::from(vec![1u8, 2, 3, 4]);
        let name = ServerName::try_from("hub.example").unwrap();
        let check = |keyprint| {
            Keyprint(keyprint)
                .verify_server_cert(&cert, &[], &name, &[], UnixTime::now())
                .is_ok()
        };
        let matching: [u8; 32] = Sha256::digest([1u8, 2, 3, 4]).into();
        assert!(check(None));
        assert!(check(Some(matching)));
        assert!(!check(Some([0u8; 32])));
    }
}
