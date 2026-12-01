use std::fmt::Display;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use qrcode::QrCode;
use qrcode::render::{svg, unicode};
use serde::Serialize;

pub const ZEC_DECIMALS: u32 = 8;
pub const USD_DECIMALS: u32 = 6;

pub struct Ask {
    pub amount: Option<String>,
    pub wait: bool,
    pub qr: Option<PathBuf>,
}

pub fn out<T: Serialize + Display>(json: bool, value: T) -> Result<()> {
    match json {
        true => println!("{}", serde_json::to_string_pretty(&value)?),
        false => println!("{value}"),
    }
    Ok(())
}

pub fn link(uri: &str, qr: Option<&Path>, json: bool) -> Result<()> {
    let code = QrCode::new(uri.as_bytes()).context("encoding the QR code")?;
    if let Some(path) = qr {
        let image = code.render::<svg::Color>().min_dimensions(256, 256).build();
        std::fs::write(path, image).with_context(|| format!("writing {}", path.display()))?;
    }
    if !json && std::io::stderr().is_terminal() {
        let art = code
            .render::<unicode::Dense1x2>()
            .dark_color(unicode::Dense1x2::Light)
            .light_color(unicode::Dense1x2::Dark)
            .build();
        eprintln!("{art}");
    }
    eprintln!("{uri}");
    Ok(())
}

pub fn parse_amount(text: &str, decimals: u32) -> Result<u128> {
    let (whole, fraction) = text.trim().split_once('.').unwrap_or((text.trim(), ""));
    ensure!(
        !(whole.is_empty() && fraction.is_empty())
            && whole
                .bytes()
                .chain(fraction.bytes())
                .all(|b| b.is_ascii_digit()),
        "{text} is not an amount"
    );
    if fraction.len() > decimals as usize {
        bail!("{text} has more than {decimals} decimals");
    }
    let scale = 10u128.pow(decimals);
    let whole: u128 = match whole {
        "" => 0,
        whole => whole.parse().context("amount too large")?,
    };
    let fraction: u128 = match fraction {
        "" => 0,
        fraction => fraction.parse::<u128>()? * 10u128.pow(decimals - fraction.len() as u32),
    };
    whole
        .checked_mul(scale)
        .and_then(|units| units.checked_add(fraction))
        .context("amount too large")
}

pub fn amount(units: u128, decimals: u32) -> String {
    let scale = 10u128.pow(decimals);
    let fraction = format!("{:0width$}", units % scale, width = decimals as usize);
    match fraction.trim_end_matches('0') {
        "" => (units / scale).to_string(),
        fraction => format!("{}.{fraction}", units / scale),
    }
}

pub fn zec(zatoshis: u64) -> String {
    format!("{} ZEC", amount(zatoshis.into(), ZEC_DECIMALS))
}

pub fn usd(units: u128) -> String {
    format!("{} USD", amount(units, USD_DECIMALS))
}

pub fn when(unix: u64, now: u64) -> String {
    let (later, gap) = match unix >= now {
        true => (true, unix - now),
        false => (false, now - unix),
    };
    let span = match gap {
        0..60 => format!("{gap} s"),
        60..3600 => format!("{} min", gap / 60),
        _ => format!("{} h {} min", gap / 3600, gap % 3600 / 60),
    };
    match later {
        true => format!("in {span}"),
        false => format!("{span} ago"),
    }
}
