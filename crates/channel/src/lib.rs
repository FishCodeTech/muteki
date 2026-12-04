pub mod client;
pub mod codec;
pub mod error;
pub mod headers;
pub mod mux;
pub mod server;
pub mod transport;
pub mod wire;

pub trait ByteStream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static {}

impl<T> ByteStream for T where T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static {}

pub type BoxedByteStream = Box<dyn ByteStream>;

pub use client::{Client, ClientConfig};
pub use error::ChannelError;
pub use mux::{
    ChannelBody, ChannelDuplex, ChannelDuplexReceiver, ChannelDuplexSender, ChannelRequest,
    ChannelResponse, ChannelStats, DuplexMessage, HelloInfo,
};
pub use server::{BoxFuture, ChannelHandler, PeerContext, Server, ServerConfig};
pub use transport::pipe::InProcessPipe;
pub use transport::quic::{connect_quic, QuicByteStream, QuicListener, QUIC_ALPN};
pub use transport::tcp::{connect_tcp, TcpChannelListener};
pub use transport::tls::{
    build_rustls_client_config, build_rustls_server_config, connect_tls, load_or_generate_cert,
    sha256_fingerprint, PinnedServerCertVerifier, TlsCertMaterial, TlsChannelListener,
};
#[cfg(unix)]
pub use transport::unix::{connect_unix, UnixChannelListener};
pub use transport::uri::{format_pin_sha256, parse_pin_sha256, ChannelEndpoint};
pub use transport::ws::{connect_ws, ClientWsTransport, WsByteStream, WsFrame, WsMessage};
pub use transport::{connect_endpoint, ConnectOptions};
pub use wire::{
    OpKind, CAP_HDR_DICT, CAP_ZSTD, DEFAULT_CHUNK_SIZE, DEFAULT_CONN_WINDOW,
    DEFAULT_MAX_FRAME_SIZE, DEFAULT_STREAM_WINDOW, FLAG_BINARY, FLAG_COMPRESSED_ZSTD, FLAG_ERROR,
    FLAG_FIN,
};
