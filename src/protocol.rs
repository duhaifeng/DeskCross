use serde::{Deserialize, Serialize};

/// 7：布局带版本双向同步，从机修改也会写回主机。
pub const PROTOCOL_VERSION: u16 = 7;
pub const DEFAULT_PORT: u16 = 3333;
pub const SERVICE_TYPE: &str = "_deskcross._tcp.local.";
pub const MAX_FRAME: usize = 2 * 1024 * 1024;
pub const HEARTBEAT_MS: u64 = 2000;
pub const CLIPBOARD_LIMIT: usize = 128 * 1024;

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
    },
    HelloAck {
        peer: PeerInfo,
        accepted: bool,
        reason: String,
    },
    /// 定时上报屏幕尺寸，同时作为心跳。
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
    /// 发送方认定的主机；`addr` 供还没连上主机的电脑拨号。
    Primary {
        id: String,
        at: u64,
        addr: String,
    },
    LayoutSync {
        layout: crate::layout::Layout,
        /// 布局版本时间，后写的覆盖先写的。
        #[serde(default)]
        at: u64,
        /// 写出该版本的电脑。
        #[serde(default)]
        writer: String,
    },
    /// 对方在界面里移除了本机，不要再自动重连。
    Removed,
    /// 某台电脑已从布局删除，其他机器也要拿掉。
    DropComputer {
        id: String,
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
    fn primary_message_roundtrip() {
        let msg = Message::Primary {
            id: "mac".into(),
            at: 7,
            addr: "192.168.1.8:3333".into(),
        };
        let decoded = decode_payload(&bincode::serialize(&msg).unwrap()).unwrap();
        assert!(matches!(decoded, Message::Primary { id, at: 7, addr } if id == "mac" && addr == "192.168.1.8:3333"));
    }

    #[test]
    fn drop_computer_roundtrip() {
        let msg = Message::DropComputer { id: "mac-sim".into() };
        let decoded = decode_payload(&bincode::serialize(&msg).unwrap()).unwrap();
        assert!(matches!(decoded, Message::DropComputer { id } if id == "mac-sim"));
    }

    #[test]
    fn layout_sync_roundtrip_keeps_revision() {
        let msg = Message::LayoutSync {
            layout: crate::layout::Layout::default(),
            at: 42,
            writer: "ubuntu".into(),
        };
        let decoded = decode_payload(&bincode::serialize(&msg).unwrap()).unwrap();
        assert!(matches!(decoded, Message::LayoutSync { at: 42, writer, .. } if writer == "ubuntu"));
    }
}
