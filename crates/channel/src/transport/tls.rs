use crate::error::ChannelError;
use crate::transport::tcp::connect_tcp;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::ring::default_provider;
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, Error as RustlsError, RootCertStore, SignatureScheme};
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use subtle::ConstantTimeEq;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{client::TlsStream as ClientTlsStream, server::TlsStream as ServerTlsStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};

#[derive(Debug, Clone)]
pub struct TlsCertMaterial {
    pub cert_pem: String,
    pub key_pem: String,
    pub cert_der: Vec<u8>,
    pub fingerprint_sha256: [u8; 32],
    pub fingerprint_hex: String,
}

pub fn sha256_fingerprint(cert_der: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(cert_der);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

pub fn load_or_generate_cert(
    dir: &Path,
    san_hosts: &[String],
) -> Result<TlsCertMaterial, ChannelError> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }

    let cert_path = dir.join("cert.pem");
    let key_path = dir.join("key.pem");

    if cert_path.is_file()
        && key_path.is_file()
        && let (Ok(cert_pem), Ok(key_pem)) = (
            std::fs::read_to_string(&cert_path),
            std::fs::read_to_string(&key_path),
        )
        && let (Ok(cert_der), Ok(_)) = (
            CertificateDer::from_pem_slice(cert_pem.as_bytes()),
            PrivateKeyDer::from_pem_slice(key_pem.as_bytes()),
        )
    {
        let der_vec = cert_der.as_ref().to_vec();
        let fp = sha256_fingerprint(&der_vec);
        let fp_hex = hex::encode(fp);
        return Ok(TlsCertMaterial {
            cert_pem,
            key_pem,
            cert_der: der_vec,
            fingerprint_sha256: fp,
            fingerprint_hex: fp_hex,
        });
    }

    let mut sans = vec![
        "localhost".to_owned(),
        "127.0.0.1".to_owned(),
        "::1".to_owned(),
    ];
    for host in san_hosts {
        let trimmed = host.trim();
        if !trimmed.is_empty() && !sans.iter().any(|existing| existing == trimmed) {
            sans.push(trimmed.to_owned());
        }
    }

    let certified = rcgen::generate_simple_self_signed(sans)
        .map_err(|e| ChannelError::Tls(format!("certificate generation failed: {e}")))?;
    let cert_pem = certified.cert.pem();
    let key_pem = certified.signing_key.serialize_pem();
    let cert_der = certified.cert.der().to_vec();
    let fp = sha256_fingerprint(&cert_der);
    let fp_hex = hex::encode(fp);

    let tmp_cert = dir.join(".cert.pem.tmp");
    let tmp_key = dir.join(".key.pem.tmp");
    std::fs::write(&tmp_cert, cert_pem.as_bytes())?;
    std::fs::write(&tmp_key, key_pem.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp_key, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp_cert, &cert_path)?;
    std::fs::rename(&tmp_key, &key_path)?;

    Ok(TlsCertMaterial {
        cert_pem,
        key_pem,
        cert_der,
        fingerprint_sha256: fp,
        fingerprint_hex: fp_hex,
    })
}

#[derive(Debug)]
pub struct PinnedServerCertVerifier {
    expected_sha256: [u8; 32],
    provider: Arc<CryptoProvider>,
}

impl PinnedServerCertVerifier {
    pub fn new(expected_sha256: [u8; 32]) -> Self {
        Self {
            expected_sha256,
            provider: Arc::new(default_provider()),
        }
    }
}

impl ServerCertVerifier for PinnedServerCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        let actual = sha256_fingerprint(end_entity.as_ref());
        if bool::from(actual.ct_eq(&self.expected_sha256)) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(RustlsError::InvalidCertificate(
                rustls::CertificateError::BadSignature,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub fn build_rustls_server_config(
    material: &TlsCertMaterial,
    alpn: &[&[u8]],
) -> Result<Arc<rustls::ServerConfig>, ChannelError> {
    let cert_der = CertificateDer::from(material.cert_der.clone());
    let key_der = PrivateKeyDer::from_pem_slice(material.key_pem.as_bytes())
        .map_err(|e| ChannelError::Tls(format!("invalid private key pem: {e}")))?;

    let provider = Arc::new(default_provider());
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| ChannelError::Tls(format!("tls server protocol config failed: {e}")))?
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .map_err(|e| ChannelError::Tls(format!("tls server cert config failed: {e}")))?;

    cfg.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    Ok(Arc::new(cfg))
}

pub fn build_rustls_client_config(
    pin_sha256: Option<[u8; 32]>,
    alpn: &[&[u8]],
) -> Result<Arc<rustls::ClientConfig>, ChannelError> {
    let provider = Arc::new(default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| ChannelError::Tls(format!("tls client protocol config failed: {e}")))?;

    let mut cfg = if let Some(pin) = pin_sha256 {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedServerCertVerifier::new(pin)))
            .with_no_client_auth()
    } else {
        let roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        builder
            .with_root_certificates(roots)
            .with_no_client_auth()
    };

    cfg.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    Ok(Arc::new(cfg))
}

pub fn server_name_for_host(host: &str) -> Result<ServerName<'static>, ChannelError> {
    let clean = host.trim_start_matches('[').trim_end_matches(']');
    ServerName::try_from(clean.to_owned())
        .map_err(|e| ChannelError::Tls(format!("invalid server name '{host}': {e}")))
}

pub struct TlsChannelListener {
    listener: TcpListener,
    acceptor: TlsAcceptor,
    local_addr: SocketAddr,
    fingerprint_sha256: [u8; 32],
    fingerprint_hex: String,
}

impl TlsChannelListener {
    pub async fn bind(
        addr: SocketAddr,
        material: &TlsCertMaterial,
    ) -> Result<Self, ChannelError> {
        let server_cfg = build_rustls_server_config(material, &[b"muteki-ch/1"])?;
        let listener = TcpListener::bind(addr).await?;
        let local_addr = listener.local_addr()?;
        Ok(Self {
            listener,
            acceptor: TlsAcceptor::from(server_cfg),
            local_addr,
            fingerprint_sha256: material.fingerprint_sha256,
            fingerprint_hex: material.fingerprint_hex.clone(),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn fingerprint_sha256(&self) -> [u8; 32] {
        self.fingerprint_sha256
    }

    pub fn fingerprint_hex(&self) -> &str {
        &self.fingerprint_hex
    }

    pub async fn accept(&self) -> Result<(ServerTlsStream<TcpStream>, SocketAddr), ChannelError> {
        let (tcp, peer) = self.listener.accept().await?;
        let _ = tcp.set_nodelay(true);
        let tls = self
            .acceptor
            .accept(tcp)
            .await
            .map_err(|e| ChannelError::Tls(format!("tls accept failed: {e}")))?;
        Ok((tls, peer))
    }
}

pub async fn connect_tls(
    host: &str,
    port: u16,
    pin_sha256: Option<[u8; 32]>,
) -> Result<(ClientTlsStream<TcpStream>, SocketAddr), ChannelError> {
    let (tcp, peer) = connect_tcp(host, port).await?;
    let client_cfg = build_rustls_client_config(pin_sha256, &[b"muteki-ch/1"])?;
    let connector = TlsConnector::from(client_cfg);
    let server_name = server_name_for_host(host)?;
    let stream = connector
        .connect(server_name, tcp)
        .await
        .map_err(|e| ChannelError::Tls(format!("tls handshake failed: {e}")))?;
    Ok((stream, peer))
}
