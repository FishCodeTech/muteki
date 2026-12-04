use crate::error::ChannelError;
use crate::headers::{
    decode_headers, decode_path, encode_headers, encode_path, read_opt_str, read_str,
    write_opt_str, write_str,
};
use bytes::{Buf, BufMut, Bytes, BytesMut};
use http::{HeaderMap, Method, StatusCode};
use std::cell::RefCell;
use std::io::Read;

thread_local! {
    static ZSTD_COMPRESSOR: RefCell<Option<zstd::bulk::Compressor<'static>>> = const { RefCell::new(None) };
    static ZSTD_DECOMPRESSOR: RefCell<Option<zstd::bulk::Decompressor<'static>>> = const { RefCell::new(None) };
}

fn compress_zstd(data: &[u8]) -> std::io::Result<Vec<u8>> {
    ZSTD_COMPRESSOR.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(zstd::bulk::Compressor::new(ZSTD_LEVEL)?);
        }
        let res = slot
            .as_mut()
            .expect("zstd compressor initialized")
            .compress(data);
        if res.is_err() {
            *slot = None;
        }
        res
    })
}

pub const MAGIC: [u8; 4] = *b"MTK1";
pub const PROTOCOL_VERSION: u16 = 1;
pub const PREFACE_LEN: usize = 8;
pub const FRAME_HEADER_LEN: usize = 9;

pub const CAP_ZSTD: u16 = 1 << 0;
pub const CAP_HDR_DICT: u16 = 1 << 1;

pub const FLAG_FIN: u8 = 0x01;
pub const FLAG_COMPRESSED_ZSTD: u8 = 0x02;
pub const FLAG_BINARY: u8 = 0x04;
pub const FLAG_ERROR: u8 = 0x08;

pub const DEFAULT_MAX_FRAME_SIZE: u32 = 16 * 1024 * 1024;
pub const DEFAULT_CHUNK_SIZE: usize = 64 * 1024;
pub const ZSTD_THRESHOLD: usize = 512;
pub const ZSTD_LEVEL: i32 = 3;
pub const DEFAULT_STREAM_WINDOW: u32 = 2 * 1024 * 1024;
pub const DEFAULT_CONN_WINDOW: u32 = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum OpKind {
    Rpc = 0,
    EventStream = 1,
    DuplexStream = 2,
}

impl OpKind {
    pub fn from_u8(v: u8) -> Result<Self, ChannelError> {
        match v {
            0 => Ok(Self::Rpc),
            1 => Ok(Self::EventStream),
            2 => Ok(Self::DuplexStream),
            other => Err(ChannelError::Protocol(format!("invalid op_kind: {other}"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameType {
    Hello = 0x01,
    Ping = 0x02,
    Pong = 0x03,
    GoAway = 0x04,
    WindowUpdate = 0x05,
    OpenReq = 0x10,
    OpenRes = 0x11,
    Data = 0x12,
    Reset = 0x13,
    AuthUpdate = 0x14,
}

impl FrameType {
    pub fn from_u8(v: u8) -> Result<Self, ChannelError> {
        match v {
            0x01 => Ok(Self::Hello),
            0x02 => Ok(Self::Ping),
            0x03 => Ok(Self::Pong),
            0x04 => Ok(Self::GoAway),
            0x05 => Ok(Self::WindowUpdate),
            0x10 => Ok(Self::OpenReq),
            0x11 => Ok(Self::OpenRes),
            0x12 => Ok(Self::Data),
            0x13 => Ok(Self::Reset),
            0x14 => Ok(Self::AuthUpdate),
            other => Err(ChannelError::Protocol(format!(
                "unknown frame type: {other:#x}"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelloPayload {
    pub negotiated_flags: u16,
    pub max_frame_size: u32,
    pub initial_stream_window: u32,
    pub initial_conn_window: u32,
    pub auth_token: Option<String>,
    pub desktop_control_token: Option<String>,
    pub peer_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoAwayPayload {
    pub last_stream_id: u32,
    pub code: u16,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenReqPayload {
    pub op_kind: OpKind,
    pub method: Method,
    pub path_and_query: String,
    pub headers: HeaderMap,
    pub body: Bytes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenResPayload {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetPayload {
    pub code: u16,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameBody {
    Hello(HelloPayload),
    Ping([u8; 8]),
    Pong([u8; 8]),
    GoAway(GoAwayPayload),
    WindowUpdate(u32),
    OpenReq(OpenReqPayload),
    OpenRes(OpenResPayload),
    Data(Bytes),
    Reset(ResetPayload),
    AuthUpdate(Option<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub stream_id: u32,
    pub flags: u8,
    pub body: FrameBody,
}

impl Frame {
    pub fn frame_type(&self) -> FrameType {
        match &self.body {
            FrameBody::Hello(_) => FrameType::Hello,
            FrameBody::Ping(_) => FrameType::Ping,
            FrameBody::Pong(_) => FrameType::Pong,
            FrameBody::GoAway(_) => FrameType::GoAway,
            FrameBody::WindowUpdate(_) => FrameType::WindowUpdate,
            FrameBody::OpenReq(_) => FrameType::OpenReq,
            FrameBody::OpenRes(_) => FrameType::OpenRes,
            FrameBody::Data(_) => FrameType::Data,
            FrameBody::Reset(_) => FrameType::Reset,
            FrameBody::AuthUpdate(_) => FrameType::AuthUpdate,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct EncodeOptions {
    pub use_zstd: bool,
    pub use_hdr_dict: bool,
    pub compressible: bool,
    pub max_frame_size: u32,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        Self {
            use_zstd: true,
            use_hdr_dict: true,
            compressible: false,
            max_frame_size: DEFAULT_MAX_FRAME_SIZE,
        }
    }
}

pub fn encode_preface(capabilities: u16) -> [u8; PREFACE_LEN] {
    let mut out = [0u8; PREFACE_LEN];
    out[0..4].copy_from_slice(&MAGIC);
    out[4..6].copy_from_slice(&PROTOCOL_VERSION.to_be_bytes());
    out[6..8].copy_from_slice(&capabilities.to_be_bytes());
    out
}

pub fn decode_preface(bytes: &[u8; PREFACE_LEN]) -> Result<u16, ChannelError> {
    if bytes[0..4] != MAGIC {
        return Err(ChannelError::Protocol("invalid protocol magic".into()));
    }
    let version = u16::from_be_bytes([bytes[4], bytes[5]]);
    if version != PROTOCOL_VERSION {
        return Err(ChannelError::Protocol(format!(
            "unsupported protocol version: {version}"
        )));
    }
    Ok(u16::from_be_bytes([bytes[6], bytes[7]]))
}

pub fn is_compressible_content_type(content_type: Option<&str>) -> bool {
    let Some(raw) = content_type else {
        return false;
    };
    let mime = raw.split(';').next().unwrap_or("").trim();
    mime.eq_ignore_ascii_case("application/json")
        || mime.eq_ignore_ascii_case("application/x-ndjson")
        || mime.eq_ignore_ascii_case("application/javascript")
        || mime.eq_ignore_ascii_case("image/svg+xml")
        || mime.eq_ignore_ascii_case("application/problem+json")
        || mime
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("text/"))
        || mime.to_ascii_lowercase().ends_with("+json")
}

pub fn headers_content_type(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
}

fn encode_method(buf: &mut BytesMut, method: &Method) -> Result<(), ChannelError> {
    let code = match *method {
        Method::GET => 0,
        Method::POST => 1,
        Method::PUT => 2,
        Method::PATCH => 3,
        Method::DELETE => 4,
        Method::HEAD => 5,
        Method::OPTIONS => 6,
        _ => 255,
    };
    buf.put_u8(code);
    if code == 255 {
        write_str(buf, method.as_str())?;
    }
    Ok(())
}

fn decode_method(buf: &mut &[u8]) -> Result<Method, ChannelError> {
    if !buf.has_remaining() {
        return Err(ChannelError::Protocol("missing method byte".into()));
    }
    let code = buf.get_u8();
    match code {
        0 => Ok(Method::GET),
        1 => Ok(Method::POST),
        2 => Ok(Method::PUT),
        3 => Ok(Method::PATCH),
        4 => Ok(Method::DELETE),
        5 => Ok(Method::HEAD),
        6 => Ok(Method::OPTIONS),
        255 => {
            let s = read_str(buf)?;
            Method::from_bytes(s.as_bytes())
                .map_err(|e| ChannelError::Protocol(format!("invalid method: {e}")))
        }
        other => Err(ChannelError::Protocol(format!(
            "invalid method code: {other}"
        ))),
    }
}

pub fn encode_payload(frame: &Frame, use_hdr_dict: bool) -> Result<Bytes, ChannelError> {
    let mut buf = BytesMut::new();
    match &frame.body {
        FrameBody::Hello(h) => {
            buf.put_u16(h.negotiated_flags);
            buf.put_u32(h.max_frame_size);
            buf.put_u32(h.initial_stream_window);
            buf.put_u32(h.initial_conn_window);
            write_opt_str(&mut buf, h.auth_token.as_deref())?;
            write_opt_str(&mut buf, h.desktop_control_token.as_deref())?;
            write_str(&mut buf, &h.peer_label)?;
        }
        FrameBody::Ping(nonce) | FrameBody::Pong(nonce) => {
            buf.extend_from_slice(nonce);
        }
        FrameBody::GoAway(g) => {
            buf.put_u32(g.last_stream_id);
            buf.put_u16(g.code);
            write_str(&mut buf, &g.reason)?;
        }
        FrameBody::WindowUpdate(delta) => {
            buf.put_u32(*delta);
        }
        FrameBody::OpenReq(req) => {
            buf.put_u8(req.op_kind as u8);
            encode_method(&mut buf, &req.method)?;
            encode_path(&mut buf, &req.path_and_query)?;
            encode_headers(&mut buf, &req.headers, use_hdr_dict)?;
            buf.extend_from_slice(&req.body);
        }
        FrameBody::OpenRes(res) => {
            buf.put_u16(res.status.as_u16());
            encode_headers(&mut buf, &res.headers, use_hdr_dict)?;
            buf.extend_from_slice(&res.body);
        }
        FrameBody::Data(data) => {
            buf.extend_from_slice(data);
        }
        FrameBody::Reset(r) => {
            buf.put_u16(r.code);
            write_str(&mut buf, &r.message)?;
        }
        FrameBody::AuthUpdate(token) => {
            write_opt_str(&mut buf, token.as_deref())?;
        }
    }
    Ok(buf.freeze())
}

pub fn encode_frame(frame: &Frame, opts: EncodeOptions) -> Result<Bytes, ChannelError> {
    let (wire, _, _) = encode_frame_with_stats(frame, opts)?;
    Ok(wire)
}

pub fn encode_frame_with_stats(
    frame: &Frame,
    opts: EncodeOptions,
) -> Result<(Bytes, usize, usize), ChannelError> {
    let raw_payload = encode_payload(frame, opts.use_hdr_dict)?;
    let raw_len = raw_payload.len();
    let mut flags = frame.flags & !FLAG_COMPRESSED_ZSTD;

    let supports_zstd_payload = matches!(
        frame.body,
        FrameBody::OpenReq(_) | FrameBody::OpenRes(_) | FrameBody::Data(_)
    );
    let mut wire_payload = raw_payload.clone();
    if opts.use_zstd
        && opts.compressible
        && supports_zstd_payload
        && raw_len >= ZSTD_THRESHOLD
        && let Ok(compressed) = compress_zstd(&raw_payload)
        && compressed.len() < raw_len
    {
        wire_payload = Bytes::from(compressed);
        flags |= FLAG_COMPRESSED_ZSTD;
    }

    let wire_len = wire_payload.len();
    let max_frame = opts.max_frame_size.min(DEFAULT_MAX_FRAME_SIZE) as usize;
    if wire_len > max_frame || wire_len > 0x00ff_ffff {
        return Err(ChannelError::Protocol(format!(
            "frame payload size {wire_len} exceeds max {max_frame}"
        )));
    }

    let mut out = BytesMut::with_capacity(FRAME_HEADER_LEN + wire_len);
    out.put_u8(frame.frame_type() as u8);
    out.put_u8(flags);
    out.put_u32(frame.stream_id);
    let len_u32 = wire_len as u32;
    out.put_u8(((len_u32 >> 16) & 0xff) as u8);
    out.put_u8(((len_u32 >> 8) & 0xff) as u8);
    out.put_u8((len_u32 & 0xff) as u8);
    out.extend_from_slice(&wire_payload);
    Ok((out.freeze(), raw_len, wire_len))
}

pub fn decode_frame_header(header: [u8; FRAME_HEADER_LEN]) -> Result<(FrameType, u8, u32, usize), ChannelError> {
    let frame_type = FrameType::from_u8(header[0])?;
    let flags = header[1];
    let stream_id = u32::from_be_bytes([header[2], header[3], header[4], header[5]]);
    let payload_len =
        ((header[6] as usize) << 16) | ((header[7] as usize) << 8) | (header[8] as usize);
    Ok((frame_type, flags, stream_id, payload_len))
}

fn decompress_zstd(data: &[u8], max_uncompressed: usize) -> Result<Bytes, ChannelError> {
    match zstd::zstd_safe::get_frame_content_size(data) {
        Ok(Some(size)) => {
            let expected = usize::try_from(size).map_err(|_| {
                ChannelError::Compression("zstd decompressed payload exceeds limit".into())
            })?;
            if expected > max_uncompressed {
                return Err(ChannelError::Compression(
                    "zstd decompressed payload exceeds limit".into(),
                ));
            }
            let out = ZSTD_DECOMPRESSOR
                .with(|cell| {
                    let mut slot = cell.borrow_mut();
                    if slot.is_none() {
                        *slot = Some(zstd::bulk::Decompressor::new()?);
                    }
                    let res = slot
                        .as_mut()
                        .expect("zstd decompressor initialized")
                        .decompress(data, expected);
                    if res.is_err() {
                        *slot = None;
                    }
                    res
                })
                .map_err(|e| ChannelError::Compression(format!("zstd decompress failed: {e}")))?;
            if out.len() > max_uncompressed {
                return Err(ChannelError::Compression(
                    "zstd decompressed payload exceeds limit".into(),
                ));
            }
            Ok(Bytes::from(out))
        }
        Ok(None) => {
            let decoder = zstd::stream::read::Decoder::new(data).map_err(|e| {
                ChannelError::Compression(format!("zstd decoder init failed: {e}"))
            })?;
            let mut limited = decoder.take((max_uncompressed + 1) as u64);
            let mut out = Vec::new();
            limited
                .read_to_end(&mut out)
                .map_err(|e| ChannelError::Compression(format!("zstd decompress failed: {e}")))?;
            if out.len() > max_uncompressed {
                return Err(ChannelError::Compression(
                    "zstd decompressed payload exceeds limit".into(),
                ));
            }
            out.shrink_to_fit();
            Ok(Bytes::from(out))
        }
        Err(_) => Err(ChannelError::Compression("invalid zstd frame header".into())),
    }
}

pub fn decode_frame(
    header: [u8; FRAME_HEADER_LEN],
    payload: &[u8],
    max_frame_size: u32,
) -> Result<(Frame, usize), ChannelError> {
    let (frame_type, flags, stream_id, payload_len) = decode_frame_header(header)?;
    if payload.len() != payload_len {
        return Err(ChannelError::Protocol("payload length mismatch".into()));
    }
    let limit = (max_frame_size.min(DEFAULT_MAX_FRAME_SIZE) as usize).saturating_add(65536);
    let raw_bytes: Bytes = if (flags & FLAG_COMPRESSED_ZSTD) != 0 {
        if !matches!(
            frame_type,
            FrameType::OpenReq | FrameType::OpenRes | FrameType::Data
        ) {
            return Err(ChannelError::Protocol(
                "compression flag invalid for control frame".into(),
            ));
        }
        decompress_zstd(payload, limit)?
    } else {
        Bytes::copy_from_slice(payload)
    };
    let raw_len = raw_bytes.len();
    let mut cursor: &[u8] = &raw_bytes;

    let body = match frame_type {
        FrameType::Hello => {
            if stream_id != 0 {
                return Err(ChannelError::Protocol("Hello must use stream_id 0".into()));
            }
            if cursor.remaining() < 14 {
                return Err(ChannelError::Protocol("truncated Hello payload".into()));
            }
            let negotiated_flags = cursor.get_u16();
            let max_frame_size = cursor.get_u32();
            let initial_stream_window = cursor.get_u32();
            let initial_conn_window = cursor.get_u32();
            let auth_token = read_opt_str(&mut cursor)?;
            let desktop_control_token = read_opt_str(&mut cursor)?;
            let peer_label = read_str(&mut cursor)?;
            FrameBody::Hello(HelloPayload {
                negotiated_flags,
                max_frame_size,
                initial_stream_window,
                initial_conn_window,
                auth_token,
                desktop_control_token,
                peer_label,
            })
        }
        FrameType::Ping => {
            if stream_id != 0 || cursor.remaining() != 8 {
                return Err(ChannelError::Protocol("invalid Ping frame".into()));
            }
            let mut nonce = [0u8; 8];
            cursor.copy_to_slice(&mut nonce);
            FrameBody::Ping(nonce)
        }
        FrameType::Pong => {
            if stream_id != 0 || cursor.remaining() != 8 {
                return Err(ChannelError::Protocol("invalid Pong frame".into()));
            }
            let mut nonce = [0u8; 8];
            cursor.copy_to_slice(&mut nonce);
            FrameBody::Pong(nonce)
        }
        FrameType::GoAway => {
            if stream_id != 0 || cursor.remaining() < 6 {
                return Err(ChannelError::Protocol("invalid GoAway frame".into()));
            }
            let last_stream_id = cursor.get_u32();
            let code = cursor.get_u16();
            let reason = read_str(&mut cursor)?;
            FrameBody::GoAway(GoAwayPayload {
                last_stream_id,
                code,
                reason,
            })
        }
        FrameType::WindowUpdate => {
            if cursor.remaining() != 4 {
                return Err(ChannelError::Protocol("invalid WindowUpdate frame".into()));
            }
            FrameBody::WindowUpdate(cursor.get_u32())
        }
        FrameType::OpenReq => {
            if stream_id == 0 || !cursor.has_remaining() {
                return Err(ChannelError::Protocol("invalid OpenReq frame".into()));
            }
            let op_kind = OpKind::from_u8(cursor.get_u8())?;
            let method = decode_method(&mut cursor)?;
            let path_and_query = decode_path(&mut cursor)?;
            let headers = decode_headers(&mut cursor)?;
            let body = Bytes::copy_from_slice(cursor);
            cursor = &[];
            FrameBody::OpenReq(OpenReqPayload {
                op_kind,
                method,
                path_and_query,
                headers,
                body,
            })
        }
        FrameType::OpenRes => {
            if stream_id == 0 || cursor.remaining() < 2 {
                return Err(ChannelError::Protocol("invalid OpenRes frame".into()));
            }
            let status_code = cursor.get_u16();
            let status = StatusCode::from_u16(status_code).map_err(|e| {
                ChannelError::Protocol(format!("invalid status code {status_code}: {e}"))
            })?;
            let headers = decode_headers(&mut cursor)?;
            let body = Bytes::copy_from_slice(cursor);
            cursor = &[];
            FrameBody::OpenRes(OpenResPayload {
                status,
                headers,
                body,
            })
        }
        FrameType::Data => {
            if stream_id == 0 {
                return Err(ChannelError::Protocol("Data frame on stream 0".into()));
            }
            let data = Bytes::copy_from_slice(cursor);
            cursor = &[];
            FrameBody::Data(data)
        }
        FrameType::Reset => {
            if stream_id == 0 || cursor.remaining() < 2 {
                return Err(ChannelError::Protocol("invalid Reset frame".into()));
            }
            let code = cursor.get_u16();
            let message = read_str(&mut cursor)?;
            FrameBody::Reset(ResetPayload { code, message })
        }
        FrameType::AuthUpdate => {
            if stream_id != 0 {
                return Err(ChannelError::Protocol(
                    "AuthUpdate must use stream_id 0".into(),
                ));
            }
            let token = read_opt_str(&mut cursor)?;
            FrameBody::AuthUpdate(token)
        }
    };

    if !cursor.is_empty() {
        return Err(ChannelError::Protocol(
            "trailing bytes in decoded frame".into(),
        ));
    }

    Ok((
        Frame {
            stream_id,
            flags: flags & !FLAG_COMPRESSED_ZSTD,
            body,
        },
        raw_len,
    ))
}
