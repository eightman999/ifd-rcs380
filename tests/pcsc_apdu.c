/* macOS 標準の PC/SC 経由で RC-S380 上のカードに APDU を送る確認用ツール。
 *
 * ビルド: cc -o target/pcsc_apdu tests/pcsc_apdu.c -framework PCSC
 * 実行:   target/pcsc_apdu <APDU の16進> [<APDU の16進> ...]
 *
 * カードが載るまで最大 15 秒待つ。表示するのは ATR と、各応答の長さ・ステータスワードだけ
 * （応答データは表示しない）。INS=20（VERIFY）でデータ付きの APDU は送らない。
 */
#include <PCSC/winscard.h>
#include <PCSC/wintypes.h>
#include <ctype.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

static int parse_hex(const char *s, BYTE *out, int cap) {
    int n = 0, hi = -1;
    for (; *s; s++) {
        if (isspace((unsigned char)*s)) continue;
        int v = isdigit((unsigned char)*s) ? *s - '0'
              : (*s >= 'a' && *s <= 'f') ? *s - 'a' + 10
              : (*s >= 'A' && *s <= 'F') ? *s - 'A' + 10 : -1;
        if (v < 0) return -1;
        if (hi < 0) hi = v;
        else { if (n >= cap) return -1; out[n++] = (BYTE)(hi << 4 | v); hi = -1; }
    }
    return hi < 0 ? n : -1;
}

int main(int argc, char **argv) {
    SCARDCONTEXT ctx;
    LONG rc = SCardEstablishContext(SCARD_SCOPE_SYSTEM, NULL, NULL, &ctx);
    if (rc != SCARD_S_SUCCESS) { printf("EstablishContext: 0x%08x\n", (unsigned)rc); return 2; }

    char readers[2048]; DWORD rlen = sizeof readers;
    rc = SCardListReaders(ctx, NULL, readers, &rlen);
    if (rc != SCARD_S_SUCCESS) { printf("ListReaders: 0x%08x\n", (unsigned)rc); return 2; }
    const char *target = NULL;
    for (const char *p = readers; *p; p += strlen(p) + 1)
        if (strstr(p, "RC-S380")) target = p;
    if (!target) { printf("RC-S380 のリーダーが一覧にありません\n"); return 1; }
    printf("reader: %s\n", target);

    SCARDHANDLE h = 0; DWORD proto = 0;
    for (int i = 0; i < 60; i++) {
        rc = SCardConnect(ctx, target, SCARD_SHARE_SHARED,
                          SCARD_PROTOCOL_T0 | SCARD_PROTOCOL_T1, &h, &proto);
        if (rc == SCARD_S_SUCCESS) break;
        usleep(250000);
    }
    if (rc != SCARD_S_SUCCESS) { printf("Connect: 0x%08x（カードが見つかりません）\n", (unsigned)rc); return 1; }
    const SCARD_IO_REQUEST *pci = proto == SCARD_PROTOCOL_T1 ? SCARD_PCI_T1 : SCARD_PCI_T0;

    char name[256]; DWORD nlen = sizeof name, state, p2; BYTE atr[64]; DWORD alen = sizeof atr;
    if (SCardStatus(h, name, &nlen, &state, &p2, atr, &alen) == SCARD_S_SUCCESS) {
        printf("ATR: ");
        for (DWORD i = 0; i < alen; i++) printf("%02X", atr[i]);
        printf("\n");
    }

    int bad = 0;
    for (int a = 1; a < argc; a++) {
        BYTE c[300], r[600]; DWORD rl = sizeof r;
        int n = parse_hex(argv[a], c, sizeof c);
        if (n < 4) { printf("APDU %d: 16進として読めません\n", a); bad = 1; continue; }
        if (c[1] == 0x20 && n > 5) { printf("APDU %d: データ付き VERIFY は送りません\n", a); bad = 1; continue; }
        rc = SCardTransmit(h, pci, c, (DWORD)n, NULL, r, &rl);
        if (rc != SCARD_S_SUCCESS) { printf("APDU %d: Transmit 0x%08x\n", a, (unsigned)rc); bad = 1; continue; }
        if (rl >= 2) printf("APDU %d: > len=%d  < len=%u SW=%02X%02X\n", a, n, (unsigned)rl, r[rl-2], r[rl-1]);
        else printf("APDU %d: > len=%d  < len=%u\n", a, n, (unsigned)rl);
    }
    SCardDisconnect(h, SCARD_LEAVE_CARD);
    SCardReleaseContext(ctx);
    return bad;
}
