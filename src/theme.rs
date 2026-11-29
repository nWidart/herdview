//! Colors. One palette in truecolor, a 16-color fallback, and plain text
//! when `NO_COLOR` is set.

use std::sync::OnceLock;

use ratatui::style::{Color, Modifier, Style};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Truecolor,
    Ansi16,
    Plain,
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        // Tests render the truecolor palette, for the README screenshot.
        if cfg!(test) {
            return Mode::Truecolor;
        }
        if std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty()) {
            return Mode::Plain;
        }
        let colorterm = std::env::var("COLORTERM").unwrap_or_default();
        if colorterm.contains("truecolor") || colorterm.contains("24bit") {
            Mode::Truecolor
        } else {
            Mode::Ansi16
        }
    })
}

const fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

fn pick(truecolor: u32, ansi: Color) -> Color {
    match mode() {
        Mode::Truecolor => rgb(truecolor),
        Mode::Ansi16 => ansi,
        Mode::Plain => Color::Reset,
    }
}

pub fn border() -> Color {
    pick(0x3b4261, Color::DarkGray)
}

pub fn title() -> Color {
    pick(0xc0caf5, Color::White)
}

pub fn dim() -> Color {
    pick(0x565f89, Color::DarkGray)
}

pub fn hotkey() -> Color {
    pick(0xf7768e, Color::LightRed)
}

pub fn accent() -> Color {
    pick(0x7aa2f7, Color::Cyan)
}

pub fn good() -> Color {
    pick(0x9ece6a, Color::Green)
}

pub fn warn() -> Color {
    pick(0xe0af68, Color::Yellow)
}

pub fn bad() -> Color {
    pick(0xf7768e, Color::Red)
}

pub fn wait() -> Color {
    pick(0xbb9af7, Color::Magenta)
}

/// The selected table row: a tinted background, or reversed video where
/// a background tint would not show.
pub fn selected() -> Style {
    match mode() {
        Mode::Truecolor => Style::new().bg(rgb(0x283457)).add_modifier(Modifier::BOLD),
        Mode::Ansi16 | Mode::Plain => Style::new().add_modifier(Modifier::REVERSED),
    }
}

pub fn kind(kind: &str) -> Color {
    match kind {
        "claude" => pick(0xff9e64, Color::LightRed),
        "codex" => pick(0x7dcfff, Color::Cyan),
        _ => title(),
    }
}

/// A stable color per project name, so a project reads the same everywhere.
pub fn project(name: &str) -> Color {
    const HUES: [(u32, Color); 6] = [
        (0x7aa2f7, Color::Blue),
        (0x73daca, Color::Cyan),
        (0xe0af68, Color::Yellow),
        (0xbb9af7, Color::Magenta),
        (0x7dcfff, Color::LightCyan),
        (0x9ece6a, Color::Green),
    ];
    // FNV-1a: stable across runs, unlike the std hasher.
    let hash = name.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    let (truecolor, ansi) = HUES[hash as usize % HUES.len()];
    pick(truecolor, ansi)
}

fn ramp(stops: &[u32], ratio: f64) -> Color {
    let ratio = ratio.clamp(0.0, 1.0) * (stops.len() - 1) as f64;
    let index = (ratio.floor() as usize).min(stops.len() - 2);
    let t = ratio - index as f64;
    let channel = |shift: u32| {
        let (a, b) = (
            f64::from((stops[index] >> shift) & 0xff),
            f64::from((stops[index + 1] >> shift) & 0xff),
        );
        (a + (b - a) * t).round() as u8
    };
    Color::Rgb(channel(16), channel(8), channel(0))
}

/// Load color, green through amber to red, for a ratio from 0 to 1.
pub fn heat(ratio: f64) -> Color {
    match mode() {
        Mode::Truecolor => ramp(&[0x9ece6a, 0xe0af68, 0xff9e64, 0xf7768e], ratio),
        Mode::Ansi16 if ratio < 0.4 => Color::Green,
        Mode::Ansi16 if ratio < 0.7 => Color::Yellow,
        Mode::Ansi16 if ratio < 0.9 => Color::LightRed,
        Mode::Ansi16 => Color::Red,
        Mode::Plain => Color::Reset,
    }
}

/// Memory color, cyan through blue to violet, for a ratio from 0 to 1.
pub fn cool(ratio: f64) -> Color {
    match mode() {
        Mode::Truecolor => ramp(&[0x7dcfff, 0x7aa2f7, 0xbb9af7], ratio),
        Mode::Ansi16 if ratio < 0.5 => Color::Cyan,
        Mode::Ansi16 if ratio < 0.8 => Color::Blue,
        Mode::Ansi16 => Color::Magenta,
        Mode::Plain => Color::Reset,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ramp_hits_its_end_stops() {
        assert_eq!(heat(0.0), rgb(0x9ece6a));
        assert_eq!(heat(1.0), rgb(0xf7768e));
        assert_eq!(heat(7.0), rgb(0xf7768e));
    }
}
