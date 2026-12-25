#!/usr/bin/env bash
# 在 macOS 和 Linux 上重新编译并启动 DeskCross。
# 用法：
#   ./restart.sh                 调试构建并启动
#   ./restart.sh --release       发布构建后再启动
#   ./restart.sh -- --server     其余参数原样传给程序
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
cd "$root"

os=$(uname -s)
case "$os" in
  Darwin|Linux) ;;
  *)
    printf '只支持 macOS 和 Linux，当前系统是 %s\n' "$os" >&2
    exit 1
    ;;
esac

if ! command -v cargo >/dev/null 2>&1; then
  printf '未找到 cargo。请先安装 Rust：https://rustup.rs\n' >&2
  exit 1
fi

profile=debug
cargo_args=
if [ "${1:-}" = "--release" ]; then
  profile=release
  cargo_args=--release
  shift
fi
if [ "${1:-}" = "--" ]; then
  shift
fi

stop_running() {
  if ! command -v pgrep >/dev/null 2>&1; then
    return 0
  fi
  # 同时匹配 ./target/debug/deskcross 和完整路径，避免旧进程占着端口
  pids=$(pgrep -f "target/(debug|release)/deskcross" || true)
  if [ -z "$pids" ]; then
    return 0
  fi
  printf '停止已在运行的 DeskCross：%s\n' "$pids"
  # shellcheck disable=SC2086
  kill $pids 2>/dev/null || true
  sleep 0.4
  pids=$(pgrep -f "target/(debug|release)/deskcross" || true)
  if [ -n "$pids" ]; then
    # shellcheck disable=SC2086
    kill -9 $pids 2>/dev/null || true
  fi
}

linux_build_hint() {
  if [ "$os" != "Linux" ]; then
    return 0
  fi
  if command -v pkg-config >/dev/null 2>&1 && pkg-config --exists xcb xkbcommon 2>/dev/null; then
    return 0
  fi
  cat >&2 <<'EOF'
Linux 上编译图形界面需要系统开发库。Debian/Ubuntu 可以先安装：
  sudo apt-get install build-essential pkg-config cmake zlib1g-dev libssl-dev libudev-dev \
    libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev libwayland-dev
EOF
}

stop_running
linux_build_hint

printf '正在编译（%s）…\n' "$profile"
# shellcheck disable=SC2086
cargo build $cargo_args

bin="$root/target/$profile/deskcross"
printf '启动 %s\n' "$bin"
exec "$bin" "$@"
