use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Zh,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LanguagePref {
    #[default]
    System,
    Zh,
    En,
}

impl LanguagePref {
    pub fn resolve(self) -> Lang {
        match self {
            Self::Zh => Lang::Zh,
            Self::En => Lang::En,
            Self::System => system_lang(),
        }
    }
}

impl fmt::Display for LanguagePref {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::System => "System / 跟随系统",
            Self::Zh => "中文",
            Self::En => "English",
        })
    }
}

pub fn system_lang() -> Lang {
    let locale = sys_locale::get_locale()
        .or_else(|| std::env::var("LC_ALL").ok())
        .or_else(|| std::env::var("LC_MESSAGES").ok())
        .or_else(|| std::env::var("LANG").ok())
        .unwrap_or_else(|| "en".into());
    if locale.to_ascii_lowercase().starts_with("zh") {
        Lang::Zh
    } else {
        Lang::En
    }
}

pub fn t(lang: Lang, key: Key) -> &'static str {
    match (lang, key) {
        (Lang::Zh, Key::Tagline) => "键鼠跨屏",
        (Lang::En, Key::Tagline) => "Keyboard and mouse sharing",
        (Lang::Zh, Key::NavLayout) => "屏幕布局",
        (Lang::En, Key::NavLayout) => "Screen layout",
        (Lang::Zh, Key::NavConnections) => "连接",
        (Lang::En, Key::NavConnections) => "Connections",
        (Lang::Zh, Key::NavInput) => "键盘和鼠标",
        (Lang::En, Key::NavInput) => "Keyboard & mouse",
        (Lang::Zh, Key::NavClipboard) => "复制粘贴",
        (Lang::En, Key::NavClipboard) => "Copy & paste",
        (Lang::Zh, Key::NavGeneral) => "通用",
        (Lang::En, Key::NavGeneral) => "General",
        (Lang::Zh, Key::NavLog) => "日志",
        (Lang::En, Key::NavLog) => "Log",
        (Lang::Zh, Key::MakePrimary) => "设为主机",
        (Lang::En, Key::MakePrimary) => "Make this primary",
        (Lang::Zh, Key::ComputerPreferences) => "电脑设置",
        (Lang::En, Key::ComputerPreferences) => "Computer preferences",
        (Lang::Zh, Key::RemoveComputer) => "移除电脑",
        (Lang::En, Key::RemoveComputer) => "Remove computer",
        (Lang::Zh, Key::Primary) => "主机",
        (Lang::En, Key::Primary) => "Primary",
        (Lang::Zh, Key::ThisComputer) => "本机",
        (Lang::En, Key::ThisComputer) => "This computer",
        (Lang::Zh, Key::LayoutHint) => "屏幕可以拖到任意位置，靠近时边缘会贴住，也可以错开。鼠标只从贴住的那段边缘跳过去。",
        (Lang::En, Key::LayoutHint) => "Drag screens anywhere. Nearby edges snap, and screens can sit offset. The pointer crosses only where edges touch.",
        (Lang::Zh, Key::Discoverable) => "可被发现",
        (Lang::En, Key::Discoverable) => "Discoverable",
        (Lang::Zh, Key::AddComputer) => "添加电脑",
        (Lang::En, Key::AddComputer) => "Add computer",
        (Lang::Zh, Key::NoPeers) => "尚未连接其他电脑",
        (Lang::En, Key::NoPeers) => "No other computers connected",
        (Lang::Zh, Key::Nearby) => "附近的电脑",
        (Lang::En, Key::Nearby) => "Nearby computers",
        (Lang::Zh, Key::NoNearby) => "还没有发现其他 DeskCross。请确认对方已打开 DeskCross，并打开了“可被发现”。",
        (Lang::En, Key::NoNearby) => "No other DeskCross computers found. Make sure the other computer is running with Discoverable turned on.",
        (Lang::Zh, Key::FillAddress) => "填入地址",
        (Lang::En, Key::FillAddress) => "Use address",
        (Lang::Zh, Key::ConnectionsHint) => "一台电脑作为主机分享键鼠，其他电脑用配对码连上来。",
        (Lang::En, Key::ConnectionsHint) => "One computer shares its keyboard and mouse. Others join with the pairing code.",
        (Lang::Zh, Key::LocalInfo) => "本机信息",
        (Lang::En, Key::LocalInfo) => "This computer",
        (Lang::Zh, Key::ComputerName) => "电脑名称",
        (Lang::En, Key::ComputerName) => "Computer name",
        (Lang::Zh, Key::PairCode) => "配对码",
        (Lang::En, Key::PairCode) => "Pairing code",
        (Lang::Zh, Key::LanAddr) => "局域网地址",
        (Lang::En, Key::LanAddr) => "LAN address",
        (Lang::Zh, Key::Port) => "端口",
        (Lang::En, Key::Port) => "Port",
        (Lang::Zh, Key::Connected) => "已连接",
        (Lang::En, Key::Connected) => "Connected",
        (Lang::Zh, Key::AsServer) => "作为主机",
        (Lang::En, Key::AsServer) => "Share from this computer",
        (Lang::Zh, Key::AsServerHint) => "启动后，其他电脑可以发现并连接这台机器。",
        (Lang::En, Key::AsServerHint) => "After starting, other computers can find and connect to this machine.",
        (Lang::Zh, Key::Stop) => "停止",
        (Lang::En, Key::Stop) => "Stop",
        (Lang::Zh, Key::ShareInput) => "作为主机分享键鼠",
        (Lang::En, Key::ShareInput) => "Share keyboard and mouse",
        (Lang::Zh, Key::ConnectServer) => "连接到主机",
        (Lang::En, Key::ConnectServer) => "Connect to server",
        (Lang::Zh, Key::ServerAddrHint) => "主机局域网地址，例如 192.168.10.1:24801",
        (Lang::En, Key::ServerAddrHint) => "Server LAN address, e.g. 192.168.10.1:24801",
        (Lang::Zh, Key::ServerPairHint) => "主机配对码",
        (Lang::En, Key::ServerPairHint) => "Server pairing code",
        (Lang::Zh, Key::ConnectSelf) => "不能连接本机。这台电脑已经是主机，请在另一台电脑上填写本页的局域网地址和配对码。",
        (Lang::En, Key::ConnectSelf) => "This computer cannot connect to itself. Leave it as the host, and connect from the other computer with the LAN address and pairing code on this page.",
        (Lang::Zh, Key::Discover) => "发现",
        (Lang::En, Key::Discover) => "Discovery",
        (Lang::Zh, Key::InputHint) => "鼠标移出屏幕边缘后，键盘和鼠标会交给布局中相邻的电脑。",
        (Lang::En, Key::InputHint) => "When the pointer leaves a screen edge, keyboard and mouse move to the neighboring computer.",
        (Lang::Zh, Key::SwitchMode) => "切换方式",
        (Lang::En, Key::SwitchMode) => "Switching",
        (Lang::Zh, Key::CurrentControl) => "当前控制",
        (Lang::En, Key::CurrentControl) => "Currently controlling",
        (Lang::Zh, Key::SwitchHelp) => "把鼠标推到屏幕边缘，就会跳到布局里挨着的那台电脑。",
        (Lang::En, Key::SwitchHelp) => "Push the pointer against a screen edge to jump to the adjacent computer.",
        (Lang::Zh, Key::LayoutHelp) => "拖动“屏幕布局”里的屏幕，即可改变左右上下关系。",
        (Lang::En, Key::LayoutHelp) => "Drag screens on the Screen layout page to change left, right, up, and down neighbors.",
        (Lang::Zh, Key::Emergency) => "紧急收回",
        (Lang::En, Key::Emergency) => "Emergency release",
        (Lang::Zh, Key::Hotkey) => "快捷键",
        (Lang::En, Key::Hotkey) => "Shortcut",
        (Lang::Zh, Key::EmergencyHelp) => "远程控制过程中按下这组键，键鼠会立刻回到本机。",
        (Lang::En, Key::EmergencyHelp) => "Press this shortcut during remote control to bring keyboard and mouse back immediately.",
        (Lang::Zh, Key::ClipboardHint) => "打开后，一台电脑复制的文本可以在另一台电脑上粘贴。",
        (Lang::En, Key::ClipboardHint) => "When enabled, text copied on one computer can be pasted on another.",
        (Lang::Zh, Key::ShareClipboard) => "共享剪贴板",
        (Lang::En, Key::ShareClipboard) => "Share clipboard",
        (Lang::Zh, Key::ClipboardToggle) => "在已连接的电脑之间同步文本",
        (Lang::En, Key::ClipboardToggle) => "Sync text between connected computers",
        (Lang::Zh, Key::ClipboardLimit) => "目前同步纯文本。图片和文件暂不同步。",
        (Lang::En, Key::ClipboardLimit) => "Only plain text is synced. Images and files are not synced yet.",
        (Lang::Zh, Key::GeneralHint) => "这些设置保存在本机，下次启动仍然有效。",
        (Lang::En, Key::GeneralHint) => "These settings are saved on this computer and kept after restart.",
        (Lang::Zh, Key::Save) => "保存",
        (Lang::En, Key::Save) => "Save",
        (Lang::Zh, Key::Language) => "语言",
        (Lang::En, Key::Language) => "Language",
        (Lang::Zh, Key::Permissions) => "权限",
        (Lang::En, Key::Permissions) => "Permissions",
        (Lang::Zh, Key::LinuxPerm) => "Ubuntu 需要当前用户能读写输入设备。若提示权限不足，把自己加入 input 组后重新登录。",
        (Lang::En, Key::LinuxPerm) => "On Ubuntu, this user must be able to read input devices. If permission is denied, add yourself to the input group and sign in again.",
        (Lang::Zh, Key::MacPerm) => "macOS 需要在系统设置里允许 DeskCross 使用“辅助功能”和“输入监控”。",
        (Lang::En, Key::MacPerm) => "On macOS, allow DeskCross under Accessibility and Input Monitoring in System Settings.",
        (Lang::Zh, Key::NoLogs) => "还没有日志。启动主机或连接后，状态变化会出现在这里。",
        (Lang::En, Key::NoLogs) => "No log entries yet. Status changes appear here after you start sharing or connect.",
        (Lang::Zh, Key::LogHint) => "最近的连接和切换记录。",
        (Lang::En, Key::LogHint) => "Recent connection and switching events.",
        (Lang::Zh, Key::Error) => "错误",
        (Lang::En, Key::Error) => "Error",
        (Lang::Zh, Key::UnknownOs) => "电脑",
        (Lang::En, Key::UnknownOs) => "Computer",
        (Lang::Zh, Key::PairCodePrint) => "配对码",
        (Lang::En, Key::PairCodePrint) => "Pairing code",
    }
}

#[derive(Clone, Copy)]
pub enum Key {
    Tagline,
    NavLayout,
    NavConnections,
    NavInput,
    NavClipboard,
    NavGeneral,
    NavLog,
    MakePrimary,
    ComputerPreferences,
    RemoveComputer,
    Primary,
    ThisComputer,
    LayoutHint,
    Discoverable,
    AddComputer,
    NoPeers,
    Nearby,
    NoNearby,
    FillAddress,
    ConnectionsHint,
    LocalInfo,
    ComputerName,
    PairCode,
    LanAddr,
    Port,
    Connected,
    AsServer,
    AsServerHint,
    Stop,
    ShareInput,
    ConnectServer,
    ServerAddrHint,
    ServerPairHint,
    ConnectSelf,
    Discover,
    InputHint,
    SwitchMode,
    CurrentControl,
    SwitchHelp,
    LayoutHelp,
    Emergency,
    Hotkey,
    EmergencyHelp,
    ClipboardHint,
    ShareClipboard,
    ClipboardToggle,
    ClipboardLimit,
    GeneralHint,
    Save,
    Language,
    Permissions,
    LinuxPerm,
    MacPerm,
    NoLogs,
    LogHint,
    Error,
    UnknownOs,
    PairCodePrint,
}

pub fn status(lang: Lang, raw: &str) -> String {
    if let Some(name) = raw.strip_prefix("status.peer_connected:") {
        return match lang {
            Lang::Zh => format!("{name} 已连接"),
            Lang::En => format!("{name} connected"),
        };
    }
    if let Some(name) = raw.strip_prefix("status.peer_disconnected:") {
        return match lang {
            Lang::Zh => format!("{name} 已断开"),
            Lang::En => format!("{name} disconnected"),
        };
    }
    if let Some(err) = raw.strip_prefix("status.stopped_err:") {
        return match lang {
            Lang::Zh => format!("已停止: {err}"),
            Lang::En => format!("Stopped: {err}"),
        };
    }
    match raw {
        "status.idle" => pick(lang, "未启动", "Not started"),
        "status.stopped" => pick(lang, "已停止", "Stopped"),
        "status.server_started" => {
            pick(lang, "主机已启动，等待其他电脑连接", "Server started, waiting for other computers")
        }
        "status.switching_primary" => pick(lang, "正在切换主机", "Switching primary computer"),
        "status.connecting" => pick(lang, "正在连接主机", "Connecting to server"),
        "status.released" => pick(lang, "已收回键鼠", "Keyboard and mouse returned"),
        "status.controlling" => pick(
            lang,
            "正在控制另一台电脑，按 Ctrl+Alt+Shift+Esc 收回",
            "Controlling another computer. Press Ctrl+Alt+Shift+Esc to return",
        ),
        "status.connected" => pick(lang, "已连接到主机", "Connected to server"),
        "status.being_controlled" => pick(lang, "正在接受远程键鼠", "Receiving remote keyboard and mouse"),
        "status.remote_ended" => pick(lang, "远程控制已结束", "Remote control ended"),
        "status.local" => pick(lang, "本机", "This computer"),
        other => other.to_string(),
    }
}

fn pick(lang: Lang, zh: &'static str, en: &'static str) -> String {
    match lang {
        Lang::Zh => zh.into(),
        Lang::En => en.into(),
    }
}

pub fn os_label(lang: Lang, os: &str) -> &'static str {
    match os {
        "macos" | "darwin" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        _ => t(lang, Key::UnknownOs),
    }
}
