# ifd-rcs380

Sony の NFC リーダー **RC-S380/S（PaSoRi）** を、macOS の標準 IC カードリーダー（PC/SC）として使えるようにする非公式ドライバです。Rust 製で、マイナンバーカード（Type B）、Type A の ISO 14443-4 カード、FeliCa に対応しています。

> **English summary** — An unofficial macOS PC/SC driver (IFD handler bundle) for the Sony RC-S380/S NFC reader, written in Rust. It makes the reader show up in `SCardListReaders` and works with ISO 14443-4 Type A/B cards and FeliCa (read-only pseudo-APDUs). The protocol implementation was written from USB traces of the author's own device and public standards. Tested on macOS 26 / Apple Silicon only. Not affiliated with or endorsed by Sony.

RC-S380 は macOS では公式にサポートされておらず、OS 標準の CCID ドライバの対象でもありません。そのため、`nfcpy` のように USB を直接扱うソフトからしか使えませんでした。このドライバを入れると、PC/SC を使う一般のアプリから RC-S380 が見えるようになります。

## 対応状況

| カード | 状態 | できること |
|---|---|---|
| Type B（ISO 14443-4）: マイナンバーカードなど | 実機確認済み | APDU の送受信、着脱の検出 |
| Type A（ISO 14443-4）: 4 バイト UID | 実機確認済み | APDU の送受信、着脱の検出 |
| Type A（ISO 14443-4）: 7 / 10 バイト UID | 実装済み・実機未確認 | 同上（模擬データでのみ検証） |
| FeliCa（212kbps） | 実機確認済み | IDm / PMm の取得、1 ブロックの読み出し |
| Type A の ISO 14443-4 非対応カード（MIFARE Classic など） | 非対応 | 「カード無し」として扱います |

FeliCa の書き込みは実装していません。読み出しも、Polling で最初に応答したシステムのサービスに限られます。

## 動作確認環境

確認したのは次の 1 構成だけです。ほかの環境で動く保証はありません。

- macOS 26.7.3（Apple Silicon）
- RC-S380/S（USB `054c:06c1`、ファームウェア 1.11）
- Rust 1.92（stable）と nightly

JPKI 利用者クライアントソフトや e-Tax といった実際のアプリからの利用は未確認です。確認したのは、PC/SC の API（`SCardConnect` / `SCardTransmit`）からの接続と APDU の送受信までです。

## インストール

### 必要なもの

- Xcode Command Line Tools
- Rust（`rustup`）と、ターゲット `aarch64-apple-darwin` / `x86_64-apple-darwin`
- 任意: nightly ツールチェーンと `rust-src`（`arm64e` スライスを含める場合）

```bash
rustup target add aarch64-apple-darwin x86_64-apple-darwin
rustup toolchain install nightly --profile minimal --component rust-src
```

### ビルドと導入

```bash
./build.sh
sudo ./reinstall.sh
```

そのあと RC-S380 を挿し直してください。`system_profiler SPSmartCardsDataType` の Readers に `SONY RC-S380/S` が出れば導入できています。

- `build.sh` はユニバーサルバイナリ（x86_64 / arm64 / arm64e）を作り、`dist/ifd-rcs380.bundle` にまとめて ad-hoc 署名します。nightly が無い場合は arm64e を省いて続行します。
- `reinstall.sh` はバンドルを `/usr/local/libexec/SmartCardServices/drivers/` に置き、リーダー管理プロセス（`com.apple.ifdreader` と `com.apple.ifdbundle`）を強制終了します。プロセスは launchd が必要時に起動し直します。ほかのスマートカードリーダー（YubiKey の PIV など）が数秒途切れます。

### アンインストール

```bash
sudo ./remove.sh
```

バンドルを削除して管理プロセスを止めます。`drivers` フォルダ自体は残します。

### 導入まわりの注意

macOS 26 で実際に確かめた挙動です。

- **ドライバ一覧は管理プロセスの起動時にしか読まれません。** バンドルを置いただけでは反映されません。
- **`launchctl kickstart -k` は SIP に拒否されます。** 通常の `killall`（SIGTERM）でもプロセスは終了しませんでした。そのため `killall -KILL` を使っています。SIP を無効にする必要はありません。
- **ad-hoc 署名で読み込まれます。** Developer ID の署名は不要でした。
- **ドライバは root で動きます。** 読み込み先の `com.apple.ifdbundle` が root のプロセスだからです。内容を確認したうえで導入してください。
- **導入中はドライバが USB を掴み続けます。** `nfcpy` など USB を直接使うソフトは同時に使えません。使うときは `remove.sh` で外してください。

## 使い方

導入後は、PC/SC を使うアプリから通常のリーダーとして見えます。ISO 14443-4 のカード（Type A / B）には APDU がそのまま届きます。

### 疑似 APDU

カードには送らず、ドライバが応答する命令です。

| 命令 | 対象 | 応答 |
|---|---|---|
| `FF CA 00 00 00` | すべて | 識別子（UID / PUPI / IDm）+ `90 00` |
| `FF CA 01 00 00` | Type A | ATS の履歴バイト + `90 00` |
| `FF CA 01 00 00` | FeliCa | PMm + `90 00` |
| `FF A4 00 01 02 <サービスコード 下位> <上位>` | FeliCa | 読み出すサービスを選ぶ。`90 00` |
| `FF B0 <ブロック番号 上位> <下位> <Le>` | FeliCa | 選んだサービスの 1 ブロック（16 バイト）+ `90 00`。Le は `00` か `10` |

FeliCa で上記以外の命令（書き込みの `FF D6` を含む）を送ると `6A 81` を返します。

例: 交通系 IC カードの利用履歴（サービス `090F`）の先頭ブロックを読む。

```text
FF A4 00 01 02 0F 09   → 90 00
FF B0 00 00 00         → <16 バイト> 90 00
```

### ATR

PC/SC Part 3 の非接触カードの形式で組み立てます。

| カード | ATR |
|---|---|
| Type B | `3B 88 80 01 <ATQB のアプリデータ 4> <プロトコル情報 3> <MBLI> <TCK>` |
| Type A | `3B 8n 80 01 <ATS の履歴バイト n> <TCK>` |
| FeliCa | `3B 8F 80 01 80 4F 0C A0 00 00 03 06 11 00 3B 00 00 00 00 42` |

マイナンバーカードの ATR は `3B 88 80 01 00 4B 51 FF B3 81 D1 00 0F` になります。

### 確認用 CLI

ドライバを導入していない状態で、一般ユーザー権限のまま実機を試せます（ドライバ導入中は USB を取り合うので使えません）。

```bash
cargo run --release --bin rcs380-cli -- detect
cargo run --release --bin rcs380-cli -- watch --seconds 10
cargo run --release --bin rcs380-cli -- felica-read --service 090f --block 0
cargo run --release --bin rcs380-cli -- apdu 00A4040C0AD392F000260100000001
```

識別子は既定で先頭 2 桁だけ表示します（`--show-id` で全表示）。応答データも既定では長さとステータスワードだけです（`--show-data` で表示）。`VERIFY`（INS `20`）にデータが付いた APDU は、暗証番号の誤送信を防ぐため送信を拒否します。

## 制限事項

- リーダーは 1 台だけを想定しています（最初に見つかった `054c:06c1`）。
- 通信速度は 106kbps（Type A / B）と 212kbps（FeliCa）固定です。高速化の交渉（PPS）は行いません。
- FeliCa は 1 システム・1 サービス・1 ブロックずつの読み出しだけです。複数システムの切り替えと書き込みはできません。
- ISO 14443-4 の連鎖と待ち時間延長（WTX）は実装していますが、実機では発生せず、模擬データでのみ検証しています。
- 機器が返す状態値のうち、成功とタイムアウト以外は未観測で、すべてエラーとして扱います。
- バージョン 0.x の間は、挙動やファイル構成を予告なく変えることがあります。

## プライバシーとログ

- ドライバは syslog と `/var/log/ifd-rcs380.log` にログを残します。記録するのは関数名・長さ・ステータスワード・カード種別・戻り値だけです。APDU の中身、応答データ、カードの識別子は記録しません。
- `trace/` の記録ツールが出力する `*.raw.jsonl` には、カードの応答がそのまま入ります。`.gitignore` で除外していますが、手元で記録した場合は取り扱いに注意してください。
- `tests/fixtures/` の通信記録は、識別子を架空の値に差し替えてチェックサムを再計算したものです。

## 実装の根拠と独立性について

RC-S380 のコマンド仕様は一般公開されていません。このドライバは次の 2 つだけを根拠に書いています。

1. **作者の手元の RC-S380 が実際にやり取りした USB のバイト列の記録。** 既存の読み出しツールで機器を動かし、libusb のラッパー層で転送内容を保存しました（[trace/capture.py](trace/capture.py)）。そこから読み取った内容を [docs/protocol-notes.md](docs/protocol-notes.md) にまとめています。観測した事実と推定は区別して書いています。
2. **公開規格。** ISO/IEC 14443-3 / -4、JIS X 6319-4、PC/SC Part 3。

`nfcpy`（EUPL）や Linux カーネルの `port100.c`（GPL-2.0）など、既存実装のソースコードは参照・移植していません。各設定値の意味が分からない箇所は、観測した値をそのまま送っています。

正直に書いておくべき点が 1 つあります。**このドライバは AI（Anthropic の Claude）の支援を受けて開発しました。** AI は学習の過程で既存実装のコードを見ている可能性があり、厳密な意味でのクリーンルーム実装であることは保証できません。上記の方法で距離を取っていますが、ライセンス面の厳格さが必要な用途では、この点をご自身で評価してください。

## テスト

```bash
cargo test
```

ハードウェア無しで走ります。フレームとチェックサム、通信記録の再生（Type A / B / FeliCa）、ISO 14443-4 の連鎖・WTX・在席確認、疑似 APDU の各分岐を検証します。

実機での確認用に、カードの載せ替えを案内するスクリプトがあります。どちらも表示するのは種別・ATR・長さ・ステータスワードだけです。

- [tests/hw_session.sh](tests/hw_session.sh): CLI での確認（ドライバを外した状態で実行）
- [tests/pcsc_session.sh](tests/pcsc_session.sh): PC/SC 経由での確認（ドライバを導入した状態で実行）。事前に `cc -o target/pcsc_test tests/pcsc_test.c -framework PCSC` と `cc -o target/pcsc_apdu tests/pcsc_apdu.c -framework PCSC` でビルドしてください

## 構成

| パス | 内容 |
|---|---|
| `src/lib.rs` | IFD ハンドラの公開関数（`IFDHCreateChannelByName` など 10 個） |
| `src/reader.rs` | カードの検出・在席確認・APDU 中継の状態機械 |
| `src/port100.rs`, `src/frame.rs` | 機器とのフレームとコマンド |
| `src/typea.rs`, `src/typeb.rs`, `src/felica.rs` | 各方式の検出と起動 |
| `src/isodep.rs` | ISO/IEC 14443-4 のブロック伝送 |
| `src/transport.rs` | USB（[nusb](https://crates.io/crates/nusb)）とテスト用の模擬機器 |
| `src/bin/rcs380-cli.rs` | 確認用 CLI |
| `docs/protocol-notes.md` | 通信記録からまとめた仕様メモ |
| `trace/` | 通信の記録・表示ツール（記録そのものは含みません） |

## ライセンス

[Apache License 2.0](LICENSE)

依存ライブラリは [nusb](https://crates.io/crates/nusb)（MIT / Apache-2.0）とその依存だけです。

## 免責

- 非公式のソフトウェアです。ソニー株式会社とは関係がなく、同社の承認やサポートを受けたものではありません。
- 無保証です。システムのスマートカード基盤に root 権限で読み込まれるソフトウェアであることを理解したうえで、自己責任で使ってください。
- FeliCa、PaSoRi はソニーグループ株式会社またはその関連会社の商標または登録商標です。その他の製品名は各社の商標または登録商標です。
