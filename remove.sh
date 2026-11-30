#!/bin/bash
# 使い方: sudo ./remove.sh
# ドライバを外し、リーダー管理プロセスを止めて RC-S380 を手放させる。
# 通信の記録（trace/capture.py）や、nfcpy など USB を直接使う他のツールを使う前に実行する。
# 戻すときは sudo ./reinstall.sh。
set -eu
if [ "$(id -u)" -ne 0 ]; then echo "使い方: sudo $0" >&2; exit 1; fi
cd "$(dirname "$0")"
./uninstall.sh
killall -KILL com.apple.ifdreader com.apple.ifdbundle 2>/dev/null || true
echo "管理プロセスを停止しました。"
