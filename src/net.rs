use crate::protocol::{decode_payload, encode_frame, Message, MAX_FRAME};
use anyhow::{anyhow, Context};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsStream;

pub struct Stream<T = TlsStream<TcpStream>> {
    io: T,
    /// 已读到但还不够一帧的数据；recv 被 select! 打断时不会丢
    buf: Vec<u8>,
}

impl<T: AsyncRead + AsyncWrite + Unpin> Stream<T> {
    pub fn new(io: T) -> Self {
        Self { io, buf: Vec::new() }
    }

    pub async fn send(&mut self, msg: &Message) -> anyhow::Result<()> {
        let frame = encode_frame(msg)?;
        self.io.write_all(&frame).await?;
        self.io.flush().await?;
        Ok(())
    }

    pub async fn recv(&mut self) -> anyhow::Result<Message> {
        loop {
            if let Some(head) = self.buf.first_chunk::<4>() {
                let len = u32::from_be_bytes(*head) as usize;
                if len == 0 || len > MAX_FRAME {
                    return Err(anyhow!("invalid frame length {len}"));
                }
                if self.buf.len() >= 4 + len {
                    let msg = decode_payload(&self.buf[4..4 + len]).context("decode message");
                    self.buf.drain(..4 + len);
                    return msg;
                }
            }
            self.buf.reserve(4096);
            if self.io.read_buf(&mut self.buf).await? == 0 {
                return Err(anyhow!("connection closed"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn cancelled_recv_keeps_partial_frame() {
        let (mut far, near) = tokio::io::duplex(64);
        let mut stream = Stream::new(near);
        let frame = encode_frame(&Message::Clipboard { text: "hello".into() }).unwrap();
        far.write_all(&frame[..6]).await.unwrap();
        let cancelled = tokio::time::timeout(Duration::from_millis(20), stream.recv()).await;
        assert!(cancelled.is_err());
        far.write_all(&frame[6..]).await.unwrap();
        assert!(matches!(stream.recv().await.unwrap(), Message::Clipboard { text } if text == "hello"));
    }
}
