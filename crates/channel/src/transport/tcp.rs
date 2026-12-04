use crate::error::ChannelError;
use std::net::SocketAddr;
use tokio::net::{TcpListener, TcpStream};

pub async fn connect_tcp(host: &str, port: u16) -> Result<(TcpStream, SocketAddr), ChannelError> {
    let stream = TcpStream::connect((host, port)).await?;
    let _ = stream.set_nodelay(true);
    let peer = stream.peer_addr()?;
    Ok((stream, peer))
}

pub struct TcpChannelListener {
    listener: TcpListener,
    local_addr: SocketAddr,
}

impl TcpChannelListener {
    pub async fn bind(addr: SocketAddr) -> Result<Self, ChannelError> {
        let listener = TcpListener::bind(addr).await?;
        let local_addr = listener.local_addr()?;
        Ok(Self {
            listener,
            local_addr,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub async fn accept(&self) -> Result<(TcpStream, SocketAddr), ChannelError> {
        let (stream, peer) = self.listener.accept().await?;
        let _ = stream.set_nodelay(true);
        Ok((stream, peer))
    }
}
