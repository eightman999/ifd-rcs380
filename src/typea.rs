//! Type A（ISO/IEC 14443-3）の REQA / 衝突防止 / SELECT / RATS と ATS の解析、PC/SC の ATR 生成。
//! 根拠: docs/protocol-notes.md 9 章と ISO/IEC 14443-3/-4。

use crate::error::{Error, Result};

/// REQA（7bit の短いフレーム。bit 数は機器の設定で指定する）
pub const REQA: [u8; 1] = [0x26];
/// RATS: E0、パラメータ 80（FSDI=8 -> 256 バイト、CID=0）
pub const RATS: [u8; 2] = [0xE0, 0x80];
/// カスケードタグ
pub const CASCADE_TAG: u8 = 0x88;
/// SAK bit6: ISO/IEC 14443-4 対応
pub const SAK_ISO_DEP: u8 = 0x20;
/// SAK bit3: UID が未完（次のカスケードレベルへ）
pub const SAK_CASCADE: u8 = 0x04;
/// カスケードレベルごとの選択コード（CL1, CL2, CL3）
pub const SEL_CODES: [u8; 3] = [0x93, 0x95, 0x97];

/// 衝突防止（NVB=20: UID を全部返させる）
pub fn anticoll_frame(level: usize) -> [u8; 2] {
    [SEL_CODES[level], 0x20]
}

/// SELECT（NVB=70）。`uid_bcc` は衝突防止の応答 5 バイト（UID 4 + BCC）。
pub fn select_frame(level: usize, uid_bcc: &[u8; 5]) -> Vec<u8> {
    let mut v = vec![SEL_CODES[level], 0x70];
    v.extend_from_slice(uid_bcc);
    v
}

/// 衝突防止の応答（UID 4 + BCC）を検査して取り出す。
pub fn parse_anticoll(raw: &[u8]) -> Result<[u8; 5]> {
    if raw.len() != 5 {
        return Err(Error::Protocol(format!("bad anticollision response (len {})", raw.len())));
    }
    if raw[..4].iter().fold(0u8, |x, b| x ^ b) != raw[4] {
        return Err(Error::Protocol("anticollision BCC mismatch".into()));
    }
    let mut a = [0u8; 5];
    a.copy_from_slice(raw);
    Ok(a)
}

/// ATS（TL T0 [TA1] [TB1] [TC1] 履歴バイト）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ats {
    pub fsci: u8,
    pub ta1: Option<u8>,
    pub tb1: Option<u8>,
    pub tc1: Option<u8>,
    pub historical: Vec<u8>,
}

impl Ats {
    pub fn parse(raw: &[u8]) -> Result<Ats> {
        let tl = *raw.first().ok_or_else(|| Error::Protocol("empty ATS".into()))? as usize;
        if tl == 0 || tl > raw.len() {
            return Err(Error::Protocol(format!("bad ATS length (TL {tl}, got {})", raw.len())));
        }
        let ats = &raw[..tl];
        if tl == 1 {
            // T0 が無い: 既定値（FSCI=2）。履歴バイトも無し
            return Ok(Ats { fsci: 2, ta1: None, tb1: None, tc1: None, historical: vec![] });
        }
        let t0 = ats[1];
        let mut i = 2;
        let mut take = |present: bool| -> Result<Option<u8>> {
            if !present {
                return Ok(None);
            }
            let b = *ats.get(i).ok_or_else(|| Error::Protocol("ATS truncated".into()))?;
            i += 1;
            Ok(Some(b))
        };
        let ta1 = take(t0 & 0x10 != 0)?;
        let tb1 = take(t0 & 0x20 != 0)?;
        let tc1 = take(t0 & 0x40 != 0)?;
        Ok(Ats { fsci: t0 & 0x0F, ta1, tb1, tc1, historical: ats[i..].to_vec() })
    }

    /// カードが受け取れる最大フレーム長。FSCI 9〜15 は予約なので 256（FSD の上限）扱い
    pub fn fsc(&self) -> usize {
        const TABLE: [usize; 9] = [16, 24, 32, 40, 48, 64, 96, 128, 256];
        TABLE.get(self.fsci as usize).copied().unwrap_or(256)
    }

    /// FWI（TB1 の上位 4bit）。TB1 が無ければ既定の 4、15 は予約なので 4
    pub fn fwi(&self) -> u8 {
        match self.tb1.map(|b| b >> 4) {
            None | Some(15) => 4,
            Some(n) => n,
        }
    }

    /// SFGI（TB1 の下位 4bit）。TB1 が無ければ 0、15 は予約なので 0
    pub fn sfgi(&self) -> u8 {
        match self.tb1.map(|b| b & 0x0F) {
            None | Some(15) => 0,
            Some(n) => n,
        }
    }
}

/// PC/SC Part 3 の非接触 Type A の ATR:
/// `3B <0x80|履歴バイト数> 80 01 <履歴バイト> <TCK>`。履歴バイトは 15 バイトまで（超えたら先頭 15）。
pub fn atr(historical: &[u8]) -> Vec<u8> {
    let h = &historical[..historical.len().min(15)];
    let mut v = vec![0x3B, 0x80 | h.len() as u8, 0x80, 0x01];
    v.extend_from_slice(h);
    let tck = v[1..].iter().fold(0u8, |x, b| x ^ b);
    v.push(tck);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    const ATS_OBS: [u8; 16] = [0x10, 0x78, 0x80, 0x70, 0x02, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

    #[test]
    fn ats_observed() {
        let a = Ats::parse(&ATS_OBS).unwrap();
        assert_eq!((a.fsc(), a.fwi(), a.sfgi()), (256, 7, 0));
        assert_eq!((a.ta1, a.tb1, a.tc1), (Some(0x80), Some(0x70), Some(0x02)));
        assert_eq!(a.historical, (1..=11).collect::<Vec<u8>>());
        let r = atr(&a.historical);
        assert_eq!(r, vec![0x3B, 0x8B, 0x80, 0x01, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 0x0A]);
    }

    #[test]
    fn ats_ta_tb_tc_combinations() {
        // (T0 の有無ビット, 続くバイト) の全 8 通り。FSCI=5 (64)
        for mask in 0u8..8 {
            let mut v = vec![0, 0x05 | (mask << 4)];
            let (mut ta, mut tb, mut tc) = (None, None, None);
            if mask & 1 != 0 {
                v.push(0x11);
                ta = Some(0x11);
            }
            if mask & 2 != 0 {
                v.push(0x93); // FWI=9 SFGI=3
                tb = Some(0x93);
            }
            if mask & 4 != 0 {
                v.push(0x03);
                tc = Some(0x03);
            }
            v.extend_from_slice(&[0xAA, 0xBB]);
            v[0] = v.len() as u8;
            let a = Ats::parse(&v).unwrap();
            assert_eq!((a.ta1, a.tb1, a.tc1), (ta, tb, tc), "mask {mask}");
            assert_eq!(a.fsc(), 64);
            assert_eq!(a.historical, vec![0xAA, 0xBB], "mask {mask}");
            if mask & 2 != 0 {
                assert_eq!((a.fwi(), a.sfgi()), (9, 3));
            } else {
                assert_eq!((a.fwi(), a.sfgi()), (4, 0)); // TB1 無しは既定
            }
        }
    }

    #[test]
    fn ats_edge_cases() {
        // T0 無し
        let a = Ats::parse(&[0x01]).unwrap();
        assert_eq!((a.fsc(), a.fwi(), a.sfgi(), a.historical.len()), (32, 4, 0, 0));
        // 履歴バイト無し
        let a = Ats::parse(&[0x02, 0x08]).unwrap();
        assert_eq!((a.fsc(), a.historical.len()), (256, 0));
        // 予約値: FSCI 15 は 256、FWI/SFGI 15 は既定
        let a = Ats::parse(&[0x03, 0x2F, 0xFF]).unwrap();
        assert_eq!((a.fsc(), a.fwi(), a.sfgi()), (256, 4, 0));
        // TL がデータより長い / 0 / 項目が TL を越える
        assert!(Ats::parse(&[0x05, 0x00]).is_err());
        assert!(Ats::parse(&[0x00]).is_err());
        assert!(Ats::parse(&[]).is_err());
        assert!(Ats::parse(&[0x02, 0x70]).is_err());
        // TL より後ろの余剰バイトは無視
        let a = Ats::parse(&[0x02, 0x00, 0xEE, 0xEE]).unwrap();
        assert!(a.historical.is_empty());
    }

    #[test]
    fn atr_lengths() {
        assert_eq!(atr(&[]), vec![0x3B, 0x80, 0x80, 0x01, 0x01]);
        let long: Vec<u8> = (0..20).collect();
        let r = atr(&long);
        assert_eq!(r[1], 0x8F);
        assert_eq!(r.len(), 4 + 15 + 1);
    }

    #[test]
    fn anticoll_checks() {
        assert_eq!(parse_anticoll(&[0x11, 0x22, 0x33, 0x44, 0x44]).unwrap(), [0x11, 0x22, 0x33, 0x44, 0x44]);
        assert!(parse_anticoll(&[0x11, 0x22, 0x33, 0x44, 0x45]).is_err());
        assert!(parse_anticoll(&[0x11, 0x22, 0x33, 0x44]).is_err());
        assert_eq!(anticoll_frame(1), [0x95, 0x20]);
        assert_eq!(select_frame(2, &[1, 2, 3, 4, 4]), vec![0x97, 0x70, 1, 2, 3, 4, 4]);
    }
}
