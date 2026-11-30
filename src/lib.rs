//! RC-S380/S 用 IFD ハンドラ（Type A / Type B の ISO-DEP と FeliCa）。
//! 型は pcsc-lite ifdhandler.h / wintypes.h（__APPLE__ では DWORD = uint32_t）と
//! Apple SDK の PCSC.framework/Headers/wintypes.h に基づく。
#![allow(non_snake_case, clippy::missing_safety_doc)]

pub mod error;
pub mod felica;
pub mod frame;
pub mod isodep;
pub mod port100;
pub mod reader;
pub mod transport;
pub mod typea;
pub mod typeb;

use std::ffi::{c_char, c_int, c_void, CStr};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, MutexGuard};

use error::Error;
use reader::Reader;
use transport::NusbTransport;

pub type DWORD = u32;
pub type PDWORD = *mut u32;
pub type RESPONSECODE = i32;
pub type PUCHAR = *mut u8;
pub type UCHAR = u8;
pub type LPSTR = *mut c_char;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ScardIoHeader {
    pub protocol: DWORD,
    pub length: DWORD,
}

pub const IFD_SUCCESS: RESPONSECODE = 0;
pub const IFD_ERROR_TAG: RESPONSECODE = 600;
pub const IFD_PROTOCOL_NOT_SUPPORTED: RESPONSECODE = 607;
pub const IFD_COMMUNICATION_ERROR: RESPONSECODE = 612;
pub const IFD_NOT_SUPPORTED: RESPONSECODE = 614;
pub const IFD_ICC_PRESENT: RESPONSECODE = 615;
pub const IFD_ICC_NOT_PRESENT: RESPONSECODE = 616;
pub const IFD_ERROR_INSUFFICIENT_BUFFER: RESPONSECODE = 618;

pub const TAG_IFD_SLOT_THREAD_SAFE: DWORD = 0x0FAC;
pub const TAG_IFD_THREAD_SAFE: DWORD = 0x0FAD;
pub const TAG_IFD_SLOTS_NUMBER: DWORD = 0x0FAE;
pub const TAG_IFD_SIMULTANEOUS_ACCESS: DWORD = 0x0FAF;
pub const TAG_IFD_ATR: DWORD = 0x0303;
pub const SCARD_ATTR_ATR_STRING: DWORD = 0x0009_0303;

pub const IFD_POWER_UP: DWORD = 500;
pub const IFD_POWER_DOWN: DWORD = 501;
pub const IFD_RESET: DWORD = 502;
pub const SCARD_PROTOCOL_T1: DWORD = 2;
pub const CONTROL_CODE_KNOWN: DWORD = 0x4200_0D48;

// ---- ログ ----
extern "C" {
    fn syslog(priority: c_int, format: *const c_char, ...);
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn write(fd: c_int, buf: *const c_void, n: usize) -> isize;
    fn close(fd: c_int) -> c_int;
}

const LOG_PATH: &[u8] = b"/var/log/ifd-rcs380.log\0";
const LOG_NOTICE: c_int = 5;
// macOS: O_WRONLY=1 O_APPEND=0x8 O_NOFOLLOW=0x100 O_CREAT=0x200 O_CLOEXEC=0x1000000
const OPEN_FLAGS: c_int = 0x1 | 0x8 | 0x100 | 0x200 | 0x0100_0000;

pub fn log_line(msg: &str) {
    let line: Vec<u8> = msg.bytes().filter(|b| *b != 0).collect();
    let mut c = line.clone();
    c.push(0);
    unsafe {
        syslog(LOG_NOTICE, b"ifd-rcs380: %s\0".as_ptr() as *const c_char, c.as_ptr() as *const c_char);
        let fd = open(LOG_PATH.as_ptr() as *const c_char, OPEN_FLAGS, 0o644 as c_int);
        if fd >= 0 {
            let mut out = line;
            out.push(b'\n');
            let _ = write(fd, out.as_ptr() as *const c_void, out.len());
            close(fd);
        }
    }
}

fn ret(name: &str, lun: DWORD, args: String, rc: RESPONSECODE) -> RESPONSECODE {
    log_line(&format!("{name} lun=0x{lun:08x} {args} -> {rc}"));
    rc
}

// ---- 状態 ----
// 全関数をこの 1 つの Mutex で直列化する（有無の問い合わせが APDU に割り込まないように）。
type Dev = Reader<NusbTransport>;
static READER: Mutex<Option<Dev>> = Mutex::new(None);
static LAST_PRESENCE: AtomicI32 = AtomicI32::new(i32::MIN);

fn lock() -> MutexGuard<'static, Option<Dev>> {
    READER.lock().unwrap_or_else(|e| e.into_inner())
}

/// パニックを FFI 境界の外へ出さない。
fn guarded<F: FnOnce() -> RESPONSECODE>(f: F) -> RESPONSECODE {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(IFD_COMMUNICATION_ERROR)
}

fn err_rc(e: &Error) -> RESPONSECODE {
    match e {
        Error::NoCard => IFD_ICC_NOT_PRESENT,
        _ => IFD_COMMUNICATION_ERROR,
    }
}

fn err_kind(e: &Error) -> &'static str {
    match e {
        Error::Timeout => "usb-timeout",
        Error::NoResponse => "rf-timeout",
        Error::Rf(_) => "rf-status",
        Error::Usb(_) => "usb",
        Error::Frame(_) => "frame",
        Error::Device(_) => "device",
        Error::Protocol(_) => "protocol",
        Error::NoCard => "no-card",
        Error::InvalidInput(_) => "invalid-input",
    }
}

// ---- 公開関数 ----
fn open_channel(lun: DWORD, what: &str, args: String) -> RESPONSECODE {
    let rc = guarded(|| {
        let mut g = lock();
        if g.is_some() {
            return IFD_SUCCESS;
        }
        // 挿した直後は機器側の準備や他プロセスの一時的な占有で開けないことがあるので、
        // 少し間隔を空けて再試行する。開く段階のエラーにはカードのデータが含まれないので
        // 詳細をそのまま記録する。
        const ATTEMPTS: u32 = 20;
        let mut last = String::new();
        for attempt in 1..=ATTEMPTS {
            match NusbTransport::open().and_then(Reader::open) {
                Ok(r) => {
                    *g = Some(r);
                    LAST_PRESENCE.store(i32::MIN, Ordering::Relaxed);
                    if attempt > 1 {
                        log_line(&format!("{what} opened on attempt {attempt}"));
                    }
                    return IFD_SUCCESS;
                }
                Err(e) => {
                    let msg = format!("{}: {e}", err_kind(&e));
                    if msg != last {
                        log_line(&format!("{what} open attempt {attempt} failed: {msg}"));
                        last = msg;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(150));
                }
            }
        }
        log_line(&format!("{what} open gave up after {ATTEMPTS} attempts"));
        IFD_COMMUNICATION_ERROR
    });
    ret(what, lun, args, rc)
}

#[no_mangle]
pub extern "C" fn IFDHCreateChannelByName(lun: DWORD, device_name: LPSTR) -> RESPONSECODE {
    let name = if device_name.is_null() {
        "(null)".to_string()
    } else {
        unsafe { CStr::from_ptr(device_name) }.to_string_lossy().into_owned()
    };
    open_channel(lun, "IFDHCreateChannelByName", format!("name={name:?}"))
}

#[no_mangle]
pub extern "C" fn IFDHCreateChannel(lun: DWORD, channel: DWORD) -> RESPONSECODE {
    open_channel(lun, "IFDHCreateChannel", format!("channel={channel}"))
}

#[no_mangle]
pub extern "C" fn IFDHCloseChannel(lun: DWORD) -> RESPONSECODE {
    let rc = guarded(|| {
        if let Some(r) = lock().take() {
            r.close();
        }
        LAST_PRESENCE.store(i32::MIN, Ordering::Relaxed);
        IFD_SUCCESS
    });
    ret("IFDHCloseChannel", lun, String::new(), rc)
}

#[no_mangle]
pub extern "C" fn IFDHGetCapabilities(lun: DWORD, tag: DWORD, length: PDWORD, value: PUCHAR) -> RESPONSECODE {
    let rc = guarded(|| {
        if length.is_null() || value.is_null() {
            return IFD_COMMUNICATION_ERROR;
        }
        let cap = unsafe { *length } as usize;
        let atr: Vec<u8>;
        let bytes: &[u8] = match tag {
            TAG_IFD_SLOTS_NUMBER | TAG_IFD_SIMULTANEOUS_ACCESS => &[1],
            TAG_IFD_THREAD_SAFE | TAG_IFD_SLOT_THREAD_SAFE => &[0],
            TAG_IFD_ATR | SCARD_ATTR_ATR_STRING => {
                match lock().as_ref().and_then(|r| r.atr().map(|a| a.to_vec())) {
                    Some(a) => {
                        atr = a;
                        &atr
                    }
                    None => return IFD_ICC_NOT_PRESENT,
                }
            }
            _ => return IFD_ERROR_TAG,
        };
        if cap < bytes.len() {
            return IFD_ERROR_INSUFFICIENT_BUFFER;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), value, bytes.len());
            *length = bytes.len() as DWORD;
        }
        IFD_SUCCESS
    });
    ret("IFDHGetCapabilities", lun, format!("tag=0x{tag:04x}"), rc)
}

#[no_mangle]
pub extern "C" fn IFDHSetCapabilities(lun: DWORD, tag: DWORD, length: DWORD, value: PUCHAR) -> RESPONSECODE {
    let _ = value; // 参照しない
    ret("IFDHSetCapabilities", lun, format!("tag=0x{tag:04x} len={length}"), IFD_ERROR_TAG)
}

#[no_mangle]
pub extern "C" fn IFDHSetProtocolParameters(
    lun: DWORD, protocol: DWORD, flags: UCHAR, pts1: UCHAR, pts2: UCHAR, pts3: UCHAR,
) -> RESPONSECODE {
    let rc = if protocol == SCARD_PROTOCOL_T1 { IFD_SUCCESS } else { IFD_PROTOCOL_NOT_SUPPORTED };
    ret(
        "IFDHSetProtocolParameters",
        lun,
        format!("protocol={protocol} flags={flags:#x} pts={pts1:#x},{pts2:#x},{pts3:#x}"),
        rc,
    )
}

#[no_mangle]
pub extern "C" fn IFDHPowerICC(lun: DWORD, action: DWORD, atr: PUCHAR, atr_length: PDWORD) -> RESPONSECODE {
    let mut got = 0usize;
    let mut kind = "-";
    let rc = guarded(|| {
        // AtrLength は出力専用で、呼び出し側は入力値を設定してこない（実機で 0 が来た）。
        // Atr バッファは規約上 MAX_ATR_SIZE (33) バイト確保されている。
        const MAX_ATR_SIZE: usize = 33;
        let cap = MAX_ATR_SIZE;
        if !atr_length.is_null() {
            unsafe { *atr_length = 0 };
        }
        let mut g = lock();
        let Some(r) = g.as_mut() else { return IFD_COMMUNICATION_ERROR };
        let res = match action {
            IFD_POWER_UP => r.power_up(),
            IFD_RESET => r.reset(),
            IFD_POWER_DOWN => return IFD_SUCCESS,
            _ => return IFD_NOT_SUPPORTED,
        };
        match res {
            Ok(a) => {
                if atr.is_null() || atr_length.is_null() || cap < a.len() {
                    return IFD_COMMUNICATION_ERROR;
                }
                unsafe {
                    std::ptr::copy_nonoverlapping(a.as_ptr(), atr, a.len());
                    *atr_length = a.len() as DWORD;
                }
                got = a.len();
                kind = r.kind_name().unwrap_or("-");
                IFD_SUCCESS
            }
            Err(e) => {
                log_line(&format!("IFDHPowerICC failed: {}", err_kind(&e)));
                err_rc(&e)
            }
        }
    });
    ret("IFDHPowerICC", lun, format!("action={action} atrlen={got} kind={kind}"), rc)
}

#[no_mangle]
pub extern "C" fn IFDHTransmitToICC(
    lun: DWORD, send_pci: ScardIoHeader, tx: PUCHAR, tx_length: DWORD, rx: PUCHAR, rx_length: PDWORD,
    recv_pci: *mut ScardIoHeader,
) -> RESPONSECODE {
    let mut rx_len = 0usize;
    let mut rx_cap = 0usize;
    let mut sw = String::from("----");
    let rc = guarded(|| {
        if rx_length.is_null() {
            return IFD_COMMUNICATION_ERROR;
        }
        let cap = unsafe { *rx_length } as usize;
        rx_cap = cap;
        unsafe { *rx_length = 0 };
        if tx.is_null() || tx_length == 0 || rx.is_null() {
            return IFD_COMMUNICATION_ERROR;
        }
        let apdu = unsafe { std::slice::from_raw_parts(tx, tx_length as usize) }.to_vec();
        let mut g = lock();
        let Some(r) = g.as_mut() else { return IFD_COMMUNICATION_ERROR };
        match r.transmit(&apdu) {
            Ok(resp) => {
                if resp.len() >= 2 {
                    sw = format!("{:02X}{:02X}", resp[resp.len() - 2], resp[resp.len() - 1]);
                }
                if resp.len() > cap {
                    return IFD_COMMUNICATION_ERROR;
                }
                unsafe {
                    std::ptr::copy_nonoverlapping(resp.as_ptr(), rx, resp.len());
                    *rx_length = resp.len() as DWORD;
                    if !recv_pci.is_null() {
                        (*recv_pci).protocol = send_pci.protocol;
                    }
                }
                rx_len = resp.len();
                IFD_SUCCESS
            }
            Err(e) => {
                log_line(&format!("IFDHTransmitToICC failed: {}", err_kind(&e)));
                err_rc(&e)
            }
        }
    });
    ret(
        "IFDHTransmitToICC",
        lun,
        format!("proto={} txlen={tx_length} rxcap={rx_cap} rxlen={rx_len} sw={sw}", send_pci.protocol),
        rc,
    )
}

/// IFD handler v3 の7引数形。v2 形(5引数)で呼ばれても未使用引数は一切参照しない。
#[no_mangle]
pub extern "C" fn IFDHControl(
    lun: DWORD, control_code: DWORD, tx: PUCHAR, tx_length: DWORD, rx: PUCHAR, rx_length: DWORD,
    bytes_returned: PDWORD,
) -> RESPONSECODE {
    let _ = (tx, rx, rx_length);
    if !bytes_returned.is_null() {
        unsafe { *bytes_returned = 0 };
    }
    let rc = if control_code == CONTROL_CODE_KNOWN { IFD_SUCCESS } else { IFD_NOT_SUPPORTED };
    ret("IFDHControl", lun, format!("code=0x{control_code:08x} txlen={tx_length}"), rc)
}

#[no_mangle]
pub extern "C" fn IFDHICCPresence(lun: DWORD) -> RESPONSECODE {
    let mut detail = "";
    let rc = guarded(|| match lock().as_mut() {
        None => {
            detail = "no-channel";
            IFD_COMMUNICATION_ERROR
        }
        Some(r) => match r.presence() {
            Ok(true) => IFD_ICC_PRESENT,
            Ok(false) => IFD_ICC_NOT_PRESENT,
            Err(e) => {
                detail = err_kind(&e);
                IFD_COMMUNICATION_ERROR
            }
        },
    });
    // 状態が変わった時だけ記録する
    if LAST_PRESENCE.swap(rc, Ordering::Relaxed) != rc {
        return ret("IFDHICCPresence", lun, detail.to_string(), rc);
    }
    rc
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null_mut;

    // 機器を開かない状態（チャネル無し）での振る舞いを確かめる。実機の通信は reader のテストと CLI で確認する。

    #[test]
    fn caps_slots() {
        let mut len: u32 = 4;
        let mut v = [0xffu8; 4];
        assert_eq!(IFDHGetCapabilities(0, TAG_IFD_SLOTS_NUMBER, &mut len, v.as_mut_ptr()), IFD_SUCCESS);
        assert_eq!((len, v[0], v[1]), (1, 1, 0xff));
        assert_eq!(IFDHGetCapabilities(0, TAG_IFD_SIMULTANEOUS_ACCESS, &mut len, v.as_mut_ptr()), IFD_SUCCESS);
    }
    #[test]
    fn caps_unknown_and_invalid() {
        let mut len: u32 = 4;
        let mut v = [0u8; 4];
        assert_eq!(IFDHGetCapabilities(0, 0x1234, &mut len, v.as_mut_ptr()), IFD_ERROR_TAG);
        assert_eq!(IFDHGetCapabilities(0, TAG_IFD_ATR, &mut len, v.as_mut_ptr()), IFD_ICC_NOT_PRESENT);
        assert_eq!(IFDHGetCapabilities(0, SCARD_ATTR_ATR_STRING, &mut len, v.as_mut_ptr()), IFD_ICC_NOT_PRESENT);
        assert_eq!(IFDHGetCapabilities(0, TAG_IFD_SLOTS_NUMBER, null_mut(), v.as_mut_ptr()), IFD_COMMUNICATION_ERROR);
        assert_eq!(IFDHGetCapabilities(0, TAG_IFD_SLOTS_NUMBER, &mut len, null_mut()), IFD_COMMUNICATION_ERROR);
        len = 0;
        assert_eq!(IFDHGetCapabilities(0, TAG_IFD_SLOTS_NUMBER, &mut len, v.as_mut_ptr()), IFD_ERROR_INSUFFICIENT_BUFFER);
        assert_eq!(v[0], 0);
    }
    #[test]
    fn no_channel_behaviour() {
        assert_eq!(IFDHICCPresence(0), IFD_COMMUNICATION_ERROR);
        let mut l: u32 = 33;
        let mut b = [0u8; 33];
        assert_eq!(IFDHPowerICC(0, IFD_POWER_UP, b.as_mut_ptr(), &mut l), IFD_COMMUNICATION_ERROR);
        assert_eq!(l, 0);
        let mut rl: u32 = 10;
        let h = ScardIoHeader { protocol: 2, length: 8 };
        let apdu = [0u8, 0xA4, 4, 0];
        assert_eq!(
            IFDHTransmitToICC(0, h, apdu.as_ptr() as PUCHAR, 4, b.as_mut_ptr(), &mut rl, null_mut()),
            IFD_COMMUNICATION_ERROR
        );
        assert_eq!(rl, 0);
        assert_eq!(IFDHCloseChannel(0), IFD_SUCCESS);
    }
    #[test]
    fn control_and_protocol() {
        let mut n: u32 = 99;
        assert_eq!(IFDHControl(0, CONTROL_CODE_KNOWN, null_mut(), 0, null_mut(), 0, &mut n), IFD_SUCCESS);
        assert_eq!(n, 0);
        n = 99;
        assert_eq!(IFDHControl(0, 0x1234, null_mut(), 0, null_mut(), 0, &mut n), IFD_NOT_SUPPORTED);
        assert_eq!(n, 0);
        assert_eq!(IFDHControl(0, 0, null_mut(), 0, null_mut(), 0, null_mut()), IFD_NOT_SUPPORTED);
        assert_eq!(IFDHSetProtocolParameters(0, SCARD_PROTOCOL_T1, 0, 0, 0, 0), IFD_SUCCESS);
        assert_eq!(IFDHSetProtocolParameters(0, 1, 0, 0, 0, 0), IFD_PROTOCOL_NOT_SUPPORTED);
        assert_eq!(IFDHSetCapabilities(0, 1, 0, null_mut()), IFD_ERROR_TAG);
    }
    #[test]
    fn struct_layout() {
        assert_eq!(std::mem::size_of::<ScardIoHeader>(), 8);
        assert_eq!(std::mem::size_of::<DWORD>(), 4);
    }
}
