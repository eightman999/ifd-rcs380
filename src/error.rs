//! 共通のエラー型。

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// USB 読み出しのタイムアウト
    Timeout,
    /// カードが RF タイムアウト（機器の状態値 0x80）
    NoResponse,
    /// 機器が返した上記以外の RF 状態値（意味は未確定）
    Rf(u32),
    /// USB 層の失敗
    Usb(String),
    /// フレームの形式・チェックサム違反
    Frame(String),
    /// 機器の応答が想定外
    Device(String),
    /// ISO/IEC 14443-4 / ATQB などカード側プロトコル違反
    Protocol(String),
    /// カードが居ない
    NoCard,
    /// 呼び出し側の引数が不正
    InvalidInput(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Timeout => write!(f, "USB read timeout"),
            Error::NoResponse => write!(f, "no response from card (RF timeout)"),
            Error::Rf(s) => write!(f, "RF status 0x{s:08x}"),
            Error::Usb(m) => write!(f, "USB: {m}"),
            Error::Frame(m) => write!(f, "frame: {m}"),
            Error::Device(m) => write!(f, "device: {m}"),
            Error::Protocol(m) => write!(f, "protocol: {m}"),
            Error::NoCard => write!(f, "no card"),
            Error::InvalidInput(m) => write!(f, "invalid input: {m}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
