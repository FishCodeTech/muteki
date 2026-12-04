pub mod pipe;
pub mod quic;
pub mod tcp;
pub mod tls;
#[cfg(unix)]
pub mod unix;
pub mod uri;
pub mod ws;

use crate::client::{Client, ClientConfig};
use crate::error::ChannelError;
use std::time::Duration;
use uri::ChannelEndpoint;

#[derive(Debug, Clone, Default)]
pub struct ConnectOptions {
    pub auth_token: Option<String>,
    pub desktop_control_token: Option<String>,
    pub peer_label: Option<String>,
    pub enable_zstd: Option<bool>,
    pub timeout: Option<Duration>,
}

pub async fn connect_endpoint(
    endpoint: &ChannelEndpoint,
    options: ConnectOptions,
) -> Result<Client, ChannelError> {
    let connect_fut = async {
        let mut cfg = ClientConfig {
            transport_name: endpoint.transport_name().to_owned(),
            enable_zstd: options.enable_zstd.unwrap_or_else(|| endpoint.default_zstd()),
            auth_token: options.auth_token,
            desktop_control_token: options.desktop_control_token,
            ..ClientConfig::default()
        };
        if let Some(label) = options.peer_label {
            cfg.peer_label = label;
        }

        match endpoint {
            ChannelEndpoint::Pipe => Err(ChannelError::InvalidEndpoint(
                "muteki+pipe://local must be connected via InProcessPipe::pair".into(),
            )),
            ChannelEndpoint::Unix { path } => {
                #[cfg(unix)]
                {
                    let stream = unix::connect_unix(path).await?;
                    Client::connect(stream, cfg).await
                }
                #[cfg(not(unix))]
                {
                    let _ = path;
                    Err(ChannelError::InvalidEndpoint(
                        "unix sockets are not supported on this platform".into(),
                    ))
                }
            }
            ChannelEndpoint::Tcp { host, port } => {
                let (stream, _) = tcp::connect_tcp(host, *port).await?;
                Client::connect(stream, cfg).await
            }
            ChannelEndpoint::Tls {
                host,
                port,
                pin_sha256,
            } => {
                let (stream, _) = tls::connect_tls(host, *port, *pin_sha256).await?;
                Client::connect(stream, cfg).await
            }
            ChannelEndpoint::Quic {
                host,
                port,
                pin_sha256,
            } => {
                let (stream, _) = quic::connect_quic(host, *port, *pin_sha256).await?;
                Client::connect(stream, cfg).await
            }
            ChannelEndpoint::Ws { url } | ChannelEndpoint::Http { origin: url } => {
                let ws_url = endpoint
                    .to_ws_channel_url()
                    .unwrap_or_else(|| url.clone());
                let stream = ws::connect_ws(&ws_url, None, cfg.auth_token.as_deref()).await?;
                Client::connect(stream, cfg).await
            }
            ChannelEndpoint::Wss { pin_sha256, .. }
            | ChannelEndpoint::Https { pin_sha256, .. } => {
                let ws_url = endpoint.to_ws_channel_url().ok_or_else(|| {
                    ChannelError::InvalidEndpoint("invalid wss endpoint".into())
                })?;
                let stream =
                    ws::connect_ws(&ws_url, *pin_sha256, cfg.auth_token.as_deref()).await?;
                Client::connect(stream, cfg).await
            }
        }
    };

    if let Some(dur) = options.timeout {
        tokio::time::timeout(dur, connect_fut)
            .await
            .map_err(|_| ChannelError::Timeout)?
    } else {
        connect_fut.await
    }
}
