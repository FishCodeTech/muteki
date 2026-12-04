use crate::error::ChannelError;
use crate::transport::tls::{
    build_rustls_client_config, build_rustls_server_config, server_name_for_host, TlsCertMaterial,
};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{
    ClientConfig, Connection, Endpoint, IdleTimeout, RecvStream, SendStream, ServerConfig,
    TransportConfig,
};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

pub const QUIC_ALPN: &[u8] = b"muteki-ch/1";
pub const QUIC_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(10);
pub const QUIC_MAX_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

fn build_quic_transport_config() -> Result<Arc<TransportConfig>, ChannelError> {
    let mut transport = TransportConfig::default();
    transport.keep_alive_interval(Some(QUIC_KEEP_ALIVE_INTERVAL));
    let idle_timeout = IdleTimeout::try_from(QUIC_MAX_IDLE_TIMEOUT)
        .map_err(|e| ChannelError::Tls(format!("quic idle timeout config failed: {e}")))?;
    transport.max_idle_timeout(Some(idle_timeout));
    Ok(Arc::new(transport))
}

pub struct QuicByteStream {
    send: SendStream,
    recv: RecvStream,
    _conn: Connection,
}

impl QuicByteStream {
    pub fn new(send: SendStream, recv: RecvStream, conn: Connection) -> Self {
        Self {
            send,
            recv,
            _conn: conn,
        }
    }
}

impl AsyncRead for QuicByteStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.recv).poll_read(cx, buf)
    }
}

impl AsyncWrite for QuicByteStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        AsyncWrite::poll_write(Pin::new(&mut self.send), cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.send).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.send).poll_shutdown(cx)
    }
}

pub struct QuicListener {
    endpoint: Endpoint,
    local_addr: SocketAddr,
    fingerprint_sha256: [u8; 32],
    fingerprint_hex: String,
}

impl QuicListener {
    pub fn bind(addr: SocketAddr, material: &TlsCertMaterial) -> Result<Self, ChannelError> {
        let rustls_srv = build_rustls_server_config(material, &[QUIC_ALPN])?;
        let quic_crypto = QuicServerConfig::try_from(rustls_srv)
            .map_err(|e| ChannelError::Tls(format!("quic server crypto config failed: {e}")))?;
        let mut server_cfg = ServerConfig::with_crypto(Arc::new(quic_crypto));
        server_cfg.transport_config(build_quic_transport_config()?);
        let endpoint = Endpoint::server(server_cfg, addr)?;
        let local_addr = endpoint.local_addr()?;
        Ok(Self {
            endpoint,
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

    pub async fn accept(&self) -> Result<(QuicByteStream, SocketAddr), ChannelError> {
        let incoming = self
            .endpoint
            .accept()
            .await
            .ok_or(ChannelError::Closed)?;
        let conn = incoming
            .await
            .map_err(|e| ChannelError::Tls(format!("quic handshake failed: {e}")))?;
        let peer = conn.remote_address();
        let (send, recv) = conn
            .accept_bi()
            .await
            .map_err(|e| ChannelError::Protocol(format!("quic accept_bi failed: {e}")))?;
        Ok((QuicByteStream::new(send, recv, conn), peer))
    }
}

pub async fn connect_quic(
    host: &str,
    port: u16,
    pin_sha256: Option<[u8; 32]>,
) -> Result<(QuicByteStream, SocketAddr), ChannelError> {
    let mut addrs = tokio::net::lookup_host((host, port)).await?;
    let remote = addrs
        .next()
        .ok_or_else(|| ChannelError::InvalidEndpoint(format!("unable to resolve {host}:{port}")))?;

    let bind_addr = if remote.is_ipv6() {
        SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
    } else {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
    };

    let rustls_client = build_rustls_client_config(pin_sha256, &[QUIC_ALPN])?;
    let quic_crypto = QuicClientConfig::try_from(rustls_client)
        .map_err(|e| ChannelError::Tls(format!("quic client crypto config failed: {e}")))?;
    let mut client_cfg = ClientConfig::new(Arc::new(quic_crypto));
    client_cfg.transport_config(build_quic_transport_config()?);

    let mut endpoint = Endpoint::client(bind_addr)?;
    endpoint.set_default_client_config(client_cfg);

    let server_name = server_name_for_host(host)?;
    let sni = match server_name {
        rustls::pki_types::ServerName::DnsName(name) => name.as_ref().to_owned(),
        rustls::pki_types::ServerName::IpAddress(_) => "localhost".to_owned(),
        _ => "localhost".to_owned(),
    };

    let connecting = endpoint
        .connect(remote, &sni)
        .map_err(|e| ChannelError::Tls(format!("quic connect start failed: {e}")))?;
    let conn = connecting
        .await
        .map_err(|e| ChannelError::Tls(format!("quic handshake failed: {e}")))?;
    let (send, recv) = conn
        .open_bi()
        .await
        .map_err(|e| ChannelError::Protocol(format!("quic open_bi failed: {e}")))?;
    Ok((QuicByteStream::new(send, recv, conn), remote))
}
