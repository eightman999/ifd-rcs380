#!/bin/bash
# 使い方: sudo ./install.sh   （プロセスの再起動は行わない）
set -eu
if [ "$(id -u)" -ne 0 ]; then echo "使い方: sudo $0" >&2; exit 1; fi
cd "$(dirname "$0")"
SRC=dist/ifd-rcs380.bundle
DEST_DIR=/usr/local/libexec/SmartCardServices/drivers
[ -d "$SRC" ] || { echo "$SRC が無い。先に ./build.sh を実行" >&2; exit 1; }
if [ ! -d "$DEST_DIR" ]; then
  mkdir -p "$DEST_DIR"
  chown root:wheel /usr/local/libexec/SmartCardServices "$DEST_DIR" 2>/dev/null || true
  chmod 755 /usr/local/libexec/SmartCardServices "$DEST_DIR"
fi
rm -rf "$DEST_DIR/ifd-rcs380.bundle"
cp -R "$SRC" "$DEST_DIR/ifd-rcs380.bundle"
chown -R root:wheel "$DEST_DIR/ifd-rcs380.bundle"
chmod -R go-w "$DEST_DIR/ifd-rcs380.bundle"
echo "インストール: $DEST_DIR/ifd-rcs380.bundle"
echo "リーダー(RC-S380)を挿し直してください。"
