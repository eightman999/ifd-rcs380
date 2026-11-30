"""arm64 スライスを dlopen して IFDH 関数を呼ぶ。使い方: python tests/smoke.py

- 機器の有無に関わらず動く。機器が開けなければ機器依存の項目は SKIP（失敗にしない）。
- 機器があれば presence と ATR を確認する（カードが載っていなければその項目は SKIP）。
- 他のツール（rcs380-cli、nfcpy を使うツールなど）と同時に走らせないこと（同じ USB 機器を取り合う）。
- APDU の中身や応答データは出力しない。
"""
import ctypes, os, subprocess, tempfile, sys, time

here = os.path.dirname(os.path.abspath(__file__))
lib_fat = os.path.join(here, "..", "dist/ifd-rcs380.bundle/Contents/MacOS/libifd_rcs380.dylib")
tmp = tempfile.mkdtemp()
thin = os.path.join(tmp, "arm64.dylib")
subprocess.check_call(["lipo", lib_fat, "-thin", "arm64", "-output", thin])
L = ctypes.CDLL(thin)
u32, pu32, pu8 = ctypes.c_uint32, ctypes.POINTER(ctypes.c_uint32), ctypes.POINTER(ctypes.c_ubyte)


class Hdr(ctypes.Structure):
    _fields_ = [("Protocol", u32), ("Length", u32)]


for n in "IFDHCreateChannelByName IFDHCreateChannel IFDHCloseChannel IFDHGetCapabilities IFDHSetCapabilities IFDHSetProtocolParameters IFDHPowerICC IFDHTransmitToICC IFDHControl IFDHICCPresence".split():
    getattr(L, n).restype = ctypes.c_int32
L.IFDHTransmitToICC.argtypes = [u32, Hdr, pu8, u32, pu8, pu32, ctypes.POINTER(Hdr)]
L.IFDHCreateChannelByName.argtypes = [u32, ctypes.c_char_p]
L.IFDHGetCapabilities.argtypes = [u32, u32, pu32, pu8]
L.IFDHPowerICC.argtypes = [u32, u32, pu8, pu32]
L.IFDHControl.argtypes = [u32, u32, pu8, u32, pu8, u32, pu32]
L.IFDHSetProtocolParameters.argtypes = [u32, u32, ctypes.c_ubyte, ctypes.c_ubyte, ctypes.c_ubyte, ctypes.c_ubyte]
L.IFDHSetCapabilities.argtypes = [u32, u32, u32, pu8]

ok = True
skips = 0


def chk(name, got, want):
    global ok
    good = got == want
    ok &= good
    print(("PASS" if good else "FAIL"), name, got, "expected", want)


def skip(name, why):
    global skips
    skips += 1
    print("SKIP", name, "-", why)


buf = (ctypes.c_ubyte * 300)()
ln = u32(64)

# ---- チャネルを開く前（機器不要）
chk("GetCaps slots", L.IFDHGetCapabilities(0, 0x0FAE, ctypes.byref(ln), buf), 0)
chk("  value/len", (buf[0], ln.value), (1, 1))
ln = u32(64)
chk("GetCaps simultaneous", L.IFDHGetCapabilities(0, 0x0FAF, ctypes.byref(ln), buf), 0)
chk("GetCaps unknown tag", L.IFDHGetCapabilities(0, 0x1234, ctypes.byref(ln), buf), 600)
chk("GetCaps null", L.IFDHGetCapabilities(0, 0x0FAE, None, None), 612)
chk("SetCaps", L.IFDHSetCapabilities(0, 1, 0, None), 600)
chk("SetProto T=1", L.IFDHSetProtocolParameters(0, 2, 0, 0, 0, 0), 0)
chk("SetProto T=0", L.IFDHSetProtocolParameters(0, 1, 0, 0, 0, 0), 607)
nb = u32(99)
chk("Control 0x42000D48", L.IFDHControl(0, 0x42000D48, None, 0, None, 0, ctypes.byref(nb)), 0)
chk("  bytes returned", nb.value, 0)
nb = u32(99)
chk("Control other", L.IFDHControl(0, 0x1234, None, 0, None, 0, ctypes.byref(nb)), 614)
chk("  bytes returned", nb.value, 0)

# ---- チャネル（機器が必要）
rc = L.IFDHCreateChannelByName(0, b"SONY RC-S380/S")
have_dev = rc == 0
if not have_dev:
    chk("CreateChannelByName (no device -> 612)", rc, 612)
    al = u32(33)
    chk("PowerICC without channel", L.IFDHPowerICC(0, 500, buf, ctypes.byref(al)), 612)
    chk("  atrlen", al.value, 0)
    rl = u32(64)
    apdu = (ctypes.c_ubyte * 5)(0, 0xA4, 4, 0, 0)
    chk("Transmit without channel", L.IFDHTransmitToICC(0, Hdr(2, 8), apdu, 5, buf, ctypes.byref(rl), None), 612)
    chk("  rxlen", rl.value, 0)
    skip("device checks", "reader not available (not opened)")
else:
    chk("CreateChannelByName", rc, 0)
    chk("CreateChannel (already open)", L.IFDHCreateChannel(0, 0), 0)
    present = None
    for _ in range(12):
        r = L.IFDHICCPresence(0)
        if r in (615, 616):
            present = r == 615
            if present:
                break
        time.sleep(0.3)
    chk("ICCPresence is 615/616", present is not None, True)
    if not present:
        skip("ATR / transmit", "no card on the reader")
        al = u32(33)
        chk("PowerICC without card", L.IFDHPowerICC(0, 500, buf, ctypes.byref(al)), 616)
        chk("  atrlen", al.value, 0)
    else:
        al = u32(33)
        chk("PowerICC(UP)", L.IFDHPowerICC(0, 500, buf, ctypes.byref(al)), 0)
        atr = bytes(buf[: al.value])
        F_ATR = bytes.fromhex("3B8F8001804F0CA0000003061100" + "3B00000000" + "42")
        if atr == F_ATR:
            kind = "F"
        elif atr[:4] == bytes([0x3B, 0x88, 0x80, 0x01]) and len(atr) == 13:
            kind = "B"
        elif len(atr) >= 5 and atr[0] == 0x3B and atr[1] & 0xF0 == 0x80 and atr[2:4] == bytes([0x80, 0x01]) and len(atr) == 5 + (atr[1] & 0x0F):
            kind = "A"
        else:
            kind = "?"
        chk("  ATR shape is Type A / B / FeliCa", kind != "?", True)
        print("INFO card type", kind)
        x = 0
        for b in atr[1:-1]:
            x ^= b
        chk("  TCK", x, atr[-1])
        gl = u32(64)
        for tag in (0x0303, 0x00090303):
            gl = u32(64)
            chk(f"GetCaps ATR tag 0x{tag:x}", L.IFDHGetCapabilities(0, tag, ctypes.byref(gl), buf), 0)
            chk("  same ATR", bytes(buf[: gl.value]), atr)
        al2 = u32(33)
        chk("PowerICC(RESET)", L.IFDHPowerICC(0, 502, buf, ctypes.byref(al2)), 0)
        chk("  same ATR after reset", bytes(buf[: al2.value]), atr)
        chk("PowerICC(DOWN)", L.IFDHPowerICC(0, 501, buf, ctypes.byref(al)), 0)
        # 疑似 APDU（カードには送らない）
        rl = u32(64)
        rh = Hdr()
        ff = (ctypes.c_ubyte * 5)(0xFF, 0xCA, 0, 0, 0)
        chk("Transmit FF CA", L.IFDHTransmitToICC(0, Hdr(2, 8), ff, 5, buf, ctypes.byref(rl), ctypes.byref(rh)), 0)
        # B: PUPI 4 + SW = 6、F: IDm 8 + SW = 10、A: UID 4/7/10 + SW
        want_len = {"B": (6,), "F": (10,), "A": (6, 9, 12)}.get(kind, (6,))
        chk("  len ok and SW=9000", (rl.value in want_len, bytes(buf[rl.value - 2 : rl.value])), (True, b"\x90\x00"))
        chk("  recv protocol", rh.Protocol, 2)
        ff2 = (ctypes.c_ubyte * 5)(0xFF, 0x00, 0x48, 0, 0)
        rl = u32(64)
        chk("Transmit FF other", L.IFDHTransmitToICC(0, Hdr(2, 8), ff2, 5, buf, ctypes.byref(rl), None), 0)
        chk("  6A81", bytes(buf[: rl.value]), b"\x6a\x81")
        if kind != "B":
            skip("Transmit SELECT JPKI AP / small buffer", f"card type {kind} (JPKI is Type B only)")
            chk("ICCPresence still present", L.IFDHICCPresence(0), 615)
            chk("CloseChannel", L.IFDHCloseChannel(0), 0)
            chk("CloseChannel again", L.IFDHCloseChannel(0), 0)
            print("RESULT", "PASS" if ok else "FAIL", f"(skips={skips})")
            sys.exit(0 if ok else 1)
        # JPKI AP の SELECT（暗証番号は扱わない）。応答データは出さない
        sel = bytes([0x00, 0xA4, 0x04, 0x0C, 0x0A, 0xD3, 0x92, 0xF0, 0x00, 0x26, 0x01, 0x00, 0x00, 0x00, 0x01])
        sa = (ctypes.c_ubyte * len(sel))(*sel)
        rl = u32(64)
        chk("Transmit SELECT JPKI AP", L.IFDHTransmitToICC(0, Hdr(2, 8), sa, len(sel), buf, ctypes.byref(rl), None), 0)
        chk("  SW=9000", bytes(buf[: rl.value]), b"\x90\x00")
        rl = u32(1)
        chk("Transmit small buffer", L.IFDHTransmitToICC(0, Hdr(2, 8), sa, len(sel), buf, ctypes.byref(rl), None), 612)
        chk("  rxlen=0", rl.value, 0)
        chk("ICCPresence still present", L.IFDHICCPresence(0), 615)
    chk("CloseChannel", L.IFDHCloseChannel(0), 0)

chk("CloseChannel again", L.IFDHCloseChannel(0), 0)
chk("logfile not created by user", os.path.exists("/var/log/ifd-rcs380.log") and os.access("/var/log/ifd-rcs380.log", os.W_OK), False)
print("RESULT", "PASS" if ok else "FAIL", f"(skips={skips})")
sys.exit(0 if ok else 1)
