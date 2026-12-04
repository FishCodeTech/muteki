use crate::error::ChannelError;
use crate::transport::tls::build_rustls_client_config;
use bytes::Bytes;
use futures_util::{Sink, Stream};
use http::HeaderValue;
use std::io;
use std::marker::PhantomData;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as TungsteniteMessage;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsFrame {
    Binary(Bytes),
    Text(String),
    Ping(Bytes),
    Pong(Bytes),
    Close,
}

pub trait WsMessage: Send + 'static {
    fn into_ws_frame(self) -> WsFrame;
    fn from_binary(data: Bytes) -> Self;
    fn close_message() -> Self;
}

impl WsMessage for WsFrame {
    fn into_ws_frame(self) -> WsFrame {
        self
    }

    fn from_binary(data: Bytes) -> Self {
        Self::Binary(data)
    }

    fn close_message() -> Self {
        Self::Close
    }
}

impl WsMessage for TungsteniteMessage {
    fn into_ws_frame(self) -> WsFrame {
        match self {
            TungsteniteMessage::Binary(b) => WsFrame::Binary(b),
            TungsteniteMessage::Text(t) => WsFrame::Text(t.to_string()),
            TungsteniteMessage::Ping(p) => WsFrame::Ping(p),
            TungsteniteMessage::Pong(p) => WsFrame::Pong(p),
            TungsteniteMessage::Close(_) | TungsteniteMessage::Frame(_) => WsFrame::Close,
        }
    }

    fn from_binary(data: Bytes) -> Self {
        TungsteniteMessage::Binary(data)
    }

    fn close_message() -> Self {
        TungsteniteMessage::Close(None)
    }
}

pub struct WsByteStream<S, M = TungsteniteMessage> {
    inner: S,
    read_buf: Bytes,
    read_eof: bool,
    close_sent: bool,
    _marker: PhantomData<fn() -> M>,
}

impl<S, M> WsByteStream<S, M> {
    pub fn new(inner: S) -> Self {
        Self {
            inner,
            read_buf: Bytes::new(),
            read_eof: false,
            close_sent: false,
            _marker: PhantomData,
        }
    }
}

impl<S, M, E> AsyncRead for WsByteStream<S, M>
where
    S: Stream<Item = Result<M, E>> + Unpin + Send + 'static,
    M: WsMessage,
    E: std::error::Error + Send + Sync + 'static,
{
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if !self.read_buf.is_empty() {
            let n = buf.remaining().min(self.read_buf.len());
            let chunk = self.read_buf.split_to(n);
            buf.put_slice(&chunk);
            return Poll::Ready(Ok(()));
        }
        if self.read_eof {
            return Poll::Ready(Ok(()));
        }

        loop {
            match Pin::new(&mut self.inner).poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => {
                    self.read_eof = true;
                    return Poll::Ready(Ok(()));
                }
                Poll::Ready(Some(Err(err))) => {
                    return Poll::Ready(Err(io::Error::other(err)));
                }
                Poll::Ready(Some(Ok(msg))) => match msg.into_ws_frame() {
                    WsFrame::Binary(b) => {
                        if b.is_empty() {
                            continue;
                        }
                        self.read_buf = b;
                        let n = buf.remaining().min(self.read_buf.len());
                        let chunk = self.read_buf.split_to(n);
                        buf.put_slice(&chunk);
                        return Poll::Ready(Ok(()));
                    }
                    WsFrame::Close => {
                        self.read_eof = true;
                        return Poll::Ready(Ok(()));
                    }
                    WsFrame::Text(_) | WsFrame::Ping(_) | WsFrame::Pong(_) => continue,
                },
            }
        }
    }
}

impl<S, M, E> AsyncWrite for WsByteStream<S, M>
where
    S: Sink<M, Error = E> + Unpin + Send + 'static,
    M: WsMessage,
    E: std::error::Error + Send + Sync + 'static,
{
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match Pin::new(&mut self.inner).poll_ready(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(err)) => Poll::Ready(Err(io::Error::other(err))),
            Poll::Ready(Ok(())) => {
                let msg = M::from_binary(Bytes::copy_from_slice(buf));
                match Pin::new(&mut self.inner).start_send(msg) {
                    Ok(()) => Poll::Ready(Ok(buf.len())),
                    Err(err) => Poll::Ready(Err(io::Error::other(err))),
                }
            }
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner)
            .poll_flush(cx)
            .map_err(io::Error::other)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if !self.close_sent {
            match Pin::new(&mut self.inner).poll_ready(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(err)) => return Poll::Ready(Err(io::Error::other(err))),
                Poll::Ready(Ok(())) => {
                    let _ = Pin::new(&mut self.inner).start_send(M::close_message());
                    self.close_sent = true;
                }
            }
        }
        Pin::new(&mut self.inner)
            .poll_close(cx)
            .map_err(io::Error::other)
    }
}

pub enum ClientWsTransport {
    Plain(WsByteStream<WebSocketStream<MaybeTlsStream<TcpStream>>, TungsteniteMessage>),
    PinnedTls(WsByteStream<WebSocketStream<TlsStream<TcpStream>>, TungsteniteMessage>),
}

impl AsyncRead for ClientWsTransport {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(inner) => Pin::new(inner).poll_read(cx, buf),
            Self::PinnedTls(inner) => Pin::new(inner).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for ClientWsTransport {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(inner) => Pin::new(inner).poll_write(cx, buf),
            Self::PinnedTls(inner) => Pin::new(inner).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(inner) => Pin::new(inner).poll_flush(cx),
            Self::PinnedTls(inner) => Pin::new(inner).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(inner) => Pin::new(inner).poll_shutdown(cx),
            Self::PinnedTls(inner) => Pin::new(inner).poll_shutdown(cx),
        }
    }
}

pub async fn connect_ws(
    ws_url: &str,
    pin_sha256: Option<[u8; 32]>,
    auth_token: Option<&str>,
) -> Result<ClientWsTransport, ChannelError> {
    let mut request = ws_url
        .into_client_request()
        .map_err(|e| ChannelError::InvalidEndpoint(format!("invalid ws url: {e}")))?;
    if let Some(token) = auth_token.filter(|t| !t.is_empty())
        && let Ok(hv) = HeaderValue::from_str(&format!("Bearer {token}"))
    {
        request.headers_mut().insert(http::header::AUTHORIZATION, hv);
    }

    if let Some(pin) = pin_sha256 {
        let rustls_cfg = build_rustls_client_config(Some(pin), &[])?;
        let parsed = url::Url::parse(ws_url)
            .map_err(|e| ChannelError::InvalidEndpoint(format!("invalid wss url: {e}")))?;
        let host = parsed
            .host_str()
            .ok_or_else(|| ChannelError::InvalidEndpoint("missing host".into()))?;
        let port = parsed.port_or_known_default().unwrap_or(443);
        let tcp = TcpStream::connect((host, port)).await?;
        let _ = tcp.set_nodelay(true);
        let connector = tokio_rustls::TlsConnector::from(rustls_cfg);
        let server_name = crate::transport::tls::server_name_for_host(host)?;
        let tls = connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| ChannelError::Tls(format!("wss tls handshake failed: {e}")))?;
        let (ws, _) = tokio_tungstenite::client_async(request, tls)
            .await
            .map_err(|e| ChannelError::Protocol(format!("wss upgrade failed: {e}")))?;
        Ok(ClientWsTransport::PinnedTls(WsByteStream::new(ws)))
    } else {
        let rustls_cfg = build_rustls_client_config(None, &[])?;
        let (ws, _) = tokio_tungstenite::connect_async_tls_with_config(
            request,
            None,
            false,
            Some(Connector::Rustls(rustls_cfg)),
        )
        .await
        .map_err(|e| ChannelError::Protocol(format!("ws connect failed: {e}")))?;
        Ok(ClientWsTransport::Plain(WsByteStream::new(ws)))
    }
}
