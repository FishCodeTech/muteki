use crate::error::ChannelError;
use bytes::{Buf, BufMut, BytesMut};
use http::{HeaderMap, HeaderName, HeaderValue};

pub const PATH_PREFIXES: &[(u8, &str)] = &[
    (0x01, "/api/threads/"),
    (0x02, "/api/runs/"),
    (0x03, "/api/settings/"),
    (0x04, "/api/src/"),
    (0x05, "/api/competitions/"),
    (0x06, "/api/auth/"),
    (0x07, "/api/workspaces/"),
    (0x08, "/api/operations/"),
    (0x09, "/api/"),
];

pub const STATIC_HEADER_NAMES: [&str; 48] = [
    "accept",
    "accept-encoding",
    "accept-language",
    "authorization",
    "cache-control",
    "connection",
    "content-disposition",
    "content-encoding",
    "content-length",
    "content-type",
    "cookie",
    "date",
    "etag",
    "expect",
    "expires",
    "host",
    "if-match",
    "if-modified-since",
    "if-none-match",
    "keep-alive",
    "last-modified",
    "location",
    "origin",
    "pragma",
    "range",
    "referer",
    "retry-after",
    "sec-websocket-accept",
    "sec-websocket-key",
    "sec-websocket-protocol",
    "sec-websocket-version",
    "server",
    "set-cookie",
    "te",
    "transfer-encoding",
    "upgrade",
    "user-agent",
    "vary",
    "www-authenticate",
    "x-content-type-options",
    "x-desktop-control",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
    "x-muteki-desktop-proxy",
    "x-muteki-service-id",
    "x-request-id",
    "last-event-id",
];

pub const STATIC_HEADER_VALUES: [&str; 32] = [
    "application/json",
    "application/json; charset=utf-8",
    "text/plain; charset=utf-8",
    "text/html; charset=utf-8",
    "text/event-stream",
    "text/css; charset=utf-8",
    "application/javascript; charset=utf-8",
    "application/octet-stream",
    "application/x-ndjson",
    "image/svg+xml",
    "image/png",
    "image/webp",
    "no-cache",
    "no-store",
    "no-cache, no-transform",
    "nosniff",
    "*/*",
    "application/json, text/plain, */*",
    "gzip, deflate, br",
    "keep-alive",
    "close",
    "Origin",
    "1",
    "0",
    "true",
    "false",
    "text/plain",
    "text/html",
    "application/pdf",
    "multipart/form-data",
    "application/x-www-form-urlencoded",
    "muteki-app://workbench",
];

const MAX_HEADERS: usize = 512;

pub fn write_varint(buf: &mut BytesMut, mut value: u32) {
    while value >= 0x80 {
        buf.put_u8(((value as u8) & 0x7f) | 0x80);
        value >>= 7;
    }
    buf.put_u8(value as u8);
}

pub fn read_varint(buf: &mut &[u8]) -> Result<u32, ChannelError> {
    let mut result: u32 = 0;
    let mut shift: u32 = 0;
    for _ in 0..5 {
        if !buf.has_remaining() {
            return Err(ChannelError::Protocol("unexpected eof reading varint".into()));
        }
        let byte = buf.get_u8();
        let low = (byte & 0x7f) as u32;
        if shift == 28 && low > 0x0f {
            return Err(ChannelError::Protocol("varint overflow".into()));
        }
        result |= low << shift;
        if (byte & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
    }
    Err(ChannelError::Protocol("varint exceeds 5 bytes".into()))
}

pub fn write_str(buf: &mut BytesMut, value: &str) -> Result<(), ChannelError> {
    let len = u32::try_from(value.len())
        .map_err(|_| ChannelError::Protocol("string too large".into()))?;
    write_varint(buf, len);
    buf.extend_from_slice(value.as_bytes());
    Ok(())
}

pub fn read_str(buf: &mut &[u8]) -> Result<String, ChannelError> {
    let len = read_varint(buf)? as usize;
    if buf.remaining() < len {
        return Err(ChannelError::Protocol("truncated string payload".into()));
    }
    let slice = &buf[..len];
    buf.advance(len);
    std::str::from_utf8(slice)
        .map(ToOwned::to_owned)
        .map_err(|_| ChannelError::Protocol("invalid utf-8 string".into()))
}

pub fn write_opt_str(buf: &mut BytesMut, value: Option<&str>) -> Result<(), ChannelError> {
    match value {
        Some(s) => {
            buf.put_u8(0x01);
            write_str(buf, s)
        }
        None => {
            buf.put_u8(0x00);
            Ok(())
        }
    }
}

pub fn read_opt_str(buf: &mut &[u8]) -> Result<Option<String>, ChannelError> {
    if !buf.has_remaining() {
        return Err(ChannelError::Protocol("truncated optional string tag".into()));
    }
    match buf.get_u8() {
        0x00 => Ok(None),
        0x01 => read_str(buf).map(Some),
        other => Err(ChannelError::Protocol(format!(
            "invalid optional string tag: {other}"
        ))),
    }
}

pub fn encode_path(buf: &mut BytesMut, path_and_query: &str) -> Result<(), ChannelError> {
    for &(token, prefix) in PATH_PREFIXES {
        if let Some(suffix) = path_and_query.strip_prefix(prefix) {
            buf.put_u8(token);
            return write_str(buf, suffix);
        }
    }
    buf.put_u8(0x00);
    write_str(buf, path_and_query)
}

pub fn decode_path(buf: &mut &[u8]) -> Result<String, ChannelError> {
    if !buf.has_remaining() {
        return Err(ChannelError::Protocol("missing path prefix token".into()));
    }
    let token = buf.get_u8();
    let suffix = read_str(buf)?;
    if token == 0x00 {
        return Ok(suffix);
    }
    for &(t, prefix) in PATH_PREFIXES {
        if t == token {
            let mut out = String::with_capacity(prefix.len() + suffix.len());
            out.push_str(prefix);
            out.push_str(&suffix);
            return Ok(out);
        }
    }
    Err(ChannelError::Protocol(format!(
        "unknown path prefix token: {token:#x}"
    )))
}

fn find_static_name(name: &str) -> Option<u8> {
    STATIC_HEADER_NAMES
        .iter()
        .position(|&candidate| candidate.eq_ignore_ascii_case(name))
        .map(|idx| (idx + 1) as u8)
}

fn find_static_value(value: &[u8]) -> Option<u8> {
    let text = std::str::from_utf8(value).ok()?;
    STATIC_HEADER_VALUES
        .iter()
        .position(|&candidate| candidate == text)
        .map(|idx| (idx + 1) as u8)
}

pub fn encode_headers(
    buf: &mut BytesMut,
    headers: &HeaderMap,
    use_dict: bool,
) -> Result<(), ChannelError> {
    let count = u32::try_from(headers.len())
        .map_err(|_| ChannelError::Protocol("too many headers".into()))?;
    if headers.len() > MAX_HEADERS {
        return Err(ChannelError::Protocol("header count exceeds limit".into()));
    }
    write_varint(buf, count);
    for (name, value) in headers.iter() {
        let name_str = name.as_str();
        if use_dict {
            if let Some(tag) = find_static_name(name_str) {
                buf.put_u8(tag);
            } else {
                buf.put_u8(0x00);
                write_str(buf, name_str)?;
            }
            if let Some(vtag) = find_static_value(value.as_bytes()) {
                buf.put_u8(vtag);
            } else {
                buf.put_u8(0x00);
                let vlen = u32::try_from(value.len())
                    .map_err(|_| ChannelError::Protocol("header value too large".into()))?;
                write_varint(buf, vlen);
                buf.extend_from_slice(value.as_bytes());
            }
        } else {
            buf.put_u8(0x00);
            write_str(buf, name_str)?;
            buf.put_u8(0x00);
            let vlen = u32::try_from(value.len())
                .map_err(|_| ChannelError::Protocol("header value too large".into()))?;
            write_varint(buf, vlen);
            buf.extend_from_slice(value.as_bytes());
        }
    }
    Ok(())
}

pub fn decode_headers(buf: &mut &[u8]) -> Result<HeaderMap, ChannelError> {
    let count = read_varint(buf)? as usize;
    if count > MAX_HEADERS {
        return Err(ChannelError::Protocol("header count exceeds limit".into()));
    }
    let mut map = HeaderMap::with_capacity(count);
    for _ in 0..count {
        if !buf.has_remaining() {
            return Err(ChannelError::Protocol("truncated header name tag".into()));
        }
        let name_tag = buf.get_u8();
        let name = if name_tag == 0x00 {
            let s = read_str(buf)?;
            HeaderName::from_bytes(s.as_bytes())
                .map_err(|e| ChannelError::Protocol(format!("invalid header name: {e}")))?
        } else if let Some(&static_name) = STATIC_HEADER_NAMES.get((name_tag - 1) as usize) {
            HeaderName::from_static(static_name)
        } else {
            return Err(ChannelError::Protocol(format!(
                "invalid static header name tag: {name_tag}"
            )));
        };

        if !buf.has_remaining() {
            return Err(ChannelError::Protocol("truncated header value tag".into()));
        }
        let val_tag = buf.get_u8();
        let value = if val_tag == 0x00 {
            let vlen = read_varint(buf)? as usize;
            if buf.remaining() < vlen {
                return Err(ChannelError::Protocol("truncated header value".into()));
            }
            let slice = &buf[..vlen];
            buf.advance(vlen);
            HeaderValue::from_bytes(slice)
                .map_err(|e| ChannelError::Protocol(format!("invalid header value: {e}")))?
        } else if let Some(&static_val) = STATIC_HEADER_VALUES.get((val_tag - 1) as usize) {
            HeaderValue::from_static(static_val)
        } else {
            return Err(ChannelError::Protocol(format!(
                "invalid static header value tag: {val_tag}"
            )));
        };
        map.append(name, value);
    }
    Ok(map)
}
