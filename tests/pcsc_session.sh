#!/bin/bash
# 使い方: ./tests/pcsc_session.sh   （sudo は不要。ドライバを導入し、RC-S380 を挿し直した後に実行する）
# 案内に従ってカードを載せ替えると、macOS 標準の PC/SC 経由で各カードを確認する。
# 画面と記録（target/tmp/pcsc_session.log）には、ATR・長さ・ステータスだけを出す。
# 暗証番号は使わない。クレジットカードには「識別子の取得」と「存在しないアプリの選択」だけを送る。
set -u
cd "$(dirname "$0")/.."
LOG=target/tmp/pcsc_session.log
mkdir -p target/tmp
: > "$LOG"

say() { echo "$@" | tee -a "$LOG"; }
run() { say "\$ $*"; "$@" 2>&1 | sed 's/^/   /' | tee -a "$LOG"; say "   exit=${PIPESTATUS[0]}"; }
ask() {
  echo
  say "== $1"
  read -r -p "   準備できたら Enter（飛ばすなら s と入力して Enter）: " ans
  if [ "$ans" = "s" ]; then say "   飛ばしました"; return 1; fi
  return 0
}

say "リーダー一覧:"
system_profiler SPSmartCardsDataType 2>/dev/null | sed -n '/Readers:/,/Reader Drivers:/p' | grep -E '#[0-9]+' | sed -E 's/\(ATR.*/(カードあり)/' | tee -a "$LOG"

if ask "マイナンバーカードを載せてください"; then
  run target/pcsc_test target/tmp/pcsc_cert.der
  if [ -f target/tmp/pcsc_cert.der ] && [ -f target/tmp/ref.sha256 ]; then
    H=$(shasum -a 256 target/tmp/pcsc_cert.der | awk '{print $1}')
    if [ "$H" = "$(cat target/tmp/ref.sha256)" ]; then say "   証明書: 参照値と一致"; else say "   証明書: 参照値と不一致"; fi
  fi
  rm -f target/tmp/pcsc_cert.der
fi

if ask "FeliCa カード（交通系など）を載せてください"; then
  # IDm 取得 / PMm 取得 / サービス 090F 選択 / ブロック 0 読み出し / ブロック 1 読み出し / 書き込み命令が拒否されること
  run target/pcsc_apdu FFCA000000 FFCA010000 FFA40001020F09 FFB0000000 FFB0000110 FFD6000000
fi

if ask "学生証を載せてください"; then
  run target/pcsc_apdu FFCA000000 FFA40001020B10 FFB0000000
fi

if ask "クレジットカードを載せてください（識別子の取得と、存在しないアプリの選択だけ行います）"; then
  run target/pcsc_apdu FFCA000000 00A4040005F000000001 00A4040005F000000001
fi

if ask "カードを外してください（カード無しの表示を確認します）"; then
  sleep 2
  system_profiler SPSmartCardsDataType 2>/dev/null | sed -n '/Readers:/,/Reader Drivers:/p' | grep -E 'RC-S380' | sed -E 's/\(ATR.*/(カードあり)/' | tee -a "$LOG"
fi

echo
say "終わりました。記録: $LOG"
