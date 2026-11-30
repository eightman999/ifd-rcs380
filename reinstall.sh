#!/bin/bash
# 使い方: sudo ./reinstall.sh
# ビルド済みのバンドルを入れ直し、リーダー管理プロセスを止めて新しいドライバを読み込ませる。
# 管理プロセスはドライバ一覧を起動時にしか読まないため、入れ替えのたびに必要。
# 止めたプロセスは launchd が必要時に起動し直す（YubiKey などのスマートカード機能が数秒途切れる）。
set -eu
if [ "$(id -u)" -ne 0 ]; then echo "使い方: sudo $0" >&2; exit 1; fi
cd "$(dirname "$0")"
./install.sh
killall -KILL com.apple.ifdreader com.apple.ifdbundle 2>/dev/null || true
echo "管理プロセスを停止しました。"
