#!/bin/bash
# 使い方: ./tests/hw_session.sh   （sudo は不要。ドライバを外した状態で実行する）
# 案内に従ってカードを載せ替えると、Rust 実装（rcs380-cli）で各カードを確認する。
# 画面と記録（target/tmp/hw_session.log）には、種別・ATR・長さ・ステータスだけを出す。
# 識別子は先頭 2 桁のみ。暗証番号は使わない。
# クレジットカードには「検出」と「存在しないアプリの選択」だけを送り、中身は読まない。
set -u
cd "$(dirname "$0")/.."
CLI=target/release/rcs380-cli
LOG=target/tmp/hw_session.log
mkdir -p target/tmp
: > "$LOG"

say() { echo "$@" | tee -a "$LOG"; }
run() { say "\$ rcs380-cli $*"; "$CLI" "$@" 2>&1 | sed 's/^/   /' | tee -a "$LOG"; say "   exit=${PIPESTATUS[0]}"; }

ask() {  # $1=案内文  戻り値 1 なら飛ばす
  echo
  say "== $1"
  read -r -p "   準備できたら Enter（飛ばすなら s と入力して Enter）: " ans
  if [ "$ans" = "s" ]; then say "   飛ばしました"; return 1; fi
  return 0
}

if ask "マイナンバーカードを載せてください"; then
  run detect --wait 15
  run probe
  run jpki-cert --save target/tmp/hw_cert.der
  if [ -f target/tmp/hw_cert.der ] && [ -f target/tmp/ref.sha256 ]; then
    H=$(shasum -a 256 target/tmp/hw_cert.der | awk '{print $1}')
    if [ "$H" = "$(cat target/tmp/ref.sha256)" ]; then say "   証明書: 参照値と一致"; else say "   証明書: 参照値と不一致"; fi
  fi
  rm -f target/tmp/hw_cert.der
fi

if ask "FeliCa カード（交通系など）を載せてください"; then
  run detect --wait 15
  run felica-read --service 090f --block 0
  run felica-read --service 090f --block 1
fi

if ask "学生証を載せてください"; then
  run detect --wait 15
  run felica-read --service 100b --block 0
fi

if ask "クレジットカードを載せてください（検出と、存在しないアプリの選択だけ行います）"; then
  run detect --wait 15
  run probe
  run probe
fi

if ask "そのままカードを載せた状態で Enter を押し、3 秒ほど待ってからカードを外してください（10 秒間監視します）"; then
  run watch --seconds 10
fi

echo
say "終わりました。記録: $LOG"
