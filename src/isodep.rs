//! ISO/IEC 14443-4 のブロック伝送（docs/protocol-notes.md 5 章）。CID・NAD は使わない。

use crate::error::{Error, Result};
use crate::typeb::fwt_01ms;

/// RF での 1 往復。`timeout_01ms` は 0.1ms 単位。カード無応答は `Error::NoResponse`。
pub trait RfLink {
    fn exchange(&mut self, tx: &[u8], timeout_01ms: u16) -> Result<Vec<u8>>;
}

/// 応答の最大長（暴走防止）
const MAX_RESPONSE: usize = 1 << 20;
/// タイムアウトや再送要求への最大再試行回数
const MAX_RETRIES: u32 = 2;
/// 在席確認 1 回あたりのタイムアウト（0.1ms 単位 = 80ms）。R ブロックへの応答は即時のはず
const PROBE_TIMEOUT: u16 = 800;
const PROBE_ATTEMPTS: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Block {
    I { bn: u8, chain: bool, inf: Vec<u8> },
    RAck(u8),
    RNak(u8),
    Wtx(u8),
    Deselect,
}

fn parse_block(raw: &[u8]) -> Result<Block> {
    let pcb = *raw.first().ok_or_else(|| Error::Protocol("empty block".into()))?;
    // b2 は 1、b3(NAD)・b4(CID) は 0 でなければならない（使っていない）
    if pcb & 0x0E != 0x02 {
        return Err(Error::Protocol(format!("unsupported PCB 0x{pcb:02x}")));
    }
    match pcb >> 6 {
        0 if pcb & 0x20 == 0 => Ok(Block::I { bn: pcb & 1, chain: pcb & 0x10 != 0, inf: raw[1..].to_vec() }),
        2 if pcb & 0x20 != 0 => {
            if pcb & 0x10 == 0 {
                Ok(Block::RAck(pcb & 1))
            } else {
                Ok(Block::RNak(pcb & 1))
            }
        }
        3 if pcb & 1 == 0 => match pcb & 0x30 {
            0x00 => Ok(Block::Deselect),
            0x30 => {
                let w = raw.get(1).ok_or_else(|| Error::Protocol("S(WTX) without INF".into()))?;
                Ok(Block::Wtx(*w))
            }
            _ => Err(Error::Protocol(format!("unsupported S-block 0x{pcb:02x}"))),
        },
        _ => Err(Error::Protocol(format!("invalid PCB 0x{pcb:02x}"))),
    }
}

#[derive(Debug, Clone)]
pub struct IsoDep {
    fsc: usize,
    fwi: u8,
    bn: u8,
}

impl IsoDep {
    pub fn new(fsc: usize, fwi: u8) -> Self {
        IsoDep { fsc, fwi: fwi.min(14), bn: 0 }
    }

    pub fn block_number(&self) -> u8 {
        self.bn
    }

    /// 1 ブロックに入る情報部の最大長（FSC - 3）
    pub fn max_inf(&self) -> usize {
        self.fsc.saturating_sub(3).max(1)
    }

    fn timeout(&self, wtxm: u32) -> u16 {
        (fwt_01ms(self.fwi, wtxm) + 50).min(u16::MAX as u64) as u16
    }

    /// 1 ブロックを送って次のブロックを受ける。S(WTX) には応答して待つ。
    /// カード無応答なら R(NAK) を最大 2 回送る。
    fn xfer(&mut self, link: &mut dyn RfLink, tx: &[u8]) -> Result<Block> {
        let mut frame = tx.to_vec();
        let mut wtxm = 1u32;
        let mut retries = 0;
        loop {
            match link.exchange(&frame, self.timeout(wtxm)) {
                Ok(raw) => match parse_block(&raw)? {
                    Block::Wtx(b) => {
                        let m = (b & 0x3F) as u32;
                        if m == 0 || m > 59 {
                            return Err(Error::Protocol(format!("bad WTXM {m}")));
                        }
                        wtxm = m;
                        frame = vec![0xF2, b];
                        retries = 0;
                    }
                    other => return Ok(other),
                },
                Err(Error::NoResponse) | Err(Error::Rf(_)) => {
                    if retries >= MAX_RETRIES {
                        return Err(Error::NoResponse);
                    }
                    retries += 1;
                    wtxm = 1;
                    frame = vec![0xB2 | self.bn];
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// APDU を送り、応答を受け取る（送受信とも連鎖に対応）。
    pub fn transceive(&mut self, link: &mut dyn RfLink, apdu: &[u8]) -> Result<Vec<u8>> {
        if apdu.is_empty() {
            return Err(Error::InvalidInput("empty APDU".into()));
        }
        let chunks: Vec<&[u8]> = apdu.chunks(self.max_inf()).collect();
        let n = chunks.len();
        let mut first_rx = None;
        for (i, ch) in chunks.iter().enumerate() {
            let last = i + 1 == n;
            let mut tx = vec![0x02 | self.bn | if last { 0 } else { 0x10 }];
            tx.extend_from_slice(ch);
            let mut attempts = 0;
            loop {
                let rx = self.xfer(link, &tx)?;
                match rx {
                    Block::RAck(bn) if !last && bn == self.bn => {
                        self.bn ^= 1;
                        break;
                    }
                    i_blk @ Block::I { .. } if last => {
                        first_rx = Some(i_blk);
                        break;
                    }
                    Block::RAck(_) | Block::RNak(_) if attempts < MAX_RETRIES => {
                        attempts += 1; // 同じブロックを再送
                    }
                    other => return Err(Error::Protocol(format!("unexpected block while sending: {other:?}"))),
                }
            }
        }
        let rx = first_rx.ok_or_else(|| Error::Protocol("no response block".into()))?;
        self.receive(link, rx)
    }

    fn receive(&mut self, link: &mut dyn RfLink, mut rx: Block) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            match rx {
                Block::I { bn, chain, inf } => {
                    if bn != self.bn {
                        return Err(Error::Protocol("block number mismatch".into()));
                    }
                    self.bn ^= 1;
                    out.extend_from_slice(&inf);
                    if out.len() > MAX_RESPONSE {
                        return Err(Error::Protocol("response too long".into()));
                    }
                    if !chain {
                        return Ok(out);
                    }
                    rx = self.xfer(link, &[0xA2 | self.bn])?;
                }
                other => return Err(Error::Protocol(format!("unexpected block while receiving: {other:?}"))),
            }
        }
    }

    /// 在席確認: R(NAK) を現在のブロック番号で送り、R(ACK)（または I ブロックの再送）が返れば在席。
    /// ブロック番号は変えない。無応答は 1 回だけ再試行する。通信そのものの失敗は Err。
    pub fn probe(&mut self, link: &mut dyn RfLink) -> Result<bool> {
        let frame = [0xB2 | self.bn];
        for _ in 0..PROBE_ATTEMPTS {
            match link.exchange(&frame, PROBE_TIMEOUT) {
                Ok(raw) => {
                    return match parse_block(&raw) {
                        Ok(Block::RAck(_)) | Ok(Block::I { .. }) => Ok(true),
                        Ok(_) | Err(Error::Protocol(_)) => Ok(true), // 何かが応答した = 居る
                        Err(e) => Err(e),
                    };
                }
                Err(Error::NoResponse) | Err(Error::Rf(_)) => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
pub mod test_support {
    use super::*;
    use std::collections::VecDeque;

    /// 台本どおりに応答する RfLink。送信内容が台本と違えば Err。
    pub struct ScriptLink {
        pub script: VecDeque<(Vec<u8>, Result<Vec<u8>>)>,
        pub timeouts: Vec<u16>,
    }

    impl ScriptLink {
        pub fn new(steps: Vec<(Vec<u8>, Result<Vec<u8>>)>) -> Self {
            ScriptLink { script: steps.into(), timeouts: vec![] }
        }
    }

    impl RfLink for ScriptLink {
        fn exchange(&mut self, tx: &[u8], to: u16) -> Result<Vec<u8>> {
            self.timeouts.push(to);
            match self.script.pop_front() {
                Some((exp, rsp)) if exp == tx => rsp,
                Some((exp, _)) => Err(Error::Device(format!("script mismatch: expected {exp:02x?}, got {tx:02x?}"))),
                None => Err(Error::Device("script exhausted".into())),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::ScriptLink;
    use super::*;

    fn v(pcb: u8, inf: &[u8]) -> Vec<u8> {
        let mut x = vec![pcb];
        x.extend_from_slice(inf);
        x
    }

    #[test]
    fn single_block_roundtrip_toggles() {
        let mut d = IsoDep::new(256, 13);
        let mut l = ScriptLink::new(vec![
            (v(0x02, &[1, 2, 3]), Ok(v(0x02, &[0x90, 0x00]))),
            (v(0x03, &[4]), Ok(v(0x03, &[0x61, 0x00]))),
        ]);
        assert_eq!(d.transceive(&mut l, &[1, 2, 3]).unwrap(), vec![0x90, 0x00]);
        assert_eq!(d.block_number(), 1);
        assert_eq!(d.transceive(&mut l, &[4]).unwrap(), vec![0x61, 0x00]);
        assert_eq!(d.block_number(), 0);
        assert!(l.script.is_empty());
        // FWI=13 -> 24740 + 50 = 24790（観測値）
        assert_eq!(l.timeouts, vec![24790, 24790]);
    }

    #[test]
    fn send_chaining() {
        let apdu: Vec<u8> = (0..600u32).map(|i| i as u8).collect();
        let mut d = IsoDep::new(256, 13);
        assert_eq!(d.max_inf(), 253);
        let mut l = ScriptLink::new(vec![
            (v(0x12, &apdu[..253]), Ok(vec![0xA2])),
            (v(0x13, &apdu[253..506]), Ok(vec![0xA3])),
            (v(0x02, &apdu[506..]), Ok(v(0x02, &[0x90, 0x00]))),
        ]);
        assert_eq!(d.transceive(&mut l, &apdu).unwrap(), vec![0x90, 0x00]);
        assert!(l.script.is_empty());
        assert_eq!(d.block_number(), 1);
    }

    #[test]
    fn receive_chaining() {
        let a: Vec<u8> = (0..253u32).map(|i| i as u8).collect();
        let b: Vec<u8> = (0..253u32).map(|i| (i * 3) as u8).collect();
        let mut d = IsoDep::new(256, 13);
        let mut l = ScriptLink::new(vec![
            (v(0x02, &[0xAA]), Ok(v(0x12, &a))),
            (vec![0xA3], Ok(v(0x13, &b))),
            (vec![0xA2], Ok(v(0x02, &[0x90, 0x00]))),
        ]);
        let r = d.transceive(&mut l, &[0xAA]).unwrap();
        let mut want = a.clone();
        want.extend(&b);
        want.extend([0x90, 0x00]);
        assert_eq!(r, want);
        assert_eq!(d.block_number(), 1);
    }

    #[test]
    fn wtx_extends_timeout() {
        let mut d = IsoDep::new(256, 8);
        let mut l = ScriptLink::new(vec![
            (v(0x02, &[1]), Ok(vec![0xF2, 0x03])),
            (vec![0xF2, 0x03], Ok(v(0x02, &[0x90, 0x00]))),
        ]);
        assert_eq!(d.transceive(&mut l, &[1]).unwrap(), vec![0x90, 0x00]);
        let base = l.timeouts[0] as u64;
        assert_eq!(base, fwt_01ms(8, 1) + 50);
        assert_eq!(l.timeouts[1] as u64, fwt_01ms(8, 3) + 50);
        assert_eq!(d.block_number(), 1);
    }

    #[test]
    fn wtx_zero_or_huge_is_error() {
        for w in [0u8, 60, 0x3F + 0x40] {
            let mut d = IsoDep::new(256, 8);
            let mut l = ScriptLink::new(vec![(v(0x02, &[1]), Ok(vec![0xF2, w]))]);
            let r = d.transceive(&mut l, &[1]);
            if w & 0x3F == 0 || w & 0x3F > 59 {
                assert!(r.is_err(), "w={w:#x}");
            }
        }
    }

    #[test]
    fn timeout_sends_nak_then_recovers() {
        let mut d = IsoDep::new(256, 13);
        let mut l = ScriptLink::new(vec![
            (v(0x02, &[1]), Err(Error::NoResponse)),
            (vec![0xB2], Ok(v(0x02, &[0x90, 0x00]))), // カードが応答を再送
        ]);
        assert_eq!(d.transceive(&mut l, &[1]).unwrap(), vec![0x90, 0x00]);
    }

    #[test]
    fn timeout_three_times_fails() {
        let mut d = IsoDep::new(256, 13);
        let mut l = ScriptLink::new(vec![
            (v(0x02, &[1]), Err(Error::NoResponse)),
            (vec![0xB2], Err(Error::NoResponse)),
            (vec![0xB2], Err(Error::NoResponse)),
        ]);
        assert_eq!(d.transceive(&mut l, &[1]), Err(Error::NoResponse));
    }

    #[test]
    fn probe_nak_ack() {
        let mut d = IsoDep::new(256, 13);
        let mut l = ScriptLink::new(vec![(vec![0xB2], Ok(vec![0xA2]))]);
        assert!(d.probe(&mut l).unwrap());
        assert_eq!(d.block_number(), 0, "probe must not change block number");
        // 1 往復後は番号 1 で送る
        let mut l = ScriptLink::new(vec![(v(0x02, &[1]), Ok(v(0x02, &[0x90, 0x00]))), (vec![0xB3], Ok(vec![0xA3]))]);
        d.transceive(&mut l, &[1]).unwrap();
        assert!(d.probe(&mut l).unwrap());
        assert!(l.script.is_empty());
    }

    #[test]
    fn probe_retries_once_then_absent() {
        let mut d = IsoDep::new(256, 13);
        let mut l = ScriptLink::new(vec![(vec![0xB2], Err(Error::NoResponse)), (vec![0xB2], Ok(vec![0xA2]))]);
        assert!(d.probe(&mut l).unwrap());
        let mut l = ScriptLink::new(vec![(vec![0xB2], Err(Error::NoResponse)), (vec![0xB2], Err(Error::NoResponse))]);
        assert!(!d.probe(&mut l).unwrap());
        // USB 層の失敗は Err
        let mut l = ScriptLink::new(vec![(vec![0xB2], Err(Error::Usb("x".into())))]);
        assert!(d.probe(&mut l).is_err());
    }

    #[test]
    fn block_number_mismatch_is_error() {
        let mut d = IsoDep::new(256, 13);
        let mut l = ScriptLink::new(vec![(v(0x02, &[1]), Ok(v(0x03, &[0x90, 0x00])))]);
        assert!(d.transceive(&mut l, &[1]).is_err());
    }

    #[test]
    fn block_parse() {
        assert_eq!(parse_block(&[0xA2]).unwrap(), Block::RAck(0));
        assert_eq!(parse_block(&[0xB3]).unwrap(), Block::RNak(1));
        assert_eq!(parse_block(&[0xF2, 5]).unwrap(), Block::Wtx(5));
        assert_eq!(parse_block(&[0xC2]).unwrap(), Block::Deselect);
        assert!(parse_block(&[0x0A, 1]).is_err()); // CID 付きは未対応
        assert!(parse_block(&[0x06, 1]).is_err()); // NAD 付きは未対応
        assert!(parse_block(&[]).is_err());
    }
}
