use serde::{Deserialize, Serialize};

/// 3：支持切换 primary，并同步屏幕布局。
pub const PROTOCOL_VERSION: u16 = 3;
pub const DEFAULT_PORT: u16 = 24801;
pub const SERVICE_TYPE: &str = "_deskcross._tcp.local.";
pub const MAX_FRAME: usize = 2 * 1024 * 1024;
pub const HEARTBEAT_MS: u64 = 2000;
pub const CLIPBOARD_LIMIT: usize = 128 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    Server,
    Client,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Edge {
    Left,
    Right,
    Up,
    Down,
}

impl Edge {
    pub fn opposite(self) -> Self {
        match self {
            Edge::Left => Edge::Right,
            Edge::Right => Edge::Left,
            Edge::Up => Edge::Down,
            Edge::Down => Edge::Up,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerInfo {
    pub id: String,
    pub name: String,
    pub os: String,
    pub width: u32,
    pub height: u32,
    pub fingerprint: String,
    #[serde(default)]
    pub port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Message {
    Hello {
        version: u16,
        peer: PeerInfo,
        pair_code: String,
    },
    HelloAck {
        peer: PeerInfo,
        accepted: bool,
        reason: String,
    },
    Heartbeat {
        ts_ms: u64,
    },
    ScreenInfo {
        width: u32,
        height: u32,
    },
    Enter {
        x: i32,
        y: i32,
        edge: Edge,
    },
    Leave,
    MouseMove {
        x: i32,
        y: i32,
    },
    MouseRel {
        dx: i32,
        dy: i32,
    },
    MouseButton {
        button: u8,
        pressed: bool,
    },
    Wheel {
        dx: i32,
        dy: i32,
    },
    Key {
        code: u32,
        pressed: bool,
    },
    Clipboard {
        text: String,
    },
    Release,
    SetPrimary {
        id: String,
    },
    BecomePrimary,
    FollowPrimary {
        addr: String,
    },
    LayoutSync {
        layout: crate::layout::Layout,
    },
}

pub fn encode_frame(msg: &Message) -> anyhow::Result<Vec<u8>> {
    let payload = bincode::serialize(msg)?;
    if payload.len() > MAX_FRAME {
        anyhow::bail!("frame too large");
    }
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

pub fn decode_payload(payload: &[u8]) -> anyhow::Result<Message> {
    Ok(bincode::deserialize(payload)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_switch_messages_roundtrip() {
        let set = Message::SetPrimary { id: "mac".into() };
        let decoded = decode_payload(&bincode::serialize(&set).unwrap()).unwrap();
        assert!(matches!(decoded, Message::SetPrimary { id } if id == "mac"));

        let follow = Message::FollowPrimary {
            addr: "192.168.1.8:24801".into(),
        };
        let decoded = decode_payload(&bincode::serialize(&follow).unwrap()).unwrap();
        assert!(matches!(decoded, Message::FollowPrimary { addr } if addr == "192.168.1.8:24801"));
    }
}
