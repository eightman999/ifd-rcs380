#!/bin/bash
# 使い方: sudo ./uninstall.sh   （drivers フォルダ自体は消さない）
set -eu
if [ "$(id -u)" -ne 0 ]; then echo "使い方: sudo $0" >&2; exit 1; fi
T=/usr/local/libexec/SmartCardServices/drivers/ifd-rcs380.bundle
if [ -d "$T" ]; then rm -rf "$T"; echo "削除: $T"; else echo "未インストール: $T"; fi
echo "リーダーを挿し直してください。"
