//! FeliCa（JIS X 6319-4）の Polling と Read Without Encryption、PC/SC の疑似 APDU。
//! 根拠: docs/protocol-notes.md 10 章。書き込み系のコマンドは一切送らない。

use crate::error::{Error, Result};
use crate::isodep::RfLink;

/// PC/SC Part 3 の FeliCa の ATR（固定）
pub const ATR: [u8; 20] =
    [0x3B, 0x8F, 0x80, 0x01, 0x80, 0x4F, 0x0C, 0xA0, 0x00, 0x00, 0x03, 0x06, 0x11, 0x00, 0x3B, 0x00, 0x00, 0x00, 0x00, 0x42];

/// Polling: 長さ 06、コマンド 00、システムコード FFFF、要求コード 01、タイムスロット 00
pub const POLLING: [u8; 6] = [0x06, 0x00, 0xFF, 0xFF, 0x01, 0x00];
/// Polling のタイムアウト（0.1ms 単位 = 11ms）
pub const POLL_TIMEOUT: u16 = 110;
/// Read Without Encryption のタイムアウト（0.1ms 単位 = 0.2 秒。観測は 80〜150、余裕を持たせる）
pub const READ_TIMEOUT: u16 = 2000;

const CMD_POLLING_RES: u8 = 0x01;
const CMD_READ: u8 = 0x06;
const CMD_READ_RES: u8 = 0x07;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Polled {
    pub idm: [u8; 8],
    pub pmm: [u8; 8],
    pub system_code: [u8; 2],
}

/// Polling 応答: `14 01 <IDm 8> <PMm 8> <システムコード 2>`
pub fn parse_polling(raw: &[u8]) -> Result<Polled> {
    if raw.len() != 20 || raw[0] != 20 || raw[1] != CMD_POLLING_RES {
        return Err(Error::Protocol(format!("bad Polling response (len {})", raw.len())));
    }
    let mut p = Polled { idm: [0; 8], pmm: [0; 8], system_code: [0; 2] };
    p.idm.copy_from_slice(&raw[2..10]);
    p.pmm.copy_from_slice(&raw[10..18]);
    p.system_code.copy_from_slice(&raw[18..20]);
    Ok(p)
}

/// Read Without Encryption（サービス 1 つ・ブロック 1 つ）の送信フレーム。
/// ブロックリスト要素は、256 未満なら 2 バイト形式 `80 <n>`、以上なら 3 バイト形式 `00 <下位> <上位>`。
pub fn read_frame(idm: &[u8; 8], service: [u8; 2], block: u16) -> Vec<u8> {
    let mut v = vec![0, CMD_READ];
    v.extend_from_slice(idm);
    v.extend_from_slice(&[0x01, service[0], service[1], 0x01]);
    if block < 256 {
        v.extend_from_slice(&[0x80, block as u8]);
    } else {
        v.extend_from_slice(&[0x00, block as u8, (block >> 8) as u8]);
    }
    v[0] = v.len() as u8;
    v
}

/// 読み出し応答の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadResult {
    Data([u8; 16]),
    /// カードがエラーを返した（SF1 != 0）、または形式が不正
    CardError,
}

/// 読み出し応答: 成功 `1D 07 <IDm 8> 00 00 01 <16>`、失敗 `0C 07 <IDm 8> <SF1≠00> <SF2>`
pub fn parse_read(raw: &[u8], idm: &[u8; 8]) -> ReadResult {
    if raw.len() < 12 || raw[0] as usize != raw.len() || raw[1] != CMD_READ_RES || raw[2..10] != idm[..] {
        return ReadResult::CardError;
    }
    if raw[10] != 0x00 {
        return ReadResult::CardError;
    }
    // 成功: SF1=00 SF2=00 ブロック数=1 データ 16
    if raw.len() == 29 && raw[11] == 0x00 && raw[12] == 0x01 {
        let mut d = [0u8; 16];
        d.copy_from_slice(&raw[13..29]);
        return ReadResult::Data(d);
    }
    ReadResult::CardError
}

/// 検出した FeliCa カードの状態と、疑似 APDU の処理。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FelicaCard {
    pub polled: Polled,
    /// `FF A4` で選んだサービスコード（下位, 上位）
    pub service: Option<[u8; 2]>,
}

const SW_OK: [u8; 2] = [0x90, 0x00];

fn with_sw(mut data: Vec<u8>, sw: [u8; 2]) -> Vec<u8> {
    data.extend_from_slice(&sw);
    data
}

impl FelicaCard {
    pub fn new(polled: Polled) -> Self {
        FelicaCard { polled, service: None }
    }

    /// 疑似 APDU（CLA=FF）を処理する。`link` はカードへの RF 送受信。
    /// 通信そのものの失敗（RF 無応答を含む）は Err で返す（呼び出し側が在席を確かめる）。
    pub fn pseudo_apdu(&mut self, link: &mut dyn RfLink, apdu: &[u8]) -> Result<Vec<u8>> {
        const UNSUPPORTED: [u8; 2] = [0x6A, 0x81];
        if apdu.len() < 4 || apdu[0] != 0xFF {
            return Ok(UNSUPPORTED.to_vec());
        }
        match (apdu[1], apdu.len()) {
            // GET DATA: IDm / PMm
            (0xCA, 5) if apdu[3] == 0x00 && apdu[4] == 0x00 && apdu[2] <= 0x01 => {
                let d = if apdu[2] == 0x00 { self.polled.idm } else { self.polled.pmm };
                Ok(with_sw(d.to_vec(), SW_OK))
            }
            // サービス選択
            (0xA4, 7) if apdu[2] == 0x00 && apdu[3] == 0x01 && apdu[4] == 0x02 => {
                self.service = Some([apdu[5], apdu[6]]);
                Ok(SW_OK.to_vec())
            }
            // 1 ブロック読み出し。Le は 00 か 10
            (0xB0, n) => {
                if n != 5 || !matches!(apdu[4], 0x00 | 0x10) {
                    return Ok(vec![0x67, 0x00]);
                }
                let Some(service) = self.service else { return Ok(vec![0x69, 0x85]) };
                let block = (apdu[2] as u16) << 8 | apdu[3] as u16;
                let rsp = link.exchange(&read_frame(&self.polled.idm, service, block), READ_TIMEOUT)?;
                Ok(match parse_read(&rsp, &self.polled.idm) {
                    ReadResult::Data(d) => with_sw(d.to_vec(), SW_OK),
                    ReadResult::CardError => vec![0x6A, 0x82],
                })
            }
            _ => Ok(UNSUPPORTED.to_vec()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::isodep::test_support::ScriptLink;

    const IDM: [u8; 8] = [0x01, 0x2E, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66];
    const PMM: [u8; 8] = [0x05, 0x31, 0x43, 0x45, 0x46, 0x82, 0xB7, 0xFF];

    fn card() -> FelicaCard {
        FelicaCard::new(Polled { idm: IDM, pmm: PMM, system_code: [0x00, 0x03] })
    }

    fn ok_rsp(data: [u8; 16]) -> Vec<u8> {
        let mut v = vec![0x1D, 0x07];
        v.extend_from_slice(&IDM);
        v.extend_from_slice(&[0, 0, 1]);
        v.extend_from_slice(&data);
        v
    }

    #[test]
    fn atr_tck() {
        assert_eq!(ATR[1..19].iter().fold(0u8, |x, b| x ^ b), ATR[19]);
        assert_eq!(0x0F, ATR[1] & 0x0F);
    }

    #[test]
    fn frames() {
        let f = read_frame(&IDM, [0x0F, 0x09], 0);
        assert_eq!(f[..2], [0x10, 0x06]);
        assert_eq!(f[10..], [0x01, 0x0F, 0x09, 0x01, 0x80, 0x00]);
        let f = read_frame(&IDM, [0x0F, 0x09], 0x0163);
        assert_eq!(f[0] as usize, f.len());
        assert_eq!(f[0], 0x11);
        assert_eq!(f[14..], [0x00, 0x63, 0x01]);
    }

    #[test]
    fn polling_parse() {
        let mut raw = vec![0x14, 0x01];
        raw.extend_from_slice(&IDM);
        raw.extend_from_slice(&PMM);
        raw.extend_from_slice(&[0x00, 0x03]);
        let p = parse_polling(&raw).unwrap();
        assert_eq!((p.idm, p.pmm, p.system_code), (IDM, PMM, [0, 3]));
        assert!(parse_polling(&raw[..19]).is_err());
        raw[1] = 0x07;
        assert!(parse_polling(&raw).is_err());
    }

    #[test]
    fn read_parse() {
        let d: [u8; 16] = std::array::from_fn(|i| i as u8);
        assert_eq!(parse_read(&ok_rsp(d), &IDM), ReadResult::Data(d));
        // 他カードの IDm
        let mut other = IDM;
        other[7] ^= 1;
        assert_eq!(parse_read(&ok_rsp(d), &other), ReadResult::CardError);
        // SF1 != 0
        let mut e = vec![0x0C, 0x07];
        e.extend_from_slice(&IDM);
        e.extend_from_slice(&[0x01, 0xA8]);
        assert_eq!(parse_read(&e, &IDM), ReadResult::CardError);
        // 長さ不一致・短すぎる
        let mut bad = ok_rsp(d);
        bad[0] = 0x1C;
        assert_eq!(parse_read(&bad, &IDM), ReadResult::CardError);
        assert_eq!(parse_read(&[], &IDM), ReadResult::CardError);
    }

    #[test]
    fn pseudo_branches() {
        let mut c = card();
        // 通信が起きないこと（台本が空）を確かめる分岐
        let mut none = ScriptLink::new(vec![]);
        let mut idm_rsp = IDM.to_vec();
        idm_rsp.extend_from_slice(&[0x90, 0x00]);
        assert_eq!(c.pseudo_apdu(&mut none, &[0xFF, 0xCA, 0x00, 0x00, 0x00]).unwrap(), idm_rsp);
        let mut pmm_rsp = PMM.to_vec();
        pmm_rsp.extend_from_slice(&[0x90, 0x00]);
        assert_eq!(c.pseudo_apdu(&mut none, &[0xFF, 0xCA, 0x01, 0x00, 0x00]).unwrap(), pmm_rsp);
        // 未対応: 他の P1、FF D6（書き込み）、他の INS、CLA が FF でない
        for a in [
            &[0xFF, 0xCA, 0x02, 0x00, 0x00][..],
            &[0xFF, 0xD6, 0x00, 0x00, 0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            &[0xFF, 0x00, 0x48, 0x00, 0x00],
            &[0x00, 0xA4, 0x04, 0x00, 0x00],
            &[0xFF, 0xA4, 0x00, 0x01, 0x03, 1, 2, 3], // Lc 違い
            &[0xFF, 0xA4, 0x00, 0x00, 0x02, 1, 2],    // P2 違い
            &[0xFF],
        ] {
            assert_eq!(c.pseudo_apdu(&mut none, a).unwrap(), vec![0x6A, 0x81], "{a:02x?}");
        }
        // サービス未選択
        assert_eq!(c.pseudo_apdu(&mut none, &[0xFF, 0xB0, 0x00, 0x00, 0x10]).unwrap(), vec![0x69, 0x85]);
        // Le 不正
        assert_eq!(c.pseudo_apdu(&mut none, &[0xFF, 0xB0, 0x00, 0x00, 0x20]).unwrap(), vec![0x67, 0x00]);
        assert_eq!(c.pseudo_apdu(&mut none, &[0xFF, 0xB0, 0x00, 0x00]).unwrap(), vec![0x67, 0x00]);
        // サービス選択
        assert_eq!(c.pseudo_apdu(&mut none, &[0xFF, 0xA4, 0x00, 0x01, 0x02, 0x0F, 0x09]).unwrap(), vec![0x90, 0x00]);
        assert_eq!(c.service, Some([0x0F, 0x09]));
        assert!(none.timeouts.is_empty(), "no RF traffic for these");
    }

    #[test]
    fn pseudo_read_success_error_and_timeout() {
        let mut c = card();
        c.service = Some([0x0F, 0x09]);
        let d: [u8; 16] = std::array::from_fn(|i| 0xA0 + i as u8);
        let mut err = vec![0x0C, 0x07];
        err.extend_from_slice(&IDM);
        err.extend_from_slice(&[0x01, 0xA8]);
        let mut link = ScriptLink::new(vec![
            (read_frame(&IDM, [0x0F, 0x09], 0), Ok(ok_rsp(d))),
            (read_frame(&IDM, [0x0F, 0x09], 0x63), Ok(err)),
            (read_frame(&IDM, [0x0F, 0x09], 0x0102), Err(Error::NoResponse)),
            (read_frame(&IDM, [0x0F, 0x09], 1), Ok(ok_rsp(d))),
        ]);
        let mut want = d.to_vec();
        want.extend_from_slice(&[0x90, 0x00]);
        assert_eq!(c.pseudo_apdu(&mut link, &[0xFF, 0xB0, 0x00, 0x00, 0x10]).unwrap(), want);
        assert_eq!(c.pseudo_apdu(&mut link, &[0xFF, 0xB0, 0x00, 0x63, 0x00]).unwrap(), vec![0x6A, 0x82]);
        assert_eq!(c.pseudo_apdu(&mut link, &[0xFF, 0xB0, 0x01, 0x02, 0x10]), Err(Error::NoResponse));
        assert_eq!(c.pseudo_apdu(&mut link, &[0xFF, 0xB0, 0x00, 0x01, 0x00]).unwrap(), want);
        assert_eq!(link.timeouts, vec![READ_TIMEOUT; 4]);
        assert!(link.script.is_empty());
    }
}
