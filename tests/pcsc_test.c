/* macOS 標準の PC/SC 経由で RC-S380 を使えるかを確かめる。
 *
 * ビルド: cc -o target/pcsc_test tests/pcsc_test.c -framework PCSC
 * 実行:   target/pcsc_test [証明書の保存先]
 *
 * 行うこと: リーダー一覧 → "RC-S380" を含むリーダーに接続 → ATR 表示 →
 *           JPKI AP を SELECT → 利用者証明用証明書 EF を READ BINARY で読む。
 * 暗証番号を使う命令は送らない。証明書の中身は表示しない（長さだけ）。
 */
#include <PCSC/winscard.h>
#include <PCSC/wintypes.h>
#include <stdio.h>
#include <string.h>

static LONG tx(SCARDHANDLE h, const SCARD_IO_REQUEST *pci, const BYTE *c, DWORD cl,
               BYTE *r, DWORD *rl) {
    return SCardTransmit(h, pci, c, cl, NULL, r, rl);
}

int main(int argc, char **argv) {
    SCARDCONTEXT ctx;
    LONG rc = SCardEstablishContext(SCARD_SCOPE_SYSTEM, NULL, NULL, &ctx);
    if (rc != SCARD_S_SUCCESS) { printf("EstablishContext: 0x%08x\n", (unsigned)rc); return 2; }

    char readers[2048]; DWORD rlen = sizeof readers;
    rc = SCardListReaders(ctx, NULL, readers, &rlen);
    if (rc != SCARD_S_SUCCESS) { printf("ListReaders: 0x%08x\n", (unsigned)rc); return 2; }
    const char *target = NULL;
    for (const char *p = readers; *p; p += strlen(p) + 1) {
        printf("reader: %s\n", p);
        if (strstr(p, "RC-S380")) target = p;
    }
    if (!target) { printf("RC-S380 のリーダーが一覧にありません\n"); return 1; }

    SCARDHANDLE h; DWORD proto;
    rc = SCardConnect(ctx, target, SCARD_SHARE_SHARED,
                      SCARD_PROTOCOL_T0 | SCARD_PROTOCOL_T1, &h, &proto);
    if (rc != SCARD_S_SUCCESS) { printf("Connect: 0x%08x\n", (unsigned)rc); return 1; }
    printf("connected: protocol=T%d\n", proto == SCARD_PROTOCOL_T1 ? 1 : 0);
    const SCARD_IO_REQUEST *pci = proto == SCARD_PROTOCOL_T1 ? SCARD_PCI_T1 : SCARD_PCI_T0;

    char name[256]; DWORD nlen = sizeof name, state, p2; BYTE atr[64]; DWORD alen = sizeof atr;
    rc = SCardStatus(h, name, &nlen, &state, &p2, atr, &alen);
    if (rc == SCARD_S_SUCCESS) {
        printf("ATR: ");
        for (DWORD i = 0; i < alen; i++) printf("%02X", atr[i]);
        printf("\n");
    } else printf("Status: 0x%08x\n", (unsigned)rc);

    BYTE r[512]; DWORD rl;
    static const BYTE sel_ap[] = {0x00,0xA4,0x04,0x0C,0x0A,0xD3,0x92,0xF0,0x00,0x26,0x01,0x00,0x00,0x00,0x01};
    rl = sizeof r; rc = tx(h, pci, sel_ap, sizeof sel_ap, r, &rl);
    if (rc != SCARD_S_SUCCESS || rl < 2) { printf("SELECT AP: 0x%08x\n", (unsigned)rc); return 1; }
    printf("SELECT JPKI AP: SW=%02X%02X\n", r[rl-2], r[rl-1]);

    static const BYTE sel_ef[] = {0x00,0xA4,0x02,0x0C,0x02,0x00,0x0A};
    rl = sizeof r; rc = tx(h, pci, sel_ef, sizeof sel_ef, r, &rl);
    if (rc != SCARD_S_SUCCESS || rl < 2) { printf("SELECT EF: 0x%08x\n", (unsigned)rc); return 1; }
    printf("SELECT EF 000A: SW=%02X%02X\n", r[rl-2], r[rl-1]);

    BYTE cert[4096]; DWORD total = 0, want = 4;
    while (total < want) {
        DWORD n = want - total; if (n > 200) n = 200;
        BYTE rb[] = {0x00, 0xB0, (BYTE)(total >> 8), (BYTE)total, (BYTE)n};
        rl = sizeof r; rc = tx(h, pci, rb, sizeof rb, r, &rl);
        if (rc != SCARD_S_SUCCESS || rl < 2 || r[rl-2] != 0x90) {
            printf("READ BINARY @%u: rc=0x%08x rl=%u\n", (unsigned)total, (unsigned)rc, (unsigned)rl);
            return 1;
        }
        memcpy(cert + total, r, rl - 2); total += rl - 2;
        if (want == 4 && total >= 4) {
            if (cert[0] != 0x30 || cert[1] != 0x82) { printf("DER ヘッダが想定外\n"); return 1; }
            want = 4 + ((DWORD)cert[2] << 8 | cert[3]);
            if (want > sizeof cert) { printf("証明書が大きすぎます\n"); return 1; }
        }
    }
    printf("certificate: %u bytes\n", (unsigned)total);
    if (argc > 1) {
        FILE *f = fopen(argv[1], "wb");
        if (f) { fwrite(cert, 1, total, f); fclose(f); printf("saved: %s\n", argv[1]); }
    }
    SCardDisconnect(h, SCARD_LEAVE_CARD);
    SCardReleaseContext(ctx);
    return 0;
}
