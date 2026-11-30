//! Type B（ISO/IEC 14443-3）の REQB / ATQB / ATTRIB と、PC/SC の ATR 生成。

use crate::error::{Error, Result};

/// REQB: APf(05) AFI(00) PARAM(10 = 拡張 ATQB を許可、N=1)
pub const REQB: [u8; 3] = [0x05, 0x00, 0x10];

/// ATQB（先頭 0x50、PUPI 4、アプリデータ 4、プロトコル情報 3、省略可の拡張 1 バイト）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Atqb {
    pub pupi: [u8; 4],
    pub app_data: [u8; 4],
    pub proto_info: [u8; 3],
    /// 拡張 ATQB の 13 バイト目（上位 4bit が SFGI）。無ければ None
    pub ext: Option<u8>,
}

impl Atqb {
    pub fn parse(raw: &[u8]) -> Result<Atqb> {
        if (raw.len() != 12 && raw.len() != 13) || raw[0] != 0x50 {
            return Err(Error::Protocol(format!("bad ATQB (len {})", raw.len())));
        }
        let mut a = Atqb { pupi: [0; 4], app_data: [0; 4], proto_info: [0; 3], ext: raw.get(12).copied() };
        a.pupi.copy_from_slice(&raw[1..5]);
        a.app_data.copy_from_slice(&raw[5..9]);
        a.proto_info.copy_from_slice(&raw[9..12]);
        Ok(a)
    }

    /// カードが受け取れる最大フレーム長（プロトコル情報 2 バイト目の上位 4bit）
    pub fn fsc(&self) -> usize {
        const TABLE: [usize; 9] = [16, 24, 32, 40, 48, 64, 96, 128, 256];
        TABLE.get((self.proto_info[1] >> 4) as usize).copied().unwrap_or(256)
    }

    /// FWI（プロトコル情報 3 バイト目の上位 4bit）。15 は予約なので既定の 4
    pub fn fwi(&self) -> u8 {
        match self.proto_info[2] >> 4 {
            15 => 4,
            n => n,
        }
    }

    /// SFGI（拡張 ATQB がある場合のみ。15 は予約なので 0 扱い）
    pub fn sfgi(&self) -> u8 {
        match self.ext.map(|b| b >> 4) {
            Some(15) | None => 0,
            Some(n) => n,
        }
    }

    pub fn cid_supported(&self) -> bool {
        self.proto_info[2] & 0x01 != 0
    }

    /// ISO/IEC 14443-4 準拠か（プロトコル情報 2 バイト目の下位 4bit の bit0）
    pub fn iso_dep(&self) -> bool {
        self.proto_info[1] & 0x01 != 0
    }
}

/// ATTRIB: 1D PUPI(4) Param1(00) Param2(08 = 106kbps・FSD 256) Param3(01) Param4(CID 00)
pub fn attrib_frame(a: &Atqb) -> Vec<u8> {
    let mut v = vec![0x1D];
    v.extend_from_slice(&a.pupi);
    v.extend_from_slice(&[0x00, 0x08, 0x01, 0x00]);
    v
}

/// ATTRIB 応答（MBLI<<4 | CID）から MBLI を取り出す。CID が 0 以外なら不正。
pub fn parse_attrib_response(raw: &[u8]) -> Result<u8> {
    match raw.first() {
        Some(b) if b & 0x0F == 0 => Ok(b >> 4),
        Some(_) => Err(Error::Protocol("ATTRIB response: unexpected CID".into())),
        None => Err(Error::Protocol("ATTRIB response empty".into())),
    }
}

/// PC/SC Part 3 の非接触 Type B の ATR:
/// `3B 88 80 01 <アプリデータ 4> <プロトコル情報 3> <MBLI<<4> <TCK>`
pub fn atr(a: &Atqb, mbli: u8) -> Vec<u8> {
    let mut v = vec![0x3B, 0x88, 0x80, 0x01];
    v.extend_from_slice(&a.app_data);
    v.extend_from_slice(&a.proto_info);
    v.push(mbli << 4);
    let tck = v[1..].iter().fold(0u8, |x, b| x ^ b);
    v.push(tck);
    v
}

/// FWT/SFGT の基本単位 302µs に 2^n を掛けた時間を 0.1ms 単位で（切り上げ）。
pub fn fwt_01ms(n: u8, mult: u32) -> u64 {
    let us = 302u64 * (1u64 << n.min(14)) * mult as u64;
    us.div_ceil(100)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ATQB: [u8; 13] = [0x50, 0x11, 0x22, 0x33, 0x44, 0x00, 0x4B, 0x51, 0xFF, 0xB3, 0x81, 0xD1, 0x00];

    #[test]
    fn atqb_fields() {
        let a = Atqb::parse(&ATQB).unwrap();
        assert_eq!(a.pupi, [0x11, 0x22, 0x33, 0x44]);
        assert_eq!(a.app_data, [0x00, 0x4B, 0x51, 0xFF]);
        assert_eq!(a.fsc(), 256);
        assert_eq!(a.fwi(), 13);
        assert_eq!(a.sfgi(), 0);
        assert!(a.iso_dep() && a.cid_supported());
        assert!(Atqb::parse(&ATQB[..11]).is_err());
        let mut bad = ATQB;
        bad[0] = 0x51;
        assert!(Atqb::parse(&bad).is_err());
        assert!(Atqb::parse(&ATQB[..12]).unwrap().ext.is_none());
    }

    #[test]
    fn atr_matches_expected() {
        let a = Atqb::parse(&ATQB).unwrap();
        assert_eq!(atr(&a, 0), vec![0x3B, 0x88, 0x80, 0x01, 0x00, 0x4B, 0x51, 0xFF, 0xB3, 0x81, 0xD1, 0x00, 0x0F]);
    }

    #[test]
    fn attrib_and_timeouts() {
        let a = Atqb::parse(&ATQB).unwrap();
        assert_eq!(attrib_frame(&a), vec![0x1D, 0x11, 0x22, 0x33, 0x44, 0x00, 0x08, 0x01, 0x00]);
        // FWI=13 -> 約 2.474s = 24740 (0.1ms)。観測では +50 の 24790 を指定している
        assert_eq!(fwt_01ms(13, 1), 24740);
        assert_eq!(parse_attrib_response(&[0x00]).unwrap(), 0);
        assert_eq!(parse_attrib_response(&[0x30]).unwrap(), 3);
        assert!(parse_attrib_response(&[0x01]).is_err());
    }

    #[test]
    fn fsc_table() {
        let mut a = Atqb::parse(&ATQB).unwrap();
        for (code, fsc) in [(0u8, 16usize), (5, 64), (7, 128), (8, 256), (12, 256)] {
            a.proto_info[1] = code << 4;
            assert_eq!(a.fsc(), fsc);
        }
    }
}
