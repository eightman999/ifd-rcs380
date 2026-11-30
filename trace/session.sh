#!/bin/bash
# 使い方: READER_SCRIPT=<nfcpy でカードを読むスクリプト> PYTHON=<nfcpy 入りの python> ./session.sh
#   （sudo は不要。先に sudo ../remove.sh でドライバを外しておく）
# 案内に従ってカードを載せ替えると、それぞれの USB 通信を trace/*.raw.jsonl に記録する。
# 読み出しスクリプトは同梱していない。--mask / --dump / --timeout は作者の手元のスクリプトの引数。
# 画面には種別だけを表示し、識別子や中身は伏せる。暗証番号は使わない。
# クレジットカードは検出と起動のやり取りだけを記録し、カード番号などは読まない。
set -u
cd "$(dirname "$0")"
PY=${PYTHON:-python3}
SCRIPT=${READER_SCRIPT:?READER_SCRIPT に nfcpy でカードを読むスクリプトのパスを指定してください}

step() {  # $1=記録名 $2=案内文 $3...=読み出しスクリプトの引数
  local name=$1 msg=$2; shift 2
  echo
  echo "== $msg"
  read -r -p "   準備できたら Enter（飛ばすなら s と入力して Enter）: " ans
  if [ "$ans" = "s" ]; then echo "   飛ばしました"; return; fi
  "$PY" capture.py "$name" "$SCRIPT" "$@" 2>&1 | grep -E '^種別|記録:|検出されません|エラー|Error' | sed 's/^/   /'
}

step nocard  "リーダーに何も載せない状態にしてください" --mask --timeout 3
step felica  "FeliCa カード（交通系など）を載せてください" --mask --dump --timeout 15
step student "学生証を載せてください" --mask --dump --timeout 15
step credit  "クレジットカードを載せてください（検出のやり取りだけ記録します）" --mask --timeout 15
step nocard2 "カードを外して、何も載せない状態にしてください" --mask --timeout 3

echo
echo "終わりました。記録:"
ls -1 ./*.raw.jsonl 2>/dev/null | sed 's/^/   /'
