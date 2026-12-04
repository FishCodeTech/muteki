use crate::error::ChannelError;
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelEndpoint {
    Pipe,
    Unix {
        path: PathBuf,
    },
    Tcp {
        host: String,
        port: u16,
    },
    Tls {
        host: String,
        port: u16,
        pin_sha256: Option<[u8; 32]>,
    },
    Quic {
        host: String,
        port: u16,
        pin_sha256: Option<[u8; 32]>,
    },
    Ws {
        url: String,
    },
    Wss {
        url: String,
        pin_sha256: Option<[u8; 32]>,
    },
    Http {
        origin: String,
    },
    Https {
        origin: String,
        pin_sha256: Option<[u8; 32]>,
    },
}

pub fn parse_pin_sha256(raw: &str) -> Result<[u8; 32], ChannelError> {
    let hex_part = raw
        .strip_prefix("sha256:")
        .or_else(|| raw.strip_prefix("SHA256:"))
        .unwrap_or(raw);
    if hex_part.len() != 64 {
        return Err(ChannelError::InvalidEndpoint(
            "pin sha256 must be 64 hex characters".into(),
        ));
    }
    let decoded = hex::decode(hex_part)
        .map_err(|e| ChannelError::InvalidEndpoint(format!("invalid sha256 pin hex: {e}")))?;
    let mut out = [0u8; 32];
    out.copy_from_slice(&decoded);
    Ok(out)
}

pub fn format_pin_sha256(pin: &[u8; 32]) -> String {
    format!("sha256:{}", hex::encode(pin))
}

fn extract_pin_from_url(url: &Url) -> Result<Option<[u8; 32]>, ChannelError> {
    for (k, v) in url.query_pairs() {
        if k == "pin" {
            return parse_pin_sha256(&v).map(Some);
        }
    }
    Ok(None)
}

fn require_host_port(url: &Url) -> Result<(String, u16), ChannelError> {
    let host = url
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| ChannelError::InvalidEndpoint("missing host".into()))?;
    let host_clean = host.trim_start_matches('[').trim_end_matches(']').to_owned();
    let port = url
        .port()
        .ok_or_else(|| ChannelError::InvalidEndpoint("missing port".into()))?;
    Ok((host_clean, port))
}

fn format_host(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    }
}

fn build_ws_target_url(url: &Url, scheme: &str) -> Result<String, ChannelError> {
    let host = url
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| ChannelError::InvalidEndpoint("missing host".into()))?;
    let mut out = format!("{scheme}://{host}");
    if let Some(port) = url.port() {
        out.push_str(&format!(":{port}"));
    }
    let path = url.path();
    if path.is_empty() || path == "/" {
        out.push_str("/api/channel");
    } else {
        out.push_str(path);
    }
    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| k != "pin")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if !pairs.is_empty() {
        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in pairs {
            ser.append_pair(&k, &v);
        }
        out.push('?');
        out.push_str(&ser.finish());
    }
    Ok(out)
}

impl ChannelEndpoint {
    pub fn parse(raw: &str) -> Result<Self, ChannelError> {
        let trimmed = raw.trim();
        let url = Url::parse(trimmed)
            .map_err(|e| ChannelError::InvalidEndpoint(format!("invalid uri: {e}")))?;
        match url.scheme() {
            "muteki+pipe" => {
                if url.host_str().unwrap_or("local") != "local" {
                    return Err(ChannelError::InvalidEndpoint(
                        "muteki+pipe host must be 'local'".into(),
                    ));
                }
                Ok(Self::Pipe)
            }
            "muteki+unix" => {
                let path = url.path();
                if path.is_empty() || path == "/" {
                    return Err(ChannelError::InvalidEndpoint(
                        "muteki+unix requires a socket path".into(),
                    ));
                }
                Ok(Self::Unix {
                    path: PathBuf::from(path),
                })
            }
            "muteki+tcp" => {
                let (host, port) = require_host_port(&url)?;
                Ok(Self::Tcp { host, port })
            }
            "muteki+tls" => {
                let (host, port) = require_host_port(&url)?;
                let pin_sha256 = extract_pin_from_url(&url)?;
                Ok(Self::Tls {
                    host,
                    port,
                    pin_sha256,
                })
            }
            "muteki+quic" => {
                let (host, port) = require_host_port(&url)?;
                let pin_sha256 = extract_pin_from_url(&url)?;
                Ok(Self::Quic {
                    host,
                    port,
                    pin_sha256,
                })
            }
            "muteki+ws" => {
                let ws_url = build_ws_target_url(&url, "ws")?;
                Ok(Self::Ws { url: ws_url })
            }
            "muteki+wss" => {
                let pin_sha256 = extract_pin_from_url(&url)?;
                let wss_url = build_ws_target_url(&url, "wss")?;
                Ok(Self::Wss {
                    url: wss_url,
                    pin_sha256,
                })
            }
            "http" => {
                let host = url
                    .host_str()
                    .filter(|h| !h.is_empty())
                    .ok_or_else(|| ChannelError::InvalidEndpoint("missing host".into()))?;
                let mut origin = format!("http://{host}");
                if let Some(port) = url.port() {
                    origin.push_str(&format!(":{port}"));
                }
                Ok(Self::Http { origin })
            }
            "https" => {
                let host = url
                    .host_str()
                    .filter(|h| !h.is_empty())
                    .ok_or_else(|| ChannelError::InvalidEndpoint("missing host".into()))?;
                let mut origin = format!("https://{host}");
                if let Some(port) = url.port() {
                    origin.push_str(&format!(":{port}"));
                }
                let pin_sha256 = extract_pin_from_url(&url)?;
                Ok(Self::Https { origin, pin_sha256 })
            }
            other => Err(ChannelError::InvalidEndpoint(format!(
                "unsupported scheme: {other}"
            ))),
        }
    }

    pub fn transport_name(&self) -> &'static str {
        match self {
            Self::Pipe => "pipe",
            Self::Unix { .. } => "unix",
            Self::Tcp { .. } => "tcp",
            Self::Tls { .. } => "tls",
            Self::Quic { .. } => "quic",
            Self::Ws { .. } | Self::Http { .. } => "ws",
            Self::Wss { .. } | Self::Https { .. } => "wss",
        }
    }

    pub fn default_zstd(&self) -> bool {
        !matches!(self, Self::Pipe | Self::Unix { .. })
    }

    pub fn to_ws_channel_url(&self) -> Option<String> {
        match self {
            Self::Ws { url } | Self::Wss { url, .. } => Some(url.clone()),
            Self::Http { origin } => Some(format!(
                "{}/api/channel",
                origin.replacen("http://", "ws://", 1)
            )),
            Self::Https { origin, .. } => Some(format!(
                "{}/api/channel",
                origin.replacen("https://", "wss://", 1)
            )),
            _ => None,
        }
    }
}

impl FromStr for ChannelEndpoint {
    type Err = ChannelError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for ChannelEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pipe => write!(f, "muteki+pipe://local"),
            Self::Unix { path } => write!(f, "muteki+unix://{}", path.display()),
            Self::Tcp { host, port } => write!(f, "muteki+tcp://{}:{port}", format_host(host)),
            Self::Tls {
                host,
                port,
                pin_sha256,
            } => {
                write!(f, "muteki+tls://{}:{port}", format_host(host))?;
                if let Some(pin) = pin_sha256 {
                    write!(f, "?pin={}", format_pin_sha256(pin))?;
                }
                Ok(())
            }
            Self::Quic {
                host,
                port,
                pin_sha256,
            } => {
                write!(f, "muteki+quic://{}:{port}", format_host(host))?;
                if let Some(pin) = pin_sha256 {
                    write!(f, "?pin={}", format_pin_sha256(pin))?;
                }
                Ok(())
            }
            Self::Ws { url } => {
                let rest = url.strip_prefix("ws://").unwrap_or(url);
                write!(f, "muteki+ws://{rest}")
            }
            Self::Wss { url, pin_sha256 } => {
                let rest = url.strip_prefix("wss://").unwrap_or(url);
                write!(f, "muteki+wss://{rest}")?;
                if let Some(pin) = pin_sha256 {
                    let sep = if rest.contains('?') { '&' } else { '?' };
                    write!(f, "{sep}pin={}", format_pin_sha256(pin))?;
                }
                Ok(())
            }
            Self::Http { origin } => write!(f, "{origin}"),
            Self::Https { origin, pin_sha256 } => {
                write!(f, "{origin}")?;
                if let Some(pin) = pin_sha256 {
                    write!(f, "?pin={}", format_pin_sha256(pin))?;
                }
                Ok(())
            }
        }
    }
}
