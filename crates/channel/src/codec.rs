use crate::error::ChannelError;
use crate::wire::{
    decode_frame, decode_frame_header, decode_preface, encode_frame_with_stats, encode_preface,
    EncodeOptions, Frame, DEFAULT_MAX_FRAME_SIZE, FRAME_HEADER_LEN, PREFACE_LEN,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub async fn write_preface<W: AsyncWrite + Unpin>(
    writer: &mut W,
    capabilities: u16,
) -> Result<(), ChannelError> {
    let buf = encode_preface(capabilities);
    writer.write_all(&buf).await?;
    writer.flush().await?;
    Ok(())
}

pub async fn read_preface<R: AsyncRead + Unpin>(reader: &mut R) -> Result<u16, ChannelError> {
    let mut buf = [0u8; PREFACE_LEN];
    reader.read_exact(&mut buf).await?;
    decode_preface(&buf)
}

pub async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    frame: &Frame,
    opts: EncodeOptions,
) -> Result<(usize, usize), ChannelError> {
    let (wire, raw_len, wire_len) = encode_frame_with_stats(frame, opts)?;
    writer.write_all(&wire).await?;
    writer.flush().await?;
    Ok((raw_len, wire_len))
}

pub async fn read_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_frame_size: u32,
) -> Result<Option<(Frame, usize, usize)>, ChannelError> {
    let mut header = [0u8; FRAME_HEADER_LEN];
    let first = reader.read(&mut header[..1]).await?;
    if first == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut header[1..]).await?;
    let (_, _, _, payload_len) = decode_frame_header(header)?;
    let limit = max_frame_size.min(DEFAULT_MAX_FRAME_SIZE) as usize;
    if payload_len > limit {
        return Err(ChannelError::Protocol(format!(
            "incoming frame payload {payload_len} exceeds max {limit}"
        )));
    }
    let mut payload = vec![0u8; payload_len];
    if payload_len > 0 {
        reader.read_exact(&mut payload).await?;
    }
    let (frame, raw_len) = decode_frame(header, &payload, max_frame_size)?;
    Ok(Some((frame, raw_len, payload_len)))
}
