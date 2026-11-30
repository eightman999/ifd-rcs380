"""RC-S380 との USB 転送を生バイト列のまま記録する。

既存の読み出しツール（nfcpy を使う任意の Python スクリプト）を「機器を動かすための道具」
としてだけ使い、そのソースは参照しない。libusb ラッパー (usb1) の転送メソッドを差し替えて、
エンドポイントに流れたバイト列・時刻・タイムアウトを JSONL に保存する。
これが独自実装の根拠資料になる。

使い方:
    python capture.py <出力名> <動かすスクリプト.py> [そのスクリプトの引数...]
例:
    python capture.py mynumber ./my_reader.py --mask

必要なもの: nfcpy と libusb1 が入った Python 環境、nfcpy でカードを読むスクリプト（同梱しない）。

注意:
- 暗証番号を使う操作は記録しないこと（暗証番号が記録に残る）。
- 出力 <出力名>.raw.jsonl にはカードの応答がそのまま入る。外部に出さないこと
  （このリポジトリでは .gitignore で除外している）。
"""
import json
import os
import runpy
import sys
import time

import usb1

HERE = os.path.dirname(os.path.abspath(__file__))

RECORDS = []
T0 = time.monotonic()


def _rec(kind, ep, data=None, want=None, timeout=None, error=None):
    RECORDS.append({
        "t": round(time.monotonic() - T0, 6),
        "kind": kind,
        "ep": ep,
        "timeout_ms": timeout,
        "want": want,
        "hex": bytes(data).hex() if data is not None else None,
        "error": error,
    })


def _wrap_write(name):
    orig = getattr(usb1.USBDeviceHandle, name)

    def patched(self, endpoint, data, timeout=0):
        try:
            n = orig(self, endpoint, data, timeout)
        except Exception as e:  # タイムアウトも事実として残す
            _rec(name, endpoint, data, timeout=timeout, error=type(e).__name__)
            raise
        _rec(name, endpoint, data, timeout=timeout)
        return n

    setattr(usb1.USBDeviceHandle, name, patched)


def _wrap_read(name):
    orig = getattr(usb1.USBDeviceHandle, name)

    def patched(self, endpoint, length, timeout=0):
        try:
            d = orig(self, endpoint, length, timeout)
        except Exception as e:
            _rec(name, endpoint, None, want=length, timeout=timeout,
                 error=type(e).__name__)
            raise
        _rec(name, endpoint, d, want=length, timeout=timeout)
        return d

    setattr(usb1.USBDeviceHandle, name, patched)


def _wrap_control():
    ow = usb1.USBDeviceHandle.controlWrite
    orr = usb1.USBDeviceHandle.controlRead

    def cw(self, request_type, request, value, index, data, timeout=0):
        _rec("controlWrite", "rt=%02x req=%02x val=%04x idx=%04x" % (
            request_type, request, value, index), data, timeout=timeout)
        return ow(self, request_type, request, value, index, data, timeout)

    def cr(self, request_type, request, value, index, length, timeout=0):
        d = orr(self, request_type, request, value, index, length, timeout)
        _rec("controlRead", "rt=%02x req=%02x val=%04x idx=%04x" % (
            request_type, request, value, index), d, want=length, timeout=timeout)
        return d

    usb1.USBDeviceHandle.controlWrite = cw
    usb1.USBDeviceHandle.controlRead = cr


def main():
    if len(sys.argv) < 3:
        print(__doc__)
        return 2
    name, script, args = sys.argv[1], sys.argv[2], sys.argv[3:]
    if any(a in ("--personal", "--mynumber", "--pin") for a in args):
        print("暗証番号を使う読み出しは記録しません", file=sys.stderr)
        return 3
    for n in ("bulkWrite", "interruptWrite"):
        _wrap_write(n)
    for n in ("bulkRead", "interruptRead"):
        _wrap_read(n)
    _wrap_control()

    rc = 0
    sys.argv = [script] + args
    try:
        runpy.run_path(script, run_name="__main__")
    except SystemExit as e:
        rc = e.code if isinstance(e.code, int) else (0 if e.code is None else 1)
    finally:
        out = os.path.join(HERE, name + ".raw.jsonl")
        with open(out, "w") as f:
            for r in RECORDS:
                f.write(json.dumps(r) + "\n")
        os.chmod(out, 0o600)
        print("記録: %s (%d 件)" % (out, len(RECORDS)), file=sys.stderr)
    return rc


if __name__ == "__main__":
    raise SystemExit(main())
