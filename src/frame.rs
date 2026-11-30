//! USB 上のフレームの組み立てと検査（docs/protocol-notes.md 2 章）。
//!
//! 通常フレーム: `00 00 FF FF FF LEN_L LEN_H LCS DATA[LEN] DCS 00`
//! ACK フレーム : `00 00 FF 00 FF 00`

use crate::error::{Error, Result};

pub const ACK: [u8; 6] = [0x00, 0x00, 0xFF, 0x00, 0xFF, 0x00];
const PREAMBLE: [u8; 5] = [0x00, 0x00, 0xFF, 0xFF, 0xFF];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Ack,
    Data(Vec<u8>),
}

/// DATA から通常フレームを組み立てる。
pub fn build(data: &[u8]) -> Vec<u8> {
    let len = data.len() as u16;
    let (l0, l1) = ((len & 0xFF) as u8, (len >> 8) as u8);
    let lcs = 0u8.wrapping_sub(l0.wrapping_add(l1));
    let dcs = 0u8.wrapping_sub(data.iter().fold(0u8, |a, b| a.wrapping_add(*b)));
    let mut v = Vec::with_capacity(data.len() + 10);
    v.extend_from_slice(&PREAMBLE);
    v.extend_from_slice(&[l0, l1, lcs]);
    v.extend_from_slice(data);
    v.push(dcs);
    v.push(0x00);
    v
}

/// 受信した 1 転送分のバイト列を検査して解釈する。
pub fn parse(raw: &[u8]) -> Result<Frame> {
    if raw == ACK {
        return Ok(Frame::Ack);
    }
    if raw.len() < 10 {
        return Err(Error::Frame(format!("too short ({} bytes)", raw.len())));
    }
    if raw[..5] != PREAMBLE {
        return Err(Error::Frame("bad preamble".into()));
    }
    let (l0, l1, lcs) = (raw[5], raw[6], raw[7]);
    if l0.wrapping_add(l1).wrapping_add(lcs) != 0 {
        return Err(Error::Frame("bad LCS".into()));
    }
    let len = l0 as usize | ((l1 as usize) << 8);
    if raw.len() != 8 + len + 2 {
        return Err(Error::Frame(format!("length mismatch (len field {len}, got {} bytes)", raw.len())));
    }
    let data = &raw[8..8 + len];
    let dcs = raw[8 + len];
    if data.iter().fold(dcs, |a, b| a.wrapping_add(*b)) != 0 {
        return Err(Error::Frame("bad DCS".into()));
    }
    if raw[8 + len + 1] != 0x00 {
        return Err(Error::Frame("bad postamble".into()));
    }
    Ok(Frame::Data(data.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_matches_recorded() {
        // 記録: D6 2A 01
        assert_eq!(build(&[0xD6, 0x2A, 0x01]), vec![0, 0, 0xFF, 0xFF, 0xFF, 3, 0, 0xFD, 0xD6, 0x2A, 0x01, 0xFF, 0]);
        // 記録: D6 20
        assert_eq!(build(&[0xD6, 0x20]), vec![0, 0, 0xFF, 0xFF, 0xFF, 2, 0, 0xFE, 0xD6, 0x20, 0x0A, 0]);
    }

    #[test]
    fn parse_roundtrip_and_ack() {
        assert_eq!(parse(&ACK).unwrap(), Frame::Ack);
        for n in [0usize, 1, 2, 255, 256, 300] {
            let d: Vec<u8> = (0..n).map(|i| (i * 7 + 3) as u8).collect();
            assert_eq!(parse(&build(&d)).unwrap(), Frame::Data(d));
        }
    }

    #[test]
    fn parse_rejects_corruption() {
        let good = build(&[0xD7, 0x2B, 0x00]);
        for i in 0..good.len() {
            let mut bad = good.clone();
            bad[i] ^= 0x5A;
            assert!(parse(&bad).is_err(), "byte {i} corruption accepted");
        }
        assert!(parse(&good[..good.len() - 1]).is_err());
        let mut longer = good.clone();
        longer.push(0);
        assert!(parse(&longer).is_err());
        assert!(parse(&[]).is_err());
    }
}
