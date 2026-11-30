//! USB 転送の抽象と実装。
//!
//! - `Transport`: 1 回の書き込み（OUT）と、タイムアウト付きの 1 回の読み出し（IN）
//! - `NusbTransport`: nusb（純 Rust）による実機用実装
//! - `MockTransport`: 通信記録（jsonl）または台本の再生用

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nusb::transfer::{Buffer, Bulk, In, Out, TransferError};
use nusb::MaybeFuture;

use crate::error::{Error, Result};

pub const VID: u16 = 0x054C;
pub const PID: u16 = 0x06C1;
const EP_OUT: u8 = 0x02;
const EP_IN: u8 = 0x81;
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// 1 回の読み出しで受け取る最大バイト数（観測では 300 を要求。パケット長の倍数に切り上げる）
const READ_REQUEST: usize = 512;

pub trait Transport {
    fn write(&mut self, data: &[u8]) -> Result<()>;
    /// 1 転送分を読む。タイムアウトは `Error::Timeout`。
    fn read(&mut self, timeout: Duration) -> Result<Vec<u8>>;
}

// ---------------------------------------------------------------- nusb

pub struct NusbTransport {
    ep_out: nusb::Endpoint<Bulk, Out>,
    ep_in: nusb::Endpoint<Bulk, In>,
    read_len: usize,
    // インターフェースとデバイスは、エンドポイントが生きている間は保持する
    _interface: nusb::Interface,
    _device: nusb::Device,
}

fn usb_err(what: &str, e: impl std::fmt::Display) -> Error {
    Error::Usb(format!("{what}: {e}"))
}

impl NusbTransport {
    /// VID 054c / PID 06c1 の最初の 1 台を開き、インターフェース 0 を取得する。
    pub fn open() -> Result<Self> {
        let info = nusb::list_devices()
            .wait()
            .map_err(|e| usb_err("list devices", e))?
            .find(|d| d.vendor_id() == VID && d.product_id() == PID)
            .ok_or_else(|| Error::Usb("RC-S380 (054c:06c1) not found".into()))?;
        let device = info.open().wait().map_err(|e| usb_err("open device", e))?;
        // RC-S380 はデバイスクラスがベンダー独自 (255) のため、macOS は挿しただけでは
        // 構成を選ばない（インターフェースが現れない）。未構成なら構成 1 を選ぶ。
        if device.active_configuration().is_err() {
            device.set_configuration(1).wait().map_err(|e| usb_err("set configuration 1", e))?;
        }
        // 構成直後はインターフェースの登録に少し時間がかかることがある。
        let mut claimed = device.claim_interface(0).wait();
        for _ in 0..10 {
            if claimed.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
            claimed = device.claim_interface(0).wait();
        }
        let interface = claimed.map_err(|e| usb_err("claim interface 0", e))?;
        let ep_out = interface.endpoint::<Bulk, Out>(EP_OUT).map_err(|e| usb_err("endpoint OUT", e))?;
        let ep_in = interface.endpoint::<Bulk, In>(EP_IN).map_err(|e| usb_err("endpoint IN", e))?;
        let mps = ep_in.max_packet_size().max(1);
        let read_len = READ_REQUEST.div_ceil(mps) * mps;
        Ok(NusbTransport { ep_out, ep_in, read_len, _interface: interface, _device: device })
    }
}

fn map_transfer(e: TransferError) -> Error {
    match e {
        TransferError::Cancelled => Error::Timeout,
        other => Error::Usb(other.to_string()),
    }
}

impl Transport for NusbTransport {
    fn write(&mut self, data: &[u8]) -> Result<()> {
        // transfer_blocking はタイムアウト時に転送を取り消して完了を待つ。
        let c = self.ep_out.transfer_blocking(Buffer::from(data), WRITE_TIMEOUT);
        match c.status {
            Ok(()) if c.actual_len == data.len() => Ok(()),
            Ok(()) => Err(Error::Usb(format!("short write {}/{}", c.actual_len, data.len()))),
            Err(TransferError::Cancelled) => Err(Error::Usb("write timeout".into())),
            Err(e) => Err(map_transfer(e)),
        }
    }

    fn read(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        // タイムアウトは nusb の `Endpoint::transfer_blocking(buf, timeout)` で実現する。
        // 時間切れなら転送を取り消し、status が Cancelled で返る。
        let c = self.ep_in.transfer_blocking(Buffer::new(self.read_len), timeout);
        match c.status {
            Ok(()) => Ok(c.buffer.to_vec()),
            // 取り消し前に一部届いていた場合は破棄して Timeout 扱い（1 コマンド 1 フレームのため）
            Err(e) => Err(map_transfer(e)),
        }
    }
}

// ---------------------------------------------------------------- mock

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// ホスト→機器（想定する送信内容）
    Out(Vec<u8>),
    /// 機器→ホスト（返す内容）
    In(Vec<u8>),
    /// 機器→ホスト（読み出しタイムアウト）
    InTimeout,
}

#[derive(Debug, Default)]
struct MockState {
    events: Vec<Event>,
    cursor: usize,
    strict: bool,
    skipped_out: usize,
    log_out: VecDeque<Vec<u8>>,
}

/// 台本を再生するモック。
///
/// - strict: 送信は台本の次の Out と完全一致しなければ失敗
/// - 非 strict: 台本の現在位置より後ろにある最初の一致する Out まで読み飛ばす
///   （実装が送らない Type A 検出などを含む記録をそのまま使うため）。一致する Out が
///   無ければ失敗（= 想定外の送信）。
#[derive(Clone)]
pub struct MockTransport {
    st: Arc<Mutex<MockState>>,
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap_or(0)).collect()
}

fn json_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let pat = format!("\"{key}\": ");
    let i = line.find(&pat)? + pat.len();
    let rest = &line[i..];
    if let Some(r) = rest.strip_prefix('"') {
        let j = r.find('"')?;
        Some(&r[..j])
    } else {
        let j = rest.find([',', '}']).unwrap_or(rest.len());
        Some(rest[..j].trim())
    }
}

impl MockTransport {
    pub fn from_events(events: Vec<Event>, strict: bool) -> Self {
        MockTransport { st: Arc::new(Mutex::new(MockState { events, strict, ..Default::default() })) }
    }

    /// 通信記録（1 行 1 転送の jsonl）から作る。
    pub fn from_jsonl(text: &str, strict: bool) -> Self {
        let mut ev = Vec::new();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let dir = json_field(line, "dir").unwrap_or("");
            let hex = json_field(line, "hex").filter(|h| *h != "null");
            let err = json_field(line, "error").filter(|e| *e != "null");
            match (dir, hex, err) {
                ("out", Some(h), _) => ev.push(Event::Out(unhex(h))),
                ("in", Some(h), _) => ev.push(Event::In(unhex(h))),
                ("in", None, Some(_)) => ev.push(Event::InTimeout),
                _ => {}
            }
        }
        Self::from_events(ev, strict)
    }

    /// 台本の残り（未消費）の件数。
    pub fn remaining(&self) -> usize {
        let s = self.st.lock().unwrap_or_else(|e| e.into_inner());
        s.events.len() - s.cursor
    }

    /// 読み飛ばした Out の数。
    pub fn skipped_out(&self) -> usize {
        self.st.lock().unwrap_or_else(|e| e.into_inner()).skipped_out
    }

    /// 台本の Out を書き換える（記録と実装の差、たとえばタイムアウト値を、記録ファイルを触らずに合わせる）。
    pub fn map_out(&self, f: impl Fn(&[u8]) -> Vec<u8>) {
        let mut s = self.st.lock().unwrap_or_else(|e| e.into_inner());
        for e in s.events.iter_mut() {
            if let Event::Out(d) = e {
                *d = f(d);
            }
        }
    }

    /// 実装が実際に送ったフレームの一覧（取り出すと空になる）。
    pub fn take_sent(&self) -> Vec<Vec<u8>> {
        self.st.lock().unwrap_or_else(|e| e.into_inner()).log_out.drain(..).collect()
    }
}

impl Transport for MockTransport {
    fn write(&mut self, data: &[u8]) -> Result<()> {
        let mut s = self.st.lock().unwrap_or_else(|e| e.into_inner());
        s.log_out.push_back(data.to_vec());
        let start = s.cursor;
        let found = if s.strict {
            matches!(s.events.get(start), Some(Event::Out(d)) if d == data).then_some(start)
        } else {
            (start..s.events.len()).find(|&i| matches!(&s.events[i], Event::Out(d) if d == data))
        };
        match found {
            Some(i) => {
                let skipped = s.events[start..i].iter().filter(|e| matches!(e, Event::Out(_))).count();
                s.skipped_out += skipped;
                s.cursor = i + 1;
                Ok(())
            }
            None => Err(Error::Device(format!("mock: unexpected write ({} bytes) at event {start}", data.len()))),
        }
    }

    fn read(&mut self, _timeout: Duration) -> Result<Vec<u8>> {
        let mut s = self.st.lock().unwrap_or_else(|e| e.into_inner());
        let c = s.cursor;
        match s.events.get(c).cloned() {
            Some(Event::In(d)) => {
                s.cursor += 1;
                Ok(d)
            }
            Some(Event::InTimeout) => {
                s.cursor += 1;
                Err(Error::Timeout)
            }
            Some(Event::Out(_)) => Err(Error::Device(format!("mock: read where script expects a write (event {c})"))),
            None => Err(Error::Device("mock: read past end of script".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jsonl_parse_and_replay() {
        let text = r#"{"dir": "out", "ep": 2, "hex": "0102", "error": null}
{"dir": "in", "ep": 129, "hex": null, "error": "USBErrorTimeout"}
{"dir": "in", "ep": 129, "hex": "0a0b", "error": null}
"#;
        let mut m = MockTransport::from_jsonl(text, true);
        assert!(m.write(&[9]).is_err());
        let mut m = MockTransport::from_jsonl(text, true);
        m.write(&[1, 2]).unwrap();
        assert_eq!(m.read(Duration::from_millis(1)), Err(Error::Timeout));
        assert_eq!(m.read(Duration::from_millis(1)).unwrap(), vec![0x0a, 0x0b]);
        assert_eq!(m.remaining(), 0);
        assert!(m.read(Duration::from_millis(1)).is_err());
    }

    #[test]
    fn lenient_skips_forward_only() {
        let ev = vec![Event::Out(vec![1]), Event::In(vec![0xA]), Event::Out(vec![2]), Event::In(vec![0xB])];
        let mut m = MockTransport::from_events(ev, false);
        m.write(&[2]).unwrap();
        assert_eq!(m.skipped_out(), 1);
        assert_eq!(m.read(Duration::ZERO).unwrap(), vec![0xB]);
        assert!(m.write(&[1]).is_err(), "must not go backwards");
    }
}
