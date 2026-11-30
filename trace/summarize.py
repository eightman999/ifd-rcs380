"""記録を「設定コマンドの種類」と「RF 送受信の流れ」に要約する（カードの中身は伏せる）。

- 設定系コマンド（RF 送受信以外）は、固有の内容ごとに初出位置と回数を出す
- RF 送受信は、送信は全バイト、応答は先頭 N バイトと長さだけ出す
- FeliCa の IDm は Polling 応答から拾って、表示上 `<IDm>` に置き換える
- 同じ内容の送受信が続く場合はまとめる

使い方: python summarize.py <名前>.raw.jsonl [--head N] [--max-lines M]
"""
import json
import sys
from collections import OrderedDict

PRE = bytes.fromhex("0000ffffff")


def body(h):
    b = bytes.fromhex(h)
    if b[:5] == PRE:
        n = b[5] | b[6] << 8
        return b[8:8 + n]
    return b


def main():
    a = sys.argv[1:]
    if not a:
        print(__doc__)
        return 2
    head = int(a[a.index("--head") + 1]) if "--head" in a else 14
    maxl = int(a[a.index("--max-lines") + 1]) if "--max-lines" in a else 120
    recs = [json.loads(line) for line in open(a[0])]
    idms = []

    def red(hexs):
        for k, i in enumerate(idms):
            hexs = hexs.replace(i, "<IDm%d>" % k if len(idms) > 1 else "<IDm>")
        return hexs

    # FeliCa Polling 応答: d705 status(4) 08 | LEN 01 IDm(8) PMm(8) ...
    for r in recs:
        if not r["hex"]:
            continue
        b = body(r["hex"])
        if b[:2] == b"\xd7\x05" and len(b) >= 7 + 18 and b[2:6] == b"\0\0\0\0" and b[8] == 0x01 and b[7] in (0x12, 0x14):
            i = b[9:17].hex()
            if i not in idms:
                idms.append(i)

    print("records=%d  total=%.3fs  IDm種類=%d" % (len(recs), recs[-1]["t"], len(idms)))
    settings = OrderedDict()
    errors = 0
    for i, r in enumerate(recs):
        if r["error"]:
            errors += 1
        if not r["hex"]:
            continue
        b = body(r["hex"])
        if b[:1] in (b"\xd6", b"\xd7") and b[1] not in (0x04, 0x05):
            key = ("TX " if b[0] == 0xd6 else "RX ") + b.hex()
            settings.setdefault(key, [i, 0])
            settings[key][1] += 1
    print("読み出しタイムアウト等の件数:", errors)
    print("== 設定系コマンド（初出位置, 回数, 内容） ==")
    for k, (i, n) in settings.items():
        print("%5d x%-4d %s" % (i, n, k))

    print("== RF 送受信（to=タイムアウト, 応答は先頭 %d バイト） ==" % head)
    lines = []
    cur_rf = None
    for i, r in enumerate(recs):
        if not r["hex"]:
            continue
        b = body(r["hex"])
        if b[:2] == b"\xd6\x00":
            cur_rf = b[2:].hex()
        if b[:2] == b"\xd6\x04":
            to = b[2] | b[3] << 8
            lines.append(["rf=%s TX to=%5d [%3d] %s" % (cur_rf, to, len(b) - 4, red(b[4:].hex())), None, i])
        elif b[:2] == b"\xd7\x05" and lines:
            st = b[2:6].hex()
            d = b[6:]
            shown = red(d[:head].hex()) + ("…" if len(d) > head else "")
            lines[-1][1] = "RX st=%s [%3d] %s" % (st, len(d), shown)
    # 連続する同一行をまとめる
    out = []
    for tx, rx, i in lines:
        s = "%s  ->  %s" % (tx, rx)
        if out and out[-1][1] == s:
            out[-1][2] += 1
        else:
            out.append([i, s, 1])
    for i, s, n in out[:maxl]:
        print("%5d %s%s" % (i, s, "   (x%d)" % n if n > 1 else ""))
    if len(out) > maxl:
        print("… 残り %d 行" % (len(out) - maxl))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
