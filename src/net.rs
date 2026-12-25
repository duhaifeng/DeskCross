use crate::protocol::{decode_payload, encode_frame, Message, MAX_FRAME};
use anyhow::{anyhow, Context};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::server::TlsStream as ServerTls;
use tokio_rustls::client::TlsStream as ClientTls;

pub enum Stream {
    Server(ServerTls<TcpStream>),
    Client(ClientTls<TcpStream>),
}

impl Stream {
    pub async fn send(&mut self, msg: &Message) -> anyhow::Result<()> {
        let frame = encode_frame(msg)?;
        match self {
            Stream::Server(s) => s.write_all(&frame).await?,
            Stream::Client(s) => s.write_all(&frame).await?,
        }
        Ok(())
    }

    pub async fn recv(&mut self) -> anyhow::Result<Message> {
        let mut len_buf = [0u8; 4];
        match self {
            Stream::Server(s) => s.read_exact(&mut len_buf).await?,
            Stream::Client(s) => s.read_exact(&mut len_buf).await?,
        };
        let len = u32::from_be_bytes(len_buf) as usize;
        if len == 0 || len > MAX_FRAME {
            return Err(anyhow!("invalid frame length {len}"));
        }
        let mut payload = vec![0u8; len];
        match self {
            Stream::Server(s) => s.read_exact(&mut payload).await?,
            Stream::Client(s) => s.read_exact(&mut payload).await?,
        };
        decode_payload(&payload).context("decode message")
    }

    pub fn peer_cert_fingerprint(&self) -> Option<String> {
        let certs = match self {
            Stream::Server(s) => s.get_ref().1.peer_certificates(),
            Stream::Client(s) => s.get_ref().1.peer_certificates(),
        }?;
        certs.first().map(|c| crate::tls::fingerprint_of(c.as_ref()))
    }
}
