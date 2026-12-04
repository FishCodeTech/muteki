use thiserror::Error;

pub const RESET_NO_ERROR: u16 = 0;
pub const RESET_PROTOCOL_ERROR: u16 = 1;
pub const RESET_INTERNAL_ERROR: u16 = 2;
pub const RESET_FLOW_CONTROL_ERROR: u16 = 3;
pub const RESET_CANCELLED: u16 = 4;
pub const RESET_UNAUTHORIZED: u16 = 5;
pub const RESET_REFUSED_STREAM: u16 = 6;
pub const RESET_PAYLOAD_TOO_LARGE: u16 = 7;

#[derive(Debug, Error)]
pub enum ChannelError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("compression error: {0}")]
    Compression(String),
    #[error("stream reset ({code}): {message}")]
    Reset { code: u16, message: String },
    #[error("goaway ({code}, last_stream_id={last_stream_id}): {reason}")]
    GoAway {
        last_stream_id: u32,
        code: u16,
        reason: String,
    },
    #[error("channel closed")]
    Closed,
    #[error("operation timed out")]
    Timeout,
    #[error("tls error: {0}")]
    Tls(String),
    #[error("invalid endpoint: {0}")]
    InvalidEndpoint(String),
    #[error("too many concurrent streams")]
    StreamLimit,
    #[error("handler error: {0}")]
    Handler(String),
}
