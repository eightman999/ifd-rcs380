//! 上位の状態機械。open / close / presence / power_up / transmit。
//!
//! カードの有無の判定（docs/protocol-notes.md 6・8 章）:
//! - カード無し: presence のたびに Type A → Type B → FeliCa の順に検出を 1 回ずつ試す。
//!   どれも居なければ RF 出力はオフにせず次回に回す。技術を切り替えるたびに設定コマンドを送る。
//! - カード有り（A / B）: R(NAK) による在席確認。応答が無ければ RF オフにして「無し」
//! - カード有り（FeliCa）: Polling を送り直して同じ IDm が返れば有り。2 回続けて失敗なら RF オフにして「無し」
//!
//! 機器の設定コマンドは、直前に送った設定と同じなら省く（`current`）。
//! - Type A の検出（REQA / 衝突防止 / SELECT / RATS）は段ごとに設定が違うので、メモどおり毎回送る。
//!   RATS 後のブロック伝送は RATS 用の設定のまま（送り直さない）。
//! - Type B は REQB 前に 1 回（ATTRIB・ブロック伝送では送り直さない。実機確認済み）。
//! - FeliCa は Polling 前に 1 回（読み出し・在席確認の Polling では送り直さない）。
//! `set_resend_settings(true)` で、RF の送受信ごとに毎回送る方式に切り替えられる。

use std::thread::sleep;
use std::time::Duration;

use crate::error::{Error, Result};
use crate::felica::{self, FelicaCard};
use crate::isodep::{IsoDep, RfLink};
use crate::port100::Port100;
use crate::transport::Transport;
use crate::typea::{self, Ats};
use crate::typeb::{self, Atqb};

const DETECT_TIMEOUT_01MS: u16 = 310;
/// FeliCa の在席確認（Polling の送り直し）の試行回数
const FELICA_PROBE_ATTEMPTS: u32 = 2;

/// 検出した Type A カード（ISO-DEP 対応のもの）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeACard {
    pub uid: Vec<u8>,
    pub atqa: [u8; 2],
    pub sak: u8,
    pub ats: Ats,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardKind {
    A(TypeACard),
    B(Atqb),
    F(FelicaCard),
}

impl CardKind {
    /// 種別名（"A" / "B" / "F"）
    pub fn name(&self) -> &'static str {
        match self {
            CardKind::A(_) => "A",
            CardKind::B(_) => "B",
            CardKind::F(_) => "F",
        }
    }
}

struct Card {
    kind: CardKind,
    atr: Vec<u8>,
    /// ISO-DEP（A / B）のブロック伝送。FeliCa は None
    dep: Option<IsoDep>,
}

/// 機器に設定した状態（直前に送った設定の組）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Setting {
    ADetect,
    AAnticoll,
    ASelect,
    ARats,
    B,
    F,
}

fn apply_setting<T: Transport>(dev: &mut Port100<T>, s: Setting) -> Result<()> {
    match s {
        Setting::ADetect => dev.apply_type_a_detect_settings(),
        Setting::AAnticoll => dev.apply_type_a_anticoll_settings(),
        Setting::ASelect => dev.apply_type_a_select_settings(),
        Setting::ARats => dev.apply_type_a_rats_settings(),
        Setting::B => dev.apply_type_b_settings(),
        Setting::F => dev.apply_felica_settings(),
    }
}

pub struct Reader<T: Transport> {
    dev: Port100<T>,
    card: Option<Card>,
    current: Option<Setting>,
    resend_settings: bool,
}

/// 設定コマンドを毎回送る方式のための RfLink ラッパー。
struct Link<'a, T: Transport> {
    dev: &'a mut Port100<T>,
    resend: bool,
    setting: Setting,
}

impl<T: Transport> RfLink for Link<'_, T> {
    fn exchange(&mut self, tx: &[u8], timeout_01ms: u16) -> Result<Vec<u8>> {
        if self.resend {
            apply_setting(self.dev, self.setting)?;
        }
        self.dev.rf_transceive(tx, timeout_01ms)
    }
}

/// データ付き VERIFY（INS=0x20 で 4 バイトより長い）か。暗証番号の誤送信防止用。
pub fn is_verify_with_data(apdu: &[u8]) -> bool {
    apdu.len() > 4 && apdu[1] == 0x20
}

fn is_rf_failure(e: &Error) -> bool {
    matches!(e, Error::NoResponse | Error::Rf(_))
}

fn with_sw90(mut v: Vec<u8>) -> Vec<u8> {
    v.extend_from_slice(&[0x90, 0x00]);
    v
}

impl<T: Transport> Reader<T> {
    /// 機器を開始手順で初期化する。
    pub fn open(t: T) -> Result<Self> {
        let mut dev = Port100::new(t);
        dev.start()?;
        Ok(Reader { dev, card: None, current: None, resend_settings: false })
    }

    pub fn set_resend_settings(&mut self, on: bool) {
        self.resend_settings = on;
    }

    pub fn firmware(&self) -> Option<[u8; 2]> {
        self.dev.firmware
    }

    /// RF オフ → 終了手順。
    pub fn close(mut self) {
        let _ = self.dev.rf_off();
        let _ = self.dev.stop();
    }

    pub fn atr(&self) -> Option<&[u8]> {
        self.card.as_ref().map(|c| c.atr.as_slice())
    }

    pub fn kind(&self) -> Option<&CardKind> {
        self.card.as_ref().map(|c| &c.kind)
    }

    /// 種別名（"A" / "B" / "F"）
    pub fn kind_name(&self) -> Option<&'static str> {
        self.kind().map(|k| k.name())
    }

    /// Type B のカードなら ATQB。
    pub fn atqb(&self) -> Option<&Atqb> {
        match self.kind() {
            Some(CardKind::B(a)) => Some(a),
            _ => None,
        }
    }

    pub fn has_card(&self) -> bool {
        self.card.is_some()
    }

    fn rf_off(&mut self) -> Result<()> {
        self.card = None;
        self.current = None;
        self.dev.rf_off()
    }

    /// 設定が直前と違うときだけ送る。
    fn ensure(&mut self, s: Setting) -> Result<()> {
        if self.current != Some(s) {
            self.current = None; // 途中で失敗したら状態不明
            apply_setting(&mut self.dev, s)?;
            self.current = Some(s);
        }
        Ok(())
    }

    /// RF 送受信。カード無応答・機器の RF エラーは Ok(None)。USB などの失敗は Err。
    fn try_rf(&mut self, tx: &[u8], timeout_01ms: u16) -> Result<Option<Vec<u8>>> {
        match self.dev.rf_transceive(tx, timeout_01ms) {
            Ok(r) => Ok(Some(r)),
            Err(e) if is_rf_failure(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Type A: REQA → 衝突防止 → SELECT（必要ならカスケード）→ RATS → ATS。
    /// SAK に 0x20 が無いカード（ISO/IEC 14443-4 非対応）は「居ない」扱い。
    fn detect_a(&mut self) -> Result<Option<Card>> {
        self.ensure(Setting::ADetect)?;
        let Some(raw) = self.try_rf(&typea::REQA, DETECT_TIMEOUT_01MS)? else { return Ok(None) };
        if raw.len() != 2 {
            return Ok(None);
        }
        let atqa = [raw[0], raw[1]];
        let mut uid = Vec::new();
        let mut sak = 0u8;
        for level in 0..typea::SEL_CODES.len() {
            self.ensure(Setting::AAnticoll)?;
            let Some(raw) = self.try_rf(&typea::anticoll_frame(level), DETECT_TIMEOUT_01MS)? else { return Ok(None) };
            let Ok(ub) = typea::parse_anticoll(&raw) else { return Ok(None) };
            self.ensure(Setting::ASelect)?;
            let Some(raw) = self.try_rf(&typea::select_frame(level, &ub), DETECT_TIMEOUT_01MS)? else {
                return Ok(None);
            };
            if raw.len() != 1 {
                return Ok(None);
            }
            sak = raw[0];
            if sak & typea::SAK_CASCADE != 0 {
                // UID が未完: 先頭がカスケードタグでなければ不正。3 段目で未完も不正
                if ub[0] != typea::CASCADE_TAG || level + 1 == typea::SEL_CODES.len() {
                    return Ok(None);
                }
                uid.extend_from_slice(&ub[1..4]);
            } else {
                uid.extend_from_slice(&ub[..4]);
                break;
            }
        }
        if sak & typea::SAK_ISO_DEP == 0 {
            return Ok(None);
        }
        self.ensure(Setting::ARats)?;
        let Some(raw) = self.try_rf(&typea::RATS, DETECT_TIMEOUT_01MS)? else { return Ok(None) };
        let Ok(ats) = Ats::parse(&raw) else { return Ok(None) };
        // SFGT: 最初のブロックの前に待つ
        if ats.sfgi() > 0 {
            sleep(Duration::from_micros(typeb::fwt_01ms(ats.sfgi(), 1) * 100));
        }
        let atr = typea::atr(&ats.historical);
        let dep = IsoDep::new(ats.fsc(), ats.fwi());
        Ok(Some(Card { kind: CardKind::A(TypeACard { uid, atqa, sak, ats }), atr, dep: Some(dep) }))
    }

    /// Type B: REQB → ATTRIB を 1 回試す。
    fn detect_b(&mut self) -> Result<Option<Card>> {
        self.ensure(Setting::B)?;
        let atqb = match self.try_rf(&typeb::REQB, DETECT_TIMEOUT_01MS)? {
            Some(raw) => match Atqb::parse(&raw) {
                Ok(a) => a,
                Err(_) => return Ok(None),
            },
            None => return Ok(None),
        };
        if !atqb.iso_dep() {
            return Ok(None);
        }
        if self.resend_settings {
            apply_setting(&mut self.dev, Setting::B)?;
        }
        let Some(rsp) = self.try_rf(&typeb::attrib_frame(&atqb), DETECT_TIMEOUT_01MS)? else { return Ok(None) };
        let mbli = match typeb::parse_attrib_response(&rsp) {
            Ok(m) => m,
            Err(_) => return Ok(None),
        };
        // SFGT: 拡張 ATQB が SFGI を示す場合、最初のブロックの前に待つ
        if atqb.sfgi() > 0 {
            sleep(Duration::from_micros(typeb::fwt_01ms(atqb.sfgi(), 1) * 100));
        }
        let atr = typeb::atr(&atqb, mbli);
        let dep = IsoDep::new(atqb.fsc(), atqb.fwi());
        Ok(Some(Card { kind: CardKind::B(atqb), atr, dep: Some(dep) }))
    }

    /// FeliCa: Polling を 1 回試す。
    fn detect_f(&mut self) -> Result<Option<Card>> {
        self.ensure(Setting::F)?;
        let Some(raw) = self.try_rf(&felica::POLLING, felica::POLL_TIMEOUT)? else { return Ok(None) };
        let Ok(p) = felica::parse_polling(&raw) else { return Ok(None) };
        Ok(Some(Card { kind: CardKind::F(FelicaCard::new(p)), atr: felica::ATR.to_vec(), dep: None }))
    }

    /// Type A → Type B → FeliCa の順に 1 回ずつ試す。居なければ Ok(None)（RF はオフにしない）。
    fn detect(&mut self) -> Result<Option<Card>> {
        if let Some(c) = self.detect_a()? {
            return Ok(Some(c));
        }
        if let Some(c) = self.detect_b()? {
            return Ok(Some(c));
        }
        self.detect_f()
    }

    fn probe_card(&mut self) -> Result<bool> {
        let resend = self.resend_settings;
        let Reader { dev, card, .. } = self;
        let Some(c) = card else { return Ok(false) };
        match (&mut c.kind, &mut c.dep) {
            (CardKind::A(_), Some(dep)) => dep.probe(&mut Link { dev, resend, setting: Setting::ARats }),
            (CardKind::B(_), Some(dep)) => dep.probe(&mut Link { dev, resend, setting: Setting::B }),
            (CardKind::F(fc), _) => {
                for _ in 0..FELICA_PROBE_ATTEMPTS {
                    if resend {
                        apply_setting(dev, Setting::F)?;
                    }
                    match dev.rf_transceive(&felica::POLLING, felica::POLL_TIMEOUT) {
                        Ok(raw) => {
                            if matches!(felica::parse_polling(&raw), Ok(p) if p.idm == fc.polled.idm) {
                                return Ok(true);
                            }
                        }
                        Err(e) if is_rf_failure(&e) => {}
                        Err(e) => return Err(e),
                    }
                }
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    /// カードの有無を確かめる（状態を更新する）。USB 層の失敗は Err。
    pub fn presence(&mut self) -> Result<bool> {
        if self.card.is_some() {
            if self.probe_card()? {
                return Ok(true);
            }
            self.rf_off()?;
            return Ok(false);
        }
        match self.detect()? {
            Some(c) => {
                self.card = Some(c);
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// POWER_UP: ATR を返す。カードが居なければ `Error::NoCard`。
    pub fn power_up(&mut self) -> Result<Vec<u8>> {
        for i in 0..3 {
            if self.presence()? {
                return self.atr().map(|a| a.to_vec()).ok_or(Error::NoCard);
            }
            if i < 2 {
                sleep(Duration::from_millis(30));
            }
        }
        Err(Error::NoCard)
    }

    /// RESET: RF オフ → 10ms 以上待つ → 再検出。
    pub fn reset(&mut self) -> Result<Vec<u8>> {
        self.rf_off()?;
        sleep(Duration::from_millis(20));
        self.power_up()
    }

    /// APDU を送る。疑似 APDU（CLA=FF）はカードに送らず処理する（FeliCa は変換して送る）。
    pub fn transmit(&mut self, apdu: &[u8]) -> Result<Vec<u8>> {
        if apdu.is_empty() {
            return Err(Error::InvalidInput("empty APDU".into()));
        }
        if apdu[0] == 0xFF && !matches!(self.kind(), Some(CardKind::F(_))) {
            return self.pseudo_apdu(apdu);
        }
        let resend = self.resend_settings;
        let result = {
            let Reader { dev, card, .. } = self;
            let Some(c) = card else { return Err(Error::NoCard) };
            match (&mut c.kind, &mut c.dep) {
                (CardKind::F(fc), _) => fc.pseudo_apdu(&mut Link { dev, resend, setting: Setting::F }, apdu),
                (CardKind::A(_), Some(dep)) => dep.transceive(&mut Link { dev, resend, setting: Setting::ARats }, apdu),
                (CardKind::B(_), Some(dep)) => dep.transceive(&mut Link { dev, resend, setting: Setting::B }, apdu),
                _ => return Err(Error::NoCard),
            }
        };
        match result {
            Ok(r) => Ok(r),
            Err(e) => {
                // USB 層の失敗はそのまま。それ以外はカードが居なくなったかを確かめる
                if matches!(e, Error::Usb(_) | Error::Timeout | Error::Device(_) | Error::Frame(_)) {
                    return Err(e);
                }
                if !self.presence()? {
                    return Err(Error::NoCard);
                }
                Err(e)
            }
        }
    }

    /// Type A / B の疑似 APDU（カードには送らない）。
    /// `FF CA 00 00 00` は UID（A）/ PUPI（B）、`FF CA 01 00 00` は A のみ ATS の履歴バイト。他は 6A 81。
    fn pseudo_apdu(&mut self, apdu: &[u8]) -> Result<Vec<u8>> {
        let Some(c) = self.card.as_ref() else { return Err(Error::NoCard) };
        Ok(match (&c.kind, apdu) {
            (CardKind::A(a), [0xFF, 0xCA, 0x00, 0x00, 0x00]) => with_sw90(a.uid.clone()),
            (CardKind::A(a), [0xFF, 0xCA, 0x01, 0x00, 0x00]) => with_sw90(a.ats.historical.clone()),
            (CardKind::B(a), [0xFF, 0xCA, 0x00, 0x00, 0x00]) => with_sw90(a.pupi.to_vec()),
            _ => vec![0x6A, 0x81],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame;
    use crate::port100 as p;
    use crate::transport::{Event, MockTransport};

    const FIXTURE: &str = include_str!("../tests/fixtures/typeb_select_jpki.jsonl");
    const FIXTURE_A: &str = include_str!("../tests/fixtures/typea_rats.jsonl");
    const FIXTURE_F: &str = include_str!("../tests/fixtures/felica_poll_read.jsonl");
    const SELECT_JPKI: [u8; 15] = [0x00, 0xA4, 0x04, 0x0C, 0x0A, 0xD3, 0x92, 0xF0, 0x00, 0x26, 0x01, 0x00, 0x00, 0x00, 0x01];
    const IDM: [u8; 8] = [0x01, 0x2E, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66];
    const PMM: [u8; 8] = [0x05, 0x31, 0x43, 0x45, 0x46, 0x82, 0xB7, 0xFF];
    const OK: [u8; 4] = [0, 0, 0, 0];
    const TIMEOUT: [u8; 4] = [0x80, 0, 0, 0];

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02X}")).collect()
    }

    #[test]
    fn fixture_replay_detect_atr_select_close() {
        let m = MockTransport::from_jsonl(FIXTURE, false);
        let mut r = Reader::open(m.clone()).unwrap();
        assert_eq!(r.firmware(), Some([0x11, 0x01]));
        assert!(r.presence().unwrap());
        assert_eq!(r.kind_name(), Some("B"));
        assert_eq!(hex(r.atr().unwrap()), "3B888001004B51FFB381D1000F");
        assert_eq!(r.transmit(&SELECT_JPKI).unwrap(), vec![0x90, 0x00]);
        r.close();
        assert_eq!(m.remaining(), 0, "script not fully consumed");
        // 開始手順の重複と、実装が送らない Type B の設定の再送を読み飛ばしている
        assert!(m.skipped_out() > 0);
    }

    #[test]
    fn typeb_fixture_now_sends_the_type_a_probe() {
        // 巡回の先頭が Type A になったので、記録にある Type A の失敗（設定 3 + REQA）を実装が実際に送る
        let m = MockTransport::from_jsonl(FIXTURE, false);
        let mut r = Reader::open(m.clone()).unwrap();
        m.take_sent();
        assert!(r.presence().unwrap());
        let sent = m.take_sent();
        let reqa = frame::build(&[0xD6, 0x04, 0x36, 0x01, 0x26]);
        assert!(sent.contains(&reqa));
        assert_eq!(sent[3], reqa);
    }

    #[test]
    fn fixture_resend_mode_also_matches() {
        let m = MockTransport::from_jsonl(FIXTURE, false);
        let mut r = Reader::open(m.clone()).unwrap();
        r.set_resend_settings(true);
        assert!(r.presence().unwrap());
        assert_eq!(r.transmit(&SELECT_JPKI).unwrap(), vec![0x90, 0x00]);
        r.close();
        assert_eq!(m.remaining(), 0);
    }

    #[test]
    fn once_mode_sends_type_b_settings_once() {
        let m = MockTransport::from_jsonl(FIXTURE, false);
        let mut r = Reader::open(m.clone()).unwrap();
        m.take_sent();
        assert!(r.presence().unwrap());
        r.transmit(&SELECT_JPKI).unwrap();
        let sent = m.take_sent();
        let speed = frame::build(&[0xD6, 0x00, 0x03, 0x07, 0x0F, 0x07]);
        assert_eq!(sent.iter().filter(|f| **f == speed).count(), 1);
        // Type A: 設定 3 + REQA、Type B: 設定 3 + REQB + ATTRIB + APDU = 10
        assert_eq!(sent.len(), 10);
    }

    #[test]
    fn typea_fixture_replay() {
        let m = MockTransport::from_jsonl(FIXTURE_A, false);
        let mut r = Reader::open(m.clone()).unwrap();
        assert!(r.presence().unwrap());
        assert_eq!(r.kind_name(), Some("A"));
        assert_eq!(hex(r.atr().unwrap()), "3B8B80010102030405060708090A0B0A");
        let Some(CardKind::A(a)) = r.kind() else { panic!("not type A") };
        assert_eq!((a.uid.clone(), a.atqa, a.sak), (vec![0x11, 0x22, 0x33, 0x44], [0x04, 0x00], 0x20));
        assert_eq!((a.ats.fsc(), a.ats.fwi(), a.ats.sfgi()), (256, 7, 0));
        assert_eq!(r.transmit(&[0xFF, 0xCA, 0x00, 0x00, 0x00]).unwrap(), vec![0x11, 0x22, 0x33, 0x44, 0x90, 0x00]);
        let mut h: Vec<u8> = (1..=11).collect();
        h.extend_from_slice(&[0x90, 0x00]);
        assert_eq!(r.transmit(&[0xFF, 0xCA, 0x01, 0x00, 0x00]).unwrap(), h);
        r.close();
        assert_eq!(m.remaining(), 0, "script not fully consumed");
    }

    /// 記録の FeliCa 読み出しのタイムアウトは 110 だが、実装はメモの推奨どおり 2000 を指定する。
    /// 記録ファイルは触らず、台本側の読み出しフレームだけ合わせる。
    fn felica_fixture() -> MockTransport {
        let m = MockTransport::from_jsonl(FIXTURE_F, false);
        m.map_out(|d| match frame::parse(d) {
            Ok(frame::Frame::Data(mut x)) if x.len() > 6 && x[..2] == [0xD6, 0x04] && x[4..6] == [0x10, 0x06] => {
                x[2..4].copy_from_slice(&felica::READ_TIMEOUT.to_le_bytes());
                frame::build(&x)
            }
            _ => d.to_vec(),
        });
        m
    }

    #[test]
    fn felica_fixture_replay() {
        let m = felica_fixture();
        let mut r = Reader::open(m.clone()).unwrap();
        assert!(r.presence().unwrap());
        assert_eq!(r.kind_name(), Some("F"));
        assert_eq!(r.atr().unwrap(), &felica::ATR);
        let Some(CardKind::F(f)) = r.kind() else { panic!("not FeliCa") };
        assert_eq!((f.polled.idm, f.polled.pmm, f.polled.system_code), (IDM, PMM, [0x00, 0x03]));
        let mut idm = IDM.to_vec();
        idm.extend_from_slice(&[0x90, 0x00]);
        assert_eq!(r.transmit(&[0xFF, 0xCA, 0x00, 0x00, 0x00]).unwrap(), idm);
        assert_eq!(r.transmit(&[0xFF, 0xA4, 0x00, 0x01, 0x02, 0x0F, 0x09]).unwrap(), vec![0x90, 0x00]);
        let mut blk: Vec<u8> = (0..16).collect();
        blk.extend_from_slice(&[0x90, 0x00]);
        assert_eq!(r.transmit(&[0xFF, 0xB0, 0x00, 0x00, 0x10]).unwrap(), blk);
        assert_eq!(r.transmit(&[0xFF, 0xB0, 0x00, 0x63, 0x10]).unwrap(), vec![0x6A, 0x82]);
        r.close();
        assert_eq!(m.remaining(), 0, "script not fully consumed");
    }

    #[test]
    fn pseudo_apdu_ff_ca_and_other_ff() {
        let m = MockTransport::from_jsonl(FIXTURE, false);
        let mut r = Reader::open(m.clone()).unwrap();
        assert_eq!(r.transmit(&[0xFF, 0xCA, 0x00, 0x00, 0x00]), Err(Error::NoCard));
        assert!(r.presence().unwrap());
        m.take_sent();
        assert_eq!(r.transmit(&[0xFF, 0xCA, 0x00, 0x00, 0x00]).unwrap(), vec![0x11, 0x22, 0x33, 0x44, 0x90, 0x00]);
        assert_eq!(r.transmit(&[0xFF, 0x00, 0x48, 0x00, 0x00]).unwrap(), vec![0x6A, 0x81]);
        assert_eq!(r.transmit(&[0xFF, 0xCA, 0x01, 0x00, 0x00]).unwrap(), vec![0x6A, 0x81]);
        assert!(m.take_sent().is_empty(), "pseudo APDU must not reach the card");
    }

    #[test]
    fn verify_guard() {
        assert!(is_verify_with_data(&[0x00, 0x20, 0x00, 0x80, 0x04, 0x31, 0x32, 0x33, 0x34]));
        assert!(is_verify_with_data(&[0x00, 0x20, 0x00, 0x80, 0x00])); // Le のみでも安全側で拒否
        assert!(!is_verify_with_data(&[0x00, 0x20, 0x00, 0x80])); // 残り回数の問い合わせ
        assert!(!is_verify_with_data(&[0x00, 0xA4, 0x04, 0x0C, 0x02, 0x00, 0x20]));
        assert!(!is_verify_with_data(&[]));
    }

    // ---- 台本の部品

    fn exch(cmd: &[u8], rsp: &[u8]) -> Vec<Event> {
        vec![Event::Out(frame::build(cmd)), Event::In(frame::ACK.to_vec()), Event::In(frame::build(rsp))]
    }

    fn rf(to: u16, tx: &[u8], status: &[u8], rx: &[u8]) -> Vec<Event> {
        let mut c = vec![0xD6, 0x04, to as u8, (to >> 8) as u8];
        c.extend_from_slice(tx);
        let mut r = vec![0xD7, 0x05];
        r.extend_from_slice(status);
        if status[0] == 0 {
            r.push(0x08);
            r.extend_from_slice(rx);
        }
        exch(&c, &r)
    }

    fn speed(s: &[u8; 4]) -> Vec<Event> {
        exch(&[&[0xD6, 0x00][..], s].concat(), &[0xD7, 0x01, 0x00])
    }
    fn proto(a: &[u8]) -> Vec<Event> {
        exch(&[&[0xD6, 0x02][..], a].concat(), &[0xD7, 0x03, 0x00])
    }
    fn rf_off() -> Vec<Event> {
        exch(&[0xD6, 0x06, 0x00], &[0xD7, 0x07, 0x00])
    }
    fn set_a_detect() -> Vec<Event> {
        [speed(&p::SPEED_TYPE_A), proto(&p::PROTO_DEFAULT), proto(&p::PROTO_TYPE_A_DETECT)].concat()
    }
    fn set_a_anticoll() -> Vec<Event> {
        [proto(&p::PROTO_TYPE_A_ANTICOLL_1), proto(&p::PROTO_TYPE_A_ANTICOLL_2)].concat()
    }
    fn set_a_select() -> Vec<Event> {
        proto(&p::PROTO_TYPE_A_SELECT)
    }
    fn set_a_rats() -> Vec<Event> {
        [speed(&p::SPEED_TYPE_A), proto(&p::PROTO_DEFAULT), proto(&p::PROTO_TYPE_A_RATS)].concat()
    }
    fn set_b() -> Vec<Event> {
        [speed(&p::SPEED_TYPE_B), proto(&p::PROTO_DEFAULT), proto(&p::PROTO_TYPE_B)].concat()
    }
    fn set_f() -> Vec<Event> {
        [speed(&p::SPEED_FELICA), proto(&p::PROTO_DEFAULT), proto(&p::PROTO_FELICA)].concat()
    }

    fn start() -> Vec<Event> {
        let mut ev = vec![Event::Out(frame::ACK.to_vec()), Event::InTimeout];
        ev.extend(exch(&[0xD6, 0x2A, 0x01], &[0xD7, 0x2B, 0x00]));
        ev.extend(exch(&[0xD6, 0x20], &[0xD7, 0x21, 0x11, 0x01]));
        ev.extend(exch(&[0xD6, 0x22], &[0xD7, 0x23, 0x00, 0x01]));
        ev.extend(rf_off());
        ev
    }

    /// Type A の検出が REQA で無応答
    fn a_miss() -> Vec<Event> {
        [set_a_detect(), rf(310, &[0x26], &TIMEOUT, &[])].concat()
    }
    /// Type B の検出が REQB で無応答
    fn b_miss() -> Vec<Event> {
        [set_b(), rf(310, &[0x05, 0x00, 0x10], &TIMEOUT, &[])].concat()
    }
    fn polling_rsp() -> Vec<u8> {
        let mut v = vec![0x14, 0x01];
        v.extend_from_slice(&IDM);
        v.extend_from_slice(&PMM);
        v.extend_from_slice(&[0x00, 0x03]);
        v
    }
    fn polling_ok() -> Vec<Event> {
        rf(110, &felica::POLLING, &OK, &polling_rsp())
    }
    fn polling_miss() -> Vec<Event> {
        rf(110, &felica::POLLING, &TIMEOUT, &[])
    }

    /// Type B カードの検出（Type A は無応答）
    fn type_b_detect() -> Vec<Event> {
        let mut ev = a_miss();
        ev.extend(set_b());
        ev.extend(rf(
            310,
            &[0x05, 0x00, 0x10],
            &OK,
            &[0x50, 0x11, 0x22, 0x33, 0x44, 0x00, 0x4B, 0x51, 0xFF, 0xB3, 0x81, 0xD1, 0x00],
        ));
        ev.extend(rf(310, &[0x1D, 0x11, 0x22, 0x33, 0x44, 0x00, 0x08, 0x01, 0x00], &OK, &[0x00]));
        ev
    }

    /// 開始手順 + Type B 検出 + 追加の台本
    fn script_with_card(extra: Vec<Event>) -> Vec<Event> {
        [start(), type_b_detect(), extra].concat()
    }

    /// 開始手順 + (Type A 無応答 → Type B 無応答 → FeliCa 検出) + 追加の台本
    fn script_with_felica(extra: Vec<Event>) -> Vec<Event> {
        [start(), a_miss(), b_miss(), set_f(), polling_ok(), extra].concat()
    }

    // ---- Type B の在席確認（既存）

    #[test]
    fn presence_with_nak_ack_keeps_card() {
        let mut extra = rf(800, &[0xB2], &OK, &[0xA2]);
        extra.extend(rf(800, &[0xB2], &OK, &[0xA2]));
        let m = MockTransport::from_events(script_with_card(extra), true);
        let mut r = Reader::open(m.clone()).unwrap();
        assert!(r.presence().unwrap()); // 検出
        assert!(r.presence().unwrap()); // R(NAK) -> R(ACK)
        assert!(r.presence().unwrap());
        assert_eq!(m.remaining(), 0);
    }

    #[test]
    fn presence_timeout_twice_means_card_gone() {
        let mut extra = rf(800, &[0xB2], &TIMEOUT, &[]);
        extra.extend(rf(800, &[0xB2], &TIMEOUT, &[]));
        extra.extend(rf_off());
        let m = MockTransport::from_events(script_with_card(extra), true);
        let mut r = Reader::open(m.clone()).unwrap();
        assert!(r.presence().unwrap());
        assert!(!r.presence().unwrap());
        assert!(r.atr().is_none());
        assert_eq!(r.transmit(&SELECT_JPKI), Err(Error::NoCard));
        assert_eq!(m.remaining(), 0);
    }

    #[test]
    fn presence_one_timeout_then_ack_keeps_card() {
        let mut extra = rf(800, &[0xB2], &TIMEOUT, &[]);
        extra.extend(rf(800, &[0xB2], &OK, &[0xA2]));
        let m = MockTransport::from_events(script_with_card(extra), true);
        let mut r = Reader::open(m.clone()).unwrap();
        assert!(r.presence().unwrap());
        assert!(r.presence().unwrap());
        assert_eq!(m.remaining(), 0);
    }

    // ---- カード無しの巡回

    #[test]
    fn no_card_cycle_sends_each_technology_settings_every_time_without_rf_off() {
        let one = [a_miss(), b_miss(), set_f(), polling_miss()].concat();
        let ev = [start(), one.clone(), one].concat();
        let m = MockTransport::from_events(ev, true);
        let mut r = Reader::open(m.clone()).unwrap();
        m.take_sent();
        assert!(!r.presence().unwrap());
        assert!(!r.presence().unwrap());
        assert_eq!(m.remaining(), 0);
        // 巡回の間に RF オフは送らない
        let off = frame::build(&[0xD6, 0x06, 0x00]);
        assert!(!m.take_sent().contains(&off));
    }

    // ---- Type A

    fn atqa_ok() -> Vec<Event> {
        rf(310, &[0x26], &OK, &[0x04, 0x00])
    }

    /// Type A 検出の台本（UID 4 バイト、SAK=`sak`、`ats` が Some なら RATS まで）
    fn type_a_detect(sak: u8, ats: Option<&[u8]>) -> Vec<Event> {
        let mut ev = set_a_detect();
        ev.extend(atqa_ok());
        ev.extend(set_a_anticoll());
        ev.extend(rf(310, &[0x93, 0x20], &OK, &[0x11, 0x22, 0x33, 0x44, 0x44]));
        ev.extend(set_a_select());
        ev.extend(rf(310, &[0x93, 0x70, 0x11, 0x22, 0x33, 0x44, 0x44], &OK, &[sak]));
        if let Some(a) = ats {
            ev.extend(set_a_rats());
            ev.extend(rf(310, &[0xE0, 0x80], &OK, a));
        }
        ev
    }

    const ATS_SMALL: [u8; 5] = [0x05, 0x00, 0xAA, 0xBB, 0xCC];

    #[test]
    fn type_a_cascade_7_byte_uid() {
        let mut ev = start();
        ev.extend(set_a_detect());
        ev.extend(atqa_ok());
        ev.extend(set_a_anticoll());
        // CL1: 88 04 05 06 (BCC = 88^04^05^06 = 8F)
        ev.extend(rf(310, &[0x93, 0x20], &OK, &[0x88, 0x04, 0x05, 0x06, 0x8F]));
        ev.extend(set_a_select());
        ev.extend(rf(310, &[0x93, 0x70, 0x88, 0x04, 0x05, 0x06, 0x8F], &OK, &[0x04]));
        // CL2: 07 08 09 0A (BCC = 07^08^09^0A = 0C)
        ev.extend(set_a_anticoll());
        ev.extend(rf(310, &[0x95, 0x20], &OK, &[0x07, 0x08, 0x09, 0x0A, 0x0C]));
        ev.extend(set_a_select());
        ev.extend(rf(310, &[0x95, 0x70, 0x07, 0x08, 0x09, 0x0A, 0x0C], &OK, &[0x20]));
        ev.extend(set_a_rats());
        ev.extend(rf(310, &[0xE0, 0x80], &OK, &ATS_SMALL));
        ev.extend(rf_off());
        let m = MockTransport::from_events(ev, true);
        let mut r = Reader::open(m.clone()).unwrap();
        assert!(r.presence().unwrap());
        let Some(CardKind::A(a)) = r.kind() else { panic!("not type A") };
        assert_eq!(a.uid, vec![0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A]);
        assert_eq!(a.sak, 0x20);
        assert_eq!(hex(r.atr().unwrap()), "3B838001AABBCCDF");
        r.close();
        assert_eq!(m.remaining(), 0);
    }

    #[test]
    fn type_a_cascade_bad_tag_or_bcc_is_no_card() {
        // CL1 の SAK がカスケードを示すのに先頭が 88 でない -> Type A は無し、Type B → FeliCa へ進む
        let mut ev = start();
        ev.extend(set_a_detect());
        ev.extend(atqa_ok());
        ev.extend(set_a_anticoll());
        ev.extend(rf(310, &[0x93, 0x20], &OK, &[0x11, 0x22, 0x33, 0x44, 0x44]));
        ev.extend(set_a_select());
        ev.extend(rf(310, &[0x93, 0x70, 0x11, 0x22, 0x33, 0x44, 0x44], &OK, &[0x04]));
        ev.extend(b_miss());
        ev.extend(set_f());
        ev.extend(polling_miss());
        // BCC 不一致
        ev.extend(set_a_detect());
        ev.extend(atqa_ok());
        ev.extend(set_a_anticoll());
        ev.extend(rf(310, &[0x93, 0x20], &OK, &[0x11, 0x22, 0x33, 0x44, 0x45]));
        ev.extend(b_miss());
        ev.extend(set_f());
        ev.extend(polling_miss());
        let m = MockTransport::from_events(ev, true);
        let mut r = Reader::open(m.clone()).unwrap();
        assert!(!r.presence().unwrap());
        assert!(!r.presence().unwrap());
        assert_eq!(m.remaining(), 0);
    }

    #[test]
    fn type_a_without_iso_dep_is_no_card() {
        // SAK=08（MIFARE Classic 相当）: RATS は送らず、Type B → FeliCa へ
        let mut ev = start();
        ev.extend(type_a_detect(0x08, None));
        ev.extend(b_miss());
        ev.extend(set_f());
        ev.extend(polling_miss());
        let m = MockTransport::from_events(ev, true);
        let mut r = Reader::open(m.clone()).unwrap();
        assert!(!r.presence().unwrap());
        assert!(!r.has_card());
        assert_eq!(m.remaining(), 0);
    }

    #[test]
    fn type_a_rats_failure_is_no_card() {
        let mut ev = start();
        ev.extend(type_a_detect(0x20, None));
        ev.extend(set_a_rats());
        ev.extend(rf(310, &[0xE0, 0x80], &TIMEOUT, &[]));
        ev.extend(b_miss());
        ev.extend(set_f());
        ev.extend(polling_miss());
        let m = MockTransport::from_events(ev, true);
        let mut r = Reader::open(m.clone()).unwrap();
        assert!(!r.presence().unwrap());
        assert_eq!(m.remaining(), 0);
    }

    #[test]
    fn type_a_apdu_presence_and_pseudo() {
        let mut ev = start();
        ev.extend(type_a_detect(0x20, Some(&ATS_SMALL)));
        // APDU: I ブロック(bn=0) -> 応答 I ブロック(bn=0) 6A 82。設定は送り直さない
        ev.extend(rf(99, &[0x02, 0x00, 0xA4, 0x04, 0x00], &OK, &[0x02, 0x6A, 0x82]));
        // 在席確認: R(NAK) with bn=1
        ev.extend(rf(800, &[0xB3], &OK, &[0xA3]));
        let m = MockTransport::from_events(ev, true);
        let mut r = Reader::open(m.clone()).unwrap();
        assert!(r.presence().unwrap());
        assert_eq!(r.kind_name(), Some("A"));
        assert_eq!(hex(r.atr().unwrap()), "3B838001AABBCCDF");
        assert_eq!(r.transmit(&[0xFF, 0xCA, 0x01, 0x00, 0x00]).unwrap(), vec![0xAA, 0xBB, 0xCC, 0x90, 0x00]);
        assert_eq!(r.transmit(&[0xFF, 0xCA, 0x02, 0x00, 0x00]).unwrap(), vec![0x6A, 0x81]);
        assert_eq!(r.transmit(&[0x00, 0xA4, 0x04, 0x00]).unwrap(), vec![0x6A, 0x82]);
        assert!(r.presence().unwrap());
        assert_eq!(m.remaining(), 0);
    }

    // ---- FeliCa

    #[test]
    fn felica_presence_poll_resend() {
        let mut extra = polling_ok();
        extra.extend(polling_miss());
        extra.extend(polling_ok()); // 1 回失敗でも次で成功すれば有り
        extra.extend(polling_miss());
        extra.extend(polling_miss());
        extra.extend(rf_off()); // 2 回失敗で無し
        let m = MockTransport::from_events(script_with_felica(extra), true);
        let mut r = Reader::open(m.clone()).unwrap();
        assert!(r.presence().unwrap()); // 検出
        assert!(r.presence().unwrap());
        assert!(r.presence().unwrap());
        assert!(!r.presence().unwrap());
        assert!(!r.has_card());
        assert_eq!(m.remaining(), 0);
    }

    #[test]
    fn felica_presence_other_idm_is_not_present() {
        let mut other = polling_rsp();
        other[9] ^= 1;
        let mut extra = rf(110, &felica::POLLING, &OK, &other);
        extra.extend(rf(110, &felica::POLLING, &OK, &other));
        extra.extend(rf_off());
        let m = MockTransport::from_events(script_with_felica(extra), true);
        let mut r = Reader::open(m.clone()).unwrap();
        assert!(r.presence().unwrap());
        assert!(!r.presence().unwrap());
        assert_eq!(m.remaining(), 0);
    }

    #[test]
    fn felica_apdu_branches_and_non_ff_apdu() {
        let m = MockTransport::from_events(script_with_felica(vec![]), true);
        let mut r = Reader::open(m.clone()).unwrap();
        assert!(r.presence().unwrap());
        m.take_sent();
        let mut pmm = PMM.to_vec();
        pmm.extend_from_slice(&[0x90, 0x00]);
        assert_eq!(r.transmit(&[0xFF, 0xCA, 0x01, 0x00, 0x00]).unwrap(), pmm);
        assert_eq!(r.transmit(&[0xFF, 0xB0, 0x00, 0x00, 0x10]).unwrap(), vec![0x69, 0x85]);
        assert_eq!(r.transmit(&[0xFF, 0xB0, 0x00, 0x00, 0x11]).unwrap(), vec![0x67, 0x00]);
        assert_eq!(r.transmit(&[0xFF, 0xD6, 0x00, 0x00, 0x00]).unwrap(), vec![0x6A, 0x81]);
        assert_eq!(r.transmit(&SELECT_JPKI).unwrap(), vec![0x6A, 0x81]); // CLA が FF でない
        assert!(m.take_sent().is_empty(), "none of these may reach the card");
    }

    #[test]
    fn felica_read_sends_no_settings_and_no_write_commands() {
        let mut extra = rf(
            felica::READ_TIMEOUT,
            &felica::read_frame(&IDM, [0x0F, 0x09], 0),
            &OK,
            &{
                let mut v = vec![0x1D, 0x07];
                v.extend_from_slice(&IDM);
                v.extend_from_slice(&[0, 0, 1]);
                v.extend_from_slice(&[0x55; 16]);
                v
            },
        );
        extra.extend(rf_off());
        let m = MockTransport::from_events(script_with_felica(extra), true);
        let mut r = Reader::open(m.clone()).unwrap();
        assert!(r.presence().unwrap());
        m.take_sent();
        r.transmit(&[0xFF, 0xA4, 0x00, 0x01, 0x02, 0x0F, 0x09]).unwrap();
        let out = r.transmit(&[0xFF, 0xB0, 0x00, 0x00, 0x00]).unwrap();
        assert_eq!(out.len(), 18);
        let sent = m.take_sent();
        assert_eq!(sent.len(), 1, "one RF exchange only, no settings");
        // 送ったのは Read Without Encryption（コマンドコード 06）だけ
        let Ok(frame::Frame::Data(d)) = frame::parse(&sent[0]) else { panic!() };
        assert_eq!(d[5], 0x06);
        r.close();
    }
}
