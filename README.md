# DeskCross

DeskCross 用一套键盘和鼠标控制旁边的电脑。把鼠标移出屏幕边缘，光标和键盘就会跳到另一台机器上。支持 Ubuntu、macOS 和 Windows。

界面和核心都是 Rust 原生程序，方便直接打包成单个可执行文件。

## 安装与运行

需要先安装 Rust。然后在本目录执行：

```bash
cargo run --release
```

每台要一起用的电脑都要安装并打开 DeskCross。界面会跟随系统语言，也可在“通用”里改成中文或 English。打开后本机默认就是主机。在任意一台电脑的“连接”页填入另一台的 IP 即可连接，谁发起连接都不改变主机关系；两边记录的主机不一致时，以最后一次“设为主机”的为准（从没设过时，以被连接的一方为主机）。连上之后，打开“屏幕布局”，拖动屏幕决定鼠标从哪一边跳过去。点屏幕右上角的三个点，可以把任意一台电脑设为主机。

Ubuntu 上当前用户需要能读写输入设备。如果提示权限不足，把自己加入 `input` 组后重新登录：

```bash
sudo usermod -aG input "$USER"
```

macOS 需要在系统设置里允许 DeskCross 使用“辅助功能”和“输入监控”。Windows 一般可直接运行；若杀毒软件拦截键鼠钩子，需要允许本程序。

## 打包

Ubuntu / Debian 安装包：

```bash
./package-deb.sh
```

产物在 `dist/deskcross_<版本>_amd64.deb`。

macOS 应用包：

```bash
./package-mac.sh
```

产物在 `dist/DeskCross.app` 和对应的 zip。

本地重新编译并启动：

```bash
./restart.sh
```

也可以直接：

```bash
cargo build --release
```

生成的程序在 `target/release/deskcross`（Windows 上是 `deskcross.exe`）。

## 说明

DeskCross 是独立实现的键鼠共用工具，协议与 Synergy 不互通。每台要一起使用的电脑都需要运行 DeskCross。
