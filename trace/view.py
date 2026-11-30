"""capture.py の記録を、カードの中身を伏せた形で表示する。

ホスト→機器 (write) は全バイト表示（コマンドと設定値なので個人情報を含まない）。
機器→ホスト (read) は先頭 N バイトと全長だけ表示（証明書や履歴の本体を出さない）。

使い方: python view.py <名前>.raw.jsonl [--head N] [--from I] [--to J]
"""
import json
import sys


def main():
    a = sys.argv[1:]
    if not a:
        print(__doc__)
        return 2
    path = a[0]
    head, lo, hi = 40, 0, None
    if "--head" in a:
        head = int(a[a.index("--head") + 1])
    if "--from" in a:
        lo = int(a[a.index("--from") + 1])
    if "--to" in a:
        hi = int(a[a.index("--to") + 1])
    prev = None
    with open(path) as f:
        recs = [json.loads(line) for line in f]
    for i, r in enumerate(recs):
        if i < lo or (hi is not None and i > hi):
            continue
        dt = "" if prev is None else "+%.3f" % (r["t"] - prev)
        prev = r["t"]
        hexs = r["hex"] or ""
        n = len(hexs) // 2
        is_read = "Read" in r["kind"]
        if is_read and n > head:
            shown = hexs[:head * 2] + "…"
        else:
            shown = hexs
        tail = ""
        if r["error"]:
            tail = " !%s" % r["error"]
        want = "" if r["want"] is None else " want=%s" % r["want"]
        print("%4d %8s %-13s ep=%s len=%d%s to=%s%s %s" % (
            i, dt, r["kind"], r["ep"], n, want, r["timeout_ms"], tail, shown))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
