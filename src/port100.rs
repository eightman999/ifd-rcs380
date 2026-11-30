//! 機器のコマンド層（docs/protocol-notes.md 3 章）。
//!
//! 1 コマンド = 「コマンドフレーム送信 → ACK 受信 → 応答フレーム受信」。

use std::time::Duration;

use crate::error::{Error, Result};
use crate::frame::{self, Frame};
use crate::isodep::RfLink;
use crate::transport::Transport;

const CMD: u8 = 0xD6;
const RSP: u8 = 0xD7;

pub const CODE_RF_SPEED: u8 = 0x00;
pub const CODE_PROTOCOL: u8 = 0x02;
pub const CODE_RF_TRANSCEIVE: u8 = 0x04;
pub const CODE_RF_OFF: u8 = 0x06;
pub const CODE_FIRMWARE: u8 = 0x20;
pub const CODE_VERSION: u8 = 0x22;
pub const CODE_INIT: u8 = 0x2A;

/// RF 速度設定 Type B 106kbps（観測値）
pub const SPEED_TYPE_B: [u8; 4] = [0x03, 0x07, 0x0F, 0x07];
/// RF 速度設定 Type A 106kbps（観測値）
pub const SPEED_TYPE_A: [u8; 4] = [0x02, 0x03, 0x0F, 0x03];
/// RF 速度設定 FeliCa 212kbps（観測値）
pub const SPEED_FELICA: [u8; 4] = [0x01, 0x01, 0x0F, 0x01];

/// プロトコル設定の既定値（観測値）
pub const PROTO_DEFAULT: [u8; 38] = [
    0x00, 0x18, 0x01, 0x01, 0x02, 0x01, 0x03, 0x00, 0x04, 0x00, 0x05, 0x00, 0x06, 0x00, 0x07, 0x08, 0x08, 0x00, 0x09,
    0x00, 0x0A, 0x00, 0x0B, 0x00, 0x0C, 0x00, 0x0E, 0x04, 0x0F, 0x00, 0x10, 0x00, 0x11, 0x00, 0x12, 0x00, 0x13, 0x06,
];

/// プロトコル設定の Type B 用上書き（観測値）
pub const PROTO_TYPE_B: [u8; 10] = [0x0B, 0x01, 0x09, 0x01, 0x0C, 0x01, 0x0A, 0x01, 0x00, 0x14];

/// プロトコル設定 Type A の検出用上書き（REQA 送信前。観測値）
pub const PROTO_TYPE_A_DETECT: [u8; 10] = [0x01, 0x00, 0x02, 0x00, 0x05, 0x01, 0x00, 0x06, 0x07, 0x07];
/// プロトコル設定 Type A 衝突防止の前（1 つ目。観測値）
pub const PROTO_TYPE_A_ANTICOLL_1: [u8; 4] = [0x04, 0x01, 0x07, 0x08];
/// プロトコル設定 Type A 衝突防止の前（2 つ目 = CRC なし。観測値）
pub const PROTO_TYPE_A_ANTICOLL_2: [u8; 4] = [0x01, 0x00, 0x02, 0x00];
/// プロトコル設定 Type A SELECT の前（CRC あり。観測値）
pub const PROTO_TYPE_A_SELECT: [u8; 4] = [0x01, 0x01, 0x02, 0x01];
/// プロトコル設定 Type A RATS の前（ブロック伝送もこの設定のまま。観測値）
pub const PROTO_TYPE_A_RATS: [u8; 4] = [0x04, 0x01, 0x05, 0x01];
/// プロトコル設定 FeliCa 用上書き（観測値）
pub const PROTO_FELICA: [u8; 2] = [0x00, 0x18];

const ACK_TIMEOUT: Duration = Duration::from_millis(1000);
const RESPONSE_MARGIN: Duration = Duration::from_millis(1000);

const RF_STATUS_OK: u32 = 0x0000_0000;
const RF_STATUS_TIMEOUT: u32 = 0x0000_0080;

pub struct Port100<T: Transport> {
    t: T,
    /// ファーム版（`D7 21` の後ろ 2 バイト。意味は推定）
    pub firmware: Option<[u8; 2]>,
}

impl<T: Transport> Port100<T> {
    pub fn new(t: T) -> Self {
        Port100 { t, firmware: None }
    }

    /// コマンドを送り、応答の「コード+1」の後ろ（結果部）を返す。
    pub fn command(&mut self, code: u8, args: &[u8], response_timeout: Duration) -> Result<Vec<u8>> {
        let mut data = Vec::with_capacity(args.len() + 2);
        data.extend_from_slice(&[CMD, code]);
        data.extend_from_slice(args);
        self.t.write(&frame::build(&data))?;

        match frame::parse(&self.t.read(ACK_TIMEOUT)?)? {
            Frame::Ack => {}
            Frame::Data(_) => return Err(Error::Device("expected ACK, got data frame".into())),
        }
        let d = match frame::parse(&self.t.read(response_timeout)?)? {
            Frame::Data(d) => d,
            Frame::Ack => return Err(Error::Device("expected response, got ACK".into())),
        };
        if d.len() < 2 || d[0] != RSP || d[1] != code.wrapping_add(1) {
            return Err(Error::Device(format!("unexpected response header for command 0x{code:02x}")));
        }
        Ok(d[2..].to_vec())
    }

    fn command_ok(&mut self, code: u8, args: &[u8]) -> Result<()> {
        let r = self.command(code, args, ACK_TIMEOUT)?;
        match r.first() {
            Some(0x00) => Ok(()),
            Some(s) => Err(Error::Device(format!("command 0x{code:02x} failed, result 0x{s:02x}"))),
            None => Err(Error::Device(format!("command 0x{code:02x}: empty result"))),
        }
    }

    /// 開始手順: ACK 送信 → 10ms で読み捨て → 初期化 → ファーム版 → 版情報 → RF オフ。
    pub fn start(&mut self) -> Result<()> {
        self.t.write(&frame::ACK)?;
        match self.t.read(Duration::from_millis(10)) {
            Ok(_) | Err(Error::Timeout) => {}
            Err(e) => return Err(e),
        }
        self.command_ok(CODE_INIT, &[0x01])?;
        let fw = self.command(CODE_FIRMWARE, &[], ACK_TIMEOUT)?;
        if fw.len() >= 2 {
            self.firmware = Some([fw[0], fw[1]]);
        }
        self.command(CODE_VERSION, &[], ACK_TIMEOUT)?;
        self.rf_off()
    }

    /// 終了手順の最後（ACK を 1 回送る）。RF オフは呼び出し側で先に行う。
    pub fn stop(&mut self) -> Result<()> {
        self.t.write(&frame::ACK)
    }

    pub fn rf_off(&mut self) -> Result<()> {
        self.command_ok(CODE_RF_OFF, &[0x00])
    }

    pub fn set_rf_speed_type_b(&mut self) -> Result<()> {
        self.command_ok(CODE_RF_SPEED, &SPEED_TYPE_B)
    }

    pub fn set_protocol_default(&mut self) -> Result<()> {
        self.command_ok(CODE_PROTOCOL, &PROTO_DEFAULT)
    }

    pub fn set_protocol_type_b(&mut self) -> Result<()> {
        self.command_ok(CODE_PROTOCOL, &PROTO_TYPE_B)
    }

    /// Type B 用の 3 コマンド（速度 → 既定値 → Type B 上書き）。
    pub fn apply_type_b_settings(&mut self) -> Result<()> {
        self.set_rf_speed_type_b()?;
        self.set_protocol_default()?;
        self.set_protocol_type_b()
    }

    pub fn set_rf_speed(&mut self, speed: &[u8; 4]) -> Result<()> {
        self.command_ok(CODE_RF_SPEED, speed)
    }

    pub fn set_protocol(&mut self, args: &[u8]) -> Result<()> {
        self.command_ok(CODE_PROTOCOL, args)
    }

    /// 速度 → 既定値 → 上書き の 3 コマンド（技術ごとの共通形）。
    fn apply_with_override(&mut self, speed: &[u8; 4], over: &[u8]) -> Result<()> {
        self.set_rf_speed(speed)?;
        self.set_protocol_default()?;
        self.set_protocol(over)
    }

    /// Type A の REQA 前の 3 コマンド。
    pub fn apply_type_a_detect_settings(&mut self) -> Result<()> {
        self.apply_with_override(&SPEED_TYPE_A, &PROTO_TYPE_A_DETECT)
    }

    /// Type A の RATS 前（および RATS 後のブロック伝送）の 3 コマンド。
    pub fn apply_type_a_rats_settings(&mut self) -> Result<()> {
        self.apply_with_override(&SPEED_TYPE_A, &PROTO_TYPE_A_RATS)
    }

    /// Type A 衝突防止の前の 2 コマンド。
    pub fn apply_type_a_anticoll_settings(&mut self) -> Result<()> {
        self.set_protocol(&PROTO_TYPE_A_ANTICOLL_1)?;
        self.set_protocol(&PROTO_TYPE_A_ANTICOLL_2)
    }

    /// Type A SELECT の前の 1 コマンド。
    pub fn apply_type_a_select_settings(&mut self) -> Result<()> {
        self.set_protocol(&PROTO_TYPE_A_SELECT)
    }

    /// FeliCa の 3 コマンド。
    pub fn apply_felica_settings(&mut self) -> Result<()> {
        self.apply_with_override(&SPEED_FELICA, &PROTO_FELICA)
    }

    /// RF 送受信。`timeout_01ms` は 0.1ms 単位。成功時はカードからの受信データを返す。
    pub fn rf_transceive(&mut self, tx: &[u8], timeout_01ms: u16) -> Result<Vec<u8>> {
        let mut args = Vec::with_capacity(tx.len() + 2);
        args.extend_from_slice(&timeout_01ms.to_le_bytes());
        args.extend_from_slice(tx);
        let wait = Duration::from_micros(timeout_01ms as u64 * 100) + RESPONSE_MARGIN;
        let r = self.command(CODE_RF_TRANSCEIVE, &args, wait)?;
        if r.len() < 4 {
            return Err(Error::Device("RF response too short".into()));
        }
        let status = u32::from_le_bytes([r[0], r[1], r[2], r[3]]);
        match status {
            RF_STATUS_OK => {
                // 状態の直後の 1 バイト（観測では常に 0x08。意味は未確定）を読み飛ばす
                if r.len() < 5 {
                    return Err(Error::Device("RF response missing marker byte".into()));
                }
                Ok(r[5..].to_vec())
            }
            RF_STATUS_TIMEOUT => Err(Error::NoResponse),
            other => Err(Error::Rf(other)),
        }
    }
}

impl<T: Transport> RfLink for Port100<T> {
    fn exchange(&mut self, tx: &[u8], timeout_01ms: u16) -> Result<Vec<u8>> {
        self.rf_transceive(tx, timeout_01ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{Event, MockTransport};

    fn exch(cmd: &[u8], rsp: &[u8]) -> Vec<Event> {
        vec![Event::Out(frame::build(cmd)), Event::In(frame::ACK.to_vec()), Event::In(frame::build(rsp))]
    }

    #[test]
    fn rf_transceive_status_handling() {
        let mut ev = Vec::new();
        ev.extend(exch(&[0xD6, 0x04, 0x36, 0x01, 0xAA], &[0xD7, 0x05, 0, 0, 0, 0, 0x08, 0x01, 0x02]));
        ev.extend(exch(&[0xD6, 0x04, 0x36, 0x01, 0xAA], &[0xD7, 0x05, 0x80, 0, 0, 0]));
        ev.extend(exch(&[0xD6, 0x04, 0x36, 0x01, 0xAA], &[0xD7, 0x05, 0x01, 0, 0, 0, 0x08]));
        let m = MockTransport::from_events(ev, true);
        let mut p = Port100::new(m.clone());
        assert_eq!(p.rf_transceive(&[0xAA], 310).unwrap(), vec![1, 2]);
        assert_eq!(p.rf_transceive(&[0xAA], 310), Err(Error::NoResponse));
        assert_eq!(p.rf_transceive(&[0xAA], 310), Err(Error::Rf(1)));
        assert_eq!(m.remaining(), 0);
    }

    #[test]
    fn wrong_response_code_is_error() {
        let ev = exch(&[0xD6, 0x06, 0x00], &[0xD7, 0x09, 0x00]);
        let mut p = Port100::new(MockTransport::from_events(ev, true));
        assert!(p.rf_off().is_err());
    }

    #[test]
    fn nonzero_result_is_error() {
        let ev = exch(&[0xD6, 0x06, 0x00], &[0xD7, 0x07, 0x01]);
        let mut p = Port100::new(MockTransport::from_events(ev, true));
        assert!(p.rf_off().is_err());
    }
}
