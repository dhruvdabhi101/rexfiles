//! Inline images through the Kitty graphics protocol, which Rex terminals support.
use base64::Engine;
use crossterm::{cursor::MoveTo, queue};
use ratatui::layout::Rect;
use std::io::{Result, Write};

/// Pixel size of one cell, from the terminal, or a guess when it doesn't say.
pub fn cell_px() -> (u32, u32) {
    match crossterm::terminal::window_size() {
        Ok(s) if s.width > 0 && s.height > 0 && s.columns > 0 && s.rows > 0 => (
            (s.width as u32 / s.columns as u32).max(1),
            (s.height as u32 / s.rows as u32).max(1),
        ),
        _ => (8, 16),
    }
}

/// Sends a PNG and shows it in `area`, scaled to fit, without moving text around it.
pub fn show(out: &mut impl Write, id: u32, png: &[u8], size: (u32, u32), area: Rect) -> Result<()> {
    let (cw, ch) = cell_px();
    let (w, h) = (size.0.div_ceil(cw), size.1.div_ceil(ch));
    // Name only the limiting side in cells; the terminal keeps the aspect ratio.
    let fit = if w >= area.width as u32 {
        format!(",c={}", area.width)
    } else if h >= area.height as u32 {
        format!(",r={}", area.height)
    } else {
        String::new()
    };
    let x = area.x + area.width.saturating_sub(w as u16) / 2;
    queue!(out, MoveTo(x, area.y))?;
    let data = base64::engine::general_purpose::STANDARD.encode(png);
    let mut chunks = data.as_bytes().chunks(4096).peekable();
    let mut head = format!("a=T,f=100,t=d,i={id},p=1,q=2,C=1{fit},");
    while let Some(c) = chunks.next() {
        write!(out, "\x1b_G{head}m={};", chunks.peek().is_some() as u8)?;
        out.write_all(c)?;
        out.write_all(b"\x1b\\")?;
        head = "q=2,".into();
    }
    Ok(())
}

pub fn hide(out: &mut impl Write, id: u32) -> Result<()> {
    write!(out, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\")
}

/// Asks the terminal for its background colour. Gives up quickly if it doesn't answer.
pub fn background() -> Option<(u8, u8, u8)> {
    crossterm::terminal::enable_raw_mode().ok()?;
    let mut out = std::io::stdout();
    // Every terminal answers the second question, so there's no wait when the first is ignored.
    let _ = out.write_all(b"\x1b]11;?\x1b\\\x1b[c").and_then(|_| out.flush());
    let mut got = vec![];
    let start = std::time::Instant::now();
    while start.elapsed().as_millis() < 300 {
        let mut p = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
        let mut buf = [0u8; 256];
        // SAFETY: `p` and `buf` are valid for the lengths passed, and outlive the calls.
        let n = unsafe {
            if libc::poll(&mut p, 1, 50) <= 0 {
                continue;
            }
            libc::read(0, buf.as_mut_ptr().cast(), buf.len())
        };
        if n <= 0 {
            break;
        }
        got.extend_from_slice(&buf[..n as usize]);
        if got.windows(3).any(|w| w == b"\x1b[?") && got.ends_with(b"c") {
            break;
        }
    }
    let _ = crossterm::terminal::disable_raw_mode();
    let s = String::from_utf8_lossy(&got);
    let mut parts = s.split_once("rgb:")?.1.split(['/', '\x1b', '\x07']);
    let mut next = || u8::from_str_radix(parts.next()?.get(..2)?, 16).ok();
    Some((next()?, next()?, next()?))
}
