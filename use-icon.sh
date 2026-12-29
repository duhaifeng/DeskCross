#!/usr/bin/env bash
# 切换应用图标。用法：./use-icon.sh 1
# 图标文件在 assets/icons/1.svg 到 6.svg。
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
n=${1:-}

if [ -z "$n" ]; then
  printf '用法：./use-icon.sh <1-6>\n' >&2
  exit 1
fi

src="$root/assets/icons/$n.svg"
if [ ! -f "$src" ]; then
  printf '找不到图标：%s\n' "$src" >&2
  exit 1
fi

cp "$src" "$root/assets/deskcross.svg"
printf '已切换到图标 %s。重新运行 ./restart.sh 后，左上角 Logo 会更新。\n' "$n"
