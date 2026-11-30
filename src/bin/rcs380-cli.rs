//! 確認用 CLI（一般ユーザーで動く）。Type A / Type B（ISO-DEP）と FeliCa。
//!
//! 使い方:
//!   rcs380-cli detect [--show-id]
//!   rcs380-cli apdu [--show-data] [--probes N] <hex> [<hex>...]
//!   rcs380-cli probe                    （A/B: 存在しない AID の SELECT を送り SW だけ表示）
//!   rcs380-cli felica-read --service <hex4> --block <n> [--show-data]
//!   rcs380-cli jpki-cert --save <path>
//!   rcs380-cli watch [--seconds N]
//! 共通: --resend-settings（機器の設定コマンドを RF 送受信のたびに送る）, --wait N（カード待ち秒数。既定 3）

use std::process::ExitCode;
use std::thread::sleep;
use std::time::{Duration, Instant};

use ifd_rcs380::reader::{is_verify_with_data, CardKind, Reader};
use ifd_rcs380::transport::NusbTransport;

type Dev = Reader<NusbTransport>;

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

fn parse_hex(s: &str) -> Result<Vec<u8>, String> {
    let t: String = s.chars().filter(|c| !c.is_whitespace() && *c != ':').collect();
    if t.is_empty() || t.len() % 2 != 0 || !t.is_ascii() {
        return Err(format!("not a hex string: {s:?}"));
    }
    (0..t.len() / 2)
        .map(|i| u8::from_str_radix(&t[2 * i..2 * i + 2], 16).map_err(|_| format!("not a hex string: {s:?}")))
        .collect()
}

struct Opts {
    show_data: bool,
    resend: bool,
    wait: u64,
    seconds: u64,
    probes: u32,
    show_id: bool,
    service: Option<u16>,
    block: Option<u16>,
    save: Option<String>,
    rest: Vec<String>,
}

fn parse_opts(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts { show_data: false, resend: false, wait: 3, seconds: 5, probes: 0, show_id: false, service: None, block: None, save: None, rest: vec![] };
    let mut i = 0;
    let num = |args: &[String], i: usize, name: &str| -> Result<u64, String> {
        args.get(i + 1).and_then(|v| v.parse().ok()).ok_or_else(|| format!("{name} needs a number"))
    };
    while i < args.len() {
        match args[i].as_str() {
            "--show-data" => o.show_data = true,
            "--show-id" => o.show_id = true,
            "--resend-settings" => o.resend = true,
            "--service" => {
                let v = args.get(i + 1).ok_or("--service needs a 4-digit hex")?;
                o.service = Some(u16::from_str_radix(v, 16).map_err(|_| format!("bad --service {v:?}"))?);
                i += 1;
            }
            "--block" => {
                let v = args.get(i + 1).ok_or("--block needs a number")?;
                let n = match v.strip_prefix("0x") {
                    Some(h) => u16::from_str_radix(h, 16),
                    None => v.parse(),
                };
                o.block = Some(n.map_err(|_| format!("bad --block {v:?}"))?);
                i += 1;
            }
            "--wait" => {
                o.wait = num(args, i, "--wait")?;
                i += 1;
            }
            "--seconds" => {
                o.seconds = num(args, i, "--seconds")?;
                i += 1;
            }
            "--probes" => {
                o.probes = num(args, i, "--probes")? as u32;
                i += 1;
            }
            "--save" => {
                o.save = Some(args.get(i + 1).ok_or("--save needs a path")?.clone());
                i += 1;
            }
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            _ => o.rest.push(args[i].clone()),
        }
        i += 1;
    }
    Ok(o)
}

fn open(o: &Opts) -> Result<Dev, String> {
    let t = NusbTransport::open().map_err(|e| format!("cannot open reader: {e}"))?;
    let mut r = Reader::open(t).map_err(|e| format!("reader init failed: {e}"))?;
    r.set_resend_settings(o.resend);
    Ok(r)
}

/// カードが載るまで最大 `wait` 秒待つ。
fn wait_card(r: &mut Dev, wait: u64) -> Result<(), String> {
    let end = Instant::now() + Duration::from_secs(wait);
    loop {
        if r.presence().map_err(|e| format!("presence failed: {e}"))? {
            return Ok(());
        }
        if Instant::now() >= end {
            return Err("no card detected".into());
        }
        sleep(Duration::from_millis(100));
    }
}

fn describe_sw(resp: &[u8]) -> String {
    if resp.len() < 2 {
        return format!("len={} (too short for SW)", resp.len());
    }
    format!("len={} SW={:02X}{:02X}", resp.len(), resp[resp.len() - 2], resp[resp.len() - 1])
}

/// 識別子（UID / PUPI / IDm）。既定は先頭 1 バイト（2 桁）だけ。
fn mask_id(id: &[u8], show: bool) -> String {
    let h = hex(id);
    if show {
        h
    } else {
        format!("{}{}", &h[..2.min(h.len())], "*".repeat(h.len().saturating_sub(2)))
    }
}

fn cmd_detect(o: &Opts) -> Result<(), String> {
    let mut r = open(o)?;
    if let Some(fw) = r.firmware() {
        println!("firmware: {}.{:02x} (estimated from bytes {:02X} {:02X})", fw[1], fw[0], fw[0], fw[1]);
    }
    let res = wait_card(&mut r, o.wait);
    if res.is_ok() {
        println!("type: {}", r.kind_name().unwrap_or("?"));
        println!("ATR: {}", hex(r.atr().unwrap_or(&[])));
        match r.kind() {
            Some(CardKind::A(a)) => {
                println!("UID: {}", mask_id(&a.uid, o.show_id));
                println!("ATQA: {}  SAK: {:02X}", hex(&a.atqa), a.sak);
                println!("FSC: {}  FWI: {}  SFGI: {}", a.ats.fsc(), a.ats.fwi(), a.ats.sfgi());
            }
            Some(CardKind::B(a)) => {
                println!("PUPI: {}", mask_id(&a.pupi, o.show_id));
                println!("AppData: {}", hex(&a.app_data));
                println!("ProtocolInfo: {}", hex(&a.proto_info));
                println!("FSC: {}  FWI: {}  SFGI: {}  CID: {}", a.fsc(), a.fwi(), a.sfgi(), a.cid_supported());
            }
            Some(CardKind::F(f)) => {
                println!("IDm: {}", mask_id(&f.polled.idm, o.show_id));
                println!("SystemCode: {}", hex(&f.polled.system_code));
                println!("PMm[0..2] (IC type): {}", hex(&f.polled.pmm[..2]));
            }
            None => return Err("internal: no card kind".into()),
        }
    }
    r.close();
    res
}

fn transmit_print(r: &mut Dev, apdu: &[u8], show: bool) -> Result<Vec<u8>, String> {
    let resp = r.transmit(apdu).map_err(|e| format!("transmit failed: {e}"))?;
    println!("> len={}", apdu.len());
    println!("< {}", describe_sw(&resp));
    if show {
        println!("  data: {}", hex(&resp));
    }
    Ok(resp)
}

fn cmd_apdu(o: &Opts) -> Result<(), String> {
    if o.rest.is_empty() {
        return Err("apdu needs at least one hex string".into());
    }
    let mut apdus = vec![];
    for s in &o.rest {
        let a = parse_hex(s)?;
        if a.len() < 4 {
            return Err(format!("APDU too short: {s:?}"));
        }
        if is_verify_with_data(&a) {
            return Err("refused: VERIFY (INS=20) with data is not sent by this tool".into());
        }
        apdus.push(a);
    }
    let mut r = open(o)?;
    let res = (|| {
        wait_card(&mut r, o.wait)?;
        for a in &apdus {
            for _ in 0..o.probes {
                if !r.presence().map_err(|e| e.to_string())? {
                    return Err("card disappeared during presence probe".to_string());
                }
            }
            transmit_print(&mut r, a, o.show_data)?;
        }
        Ok(())
    })();
    r.close();
    res
}

/// ISO-DEP のブロック伝送の確認。存在しない AID の SELECT を送り、SW だけ表示する（データは読まない）。
fn cmd_probe(o: &Opts) -> Result<(), String> {
    let mut r = open(o)?;
    let res = (|| {
        wait_card(&mut r, o.wait)?;
        if matches!(r.kind(), Some(CardKind::F(_))) {
            return Err("probe is for ISO-DEP (Type A/B) cards; use felica-read for FeliCa".to_string());
        }
        println!("type: {}", r.kind_name().unwrap_or("?"));
        transmit_print(&mut r, &[0x00, 0xA4, 0x04, 0x00, 0x05, 0xF0, 0x00, 0x00, 0x00, 0x01], false)?;
        Ok(())
    })();
    r.close();
    res
}

/// FeliCa の 1 ブロック読み出し（FF A4 → FF B0）。書き込みは行わない。
fn cmd_felica_read(o: &Opts) -> Result<(), String> {
    let service = o.service.ok_or("felica-read needs --service <hex4>")?;
    let block = o.block.ok_or("felica-read needs --block <n>")?;
    let mut r = open(o)?;
    let res = (|| {
        wait_card(&mut r, o.wait)?;
        if !matches!(r.kind(), Some(CardKind::F(_))) {
            return Err(format!("not a FeliCa card (type {})", r.kind_name().unwrap_or("?")));
        }
        // サービスコードは下位バイトから送る
        let sel = [0xFF, 0xA4, 0x00, 0x01, 0x02, service as u8, (service >> 8) as u8];
        let resp = r.transmit(&sel).map_err(|e| format!("select service failed: {e}"))?;
        println!("select service: {}", describe_sw(&resp));
        if resp != [0x90, 0x00] {
            return Err("service selection failed".into());
        }
        let rd = [0xFF, 0xB0, (block >> 8) as u8, block as u8, 0x10];
        let resp = r.transmit(&rd).map_err(|e| format!("read failed: {e}"))?;
        let ok = resp.len() == 18 && resp[16..] == [0x90, 0x00];
        println!("read block: {} ({})", if ok { "OK" } else { "FAILED" }, describe_sw(&resp));
        if ok && o.show_data {
            println!("  data: {}", hex(&resp[..16]));
        }
        if ok {
            Ok(())
        } else {
            Err("block read failed".into())
        }
    })();
    r.close();
    res
}

fn cmd_jpki_cert(o: &Opts) -> Result<(), String> {
    let path = o.save.as_deref().ok_or("jpki-cert needs --save <path>")?;
    let mut r = open(o)?;
    let res = (|| -> Result<Vec<u8>, String> {
        wait_card(&mut r, o.wait)?;
        let ok = |resp: Vec<u8>, what: &str| -> Result<Vec<u8>, String> {
            if resp.len() >= 2 && resp[resp.len() - 2..] == [0x90, 0x00] {
                Ok(resp[..resp.len() - 2].to_vec())
            } else {
                Err(format!("{what}: {}", describe_sw(&resp)))
            }
        };
        let tx = |r: &mut Dev, apdu: &[u8], what: &str| -> Result<Vec<u8>, String> {
            let resp = r.transmit(apdu).map_err(|e| format!("{what}: {e}"))?;
            ok(resp, what)
        };
        tx(
            &mut r,
            &[0x00, 0xA4, 0x04, 0x0C, 0x0A, 0xD3, 0x92, 0xF0, 0x00, 0x26, 0x01, 0x00, 0x00, 0x00, 0x01],
            "SELECT AP",
        )?;
        tx(&mut r, &[0x00, 0xA4, 0x02, 0x0C, 0x02, 0x00, 0x0A], "SELECT EF")?;
        let head = tx(&mut r, &[0x00, 0xB0, 0x00, 0x00, 0x04], "READ BINARY head")?;
        if head.len() != 4 || head[0] != 0x30 || head[1] != 0x82 {
            return Err("unexpected DER header".into());
        }
        let total = 4 + ((head[2] as usize) << 8 | head[3] as usize);
        if total > 0x7FFF {
            return Err(format!("certificate length {total} not supported"));
        }
        let mut data = head;
        while data.len() < total {
            let off = data.len();
            let le = (total - off).min(200);
            let apdu = [0x00, 0xB0, (off >> 8) as u8, off as u8, le as u8];
            let chunk = tx(&mut r, &apdu, "READ BINARY")?;
            if chunk.is_empty() {
                return Err("READ BINARY returned no data".into());
            }
            data.extend_from_slice(&chunk);
        }
        data.truncate(total);
        Ok(data)
    })();
    r.close();
    let data = res?;
    std::fs::write(path, &data).map_err(|e| format!("cannot write {path}: {e}"))?;
    println!("saved {} bytes", data.len());
    Ok(())
}

fn cmd_watch(o: &Opts) -> Result<(), String> {
    let mut r = open(o)?;
    let start = Instant::now();
    let end = start + Duration::from_secs(o.seconds);
    let mut last: Option<Option<&'static str>> = None;
    let mut polls = 0u32;
    let res = loop {
        match r.presence() {
            Ok(p) => {
                polls += 1;
                let now = if p { r.kind_name() } else { None };
                if last != Some(now) {
                    match now {
                        Some(k) => println!("[{:5.2}s] card PRESENT (type {k})", start.elapsed().as_secs_f32()),
                        None => println!("[{:5.2}s] card ABSENT", start.elapsed().as_secs_f32()),
                    }
                    last = Some(now);
                }
            }
            Err(e) => break Err(format!("presence failed: {e}")),
        }
        if Instant::now() >= end {
            break Ok(());
        }
        sleep(Duration::from_millis(300));
    };
    println!("polls: {polls}");
    r.close();
    res
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((cmd, rest)) = args.split_first() else {
        eprintln!("usage: rcs380-cli <detect|apdu|probe|felica-read|jpki-cert|watch> [options]");
        return ExitCode::from(2);
    };
    let o = match parse_opts(rest) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let res = match cmd.as_str() {
        "detect" => cmd_detect(&o),
        "apdu" => cmd_apdu(&o),
        "probe" => cmd_probe(&o),
        "felica-read" => cmd_felica_read(&o),
        "jpki-cert" => cmd_jpki_cert(&o),
        "watch" => cmd_watch(&o),
        other => Err(format!("unknown command {other:?}")),
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
