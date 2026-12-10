//! Animated startup mark: the app icon's "scatter ∞" drawn in dots.
//!
//! The icon (`assets/macos/looper-icon.svg`) is visualizer dots laid along a
//! lemniscate with a gradient running around the curve. Here the same curve is
//! a fixed dot bitmap, and each dot knows where it sits along the loop, so:
//!
//! - determinate progress fills the loop in, dot by dot, starting at the
//!   center crossing — the splash tracks the buffer;
//! - unknown progress sends a comet around the loop;
//! - at 100% every dot is lit in its gradient color.
//!
//! Rendering is a pure function of `frame_count` and the download `fraction`,
//! so it has no state of its own.

use std::f32::consts::{FRAC_PI_2, TAU};
use std::sync::OnceLock;

use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};

/// The lemniscate sampled at terminal-cell resolution (cells are ~2:1, so
/// horizontal neighbors sit two columns apart). `#` is a dot.
const MARK: [&str; 7] = [
    "    # # # # #               # # # # #    ",
    "  #           # #       # #           #  ",
    "#                 #   #                 #",
    "#                   #                   #",
    "#                 #   #                 #",
    "  #           # #       # #           #  ",
    "    # # # # #               # # # # #    ",
];

const WORDMARK: &str = "l o o p e r";

/// Gradient stops around the curve, copied from the icon. Index `i` is the
/// color at curve parameter `t = i·π/4`: `t = 0` is the right tip, `π/2` the
/// center heading up-left, `π` the left tip, `3π/2` the center heading up-right.
const STOPS: [(u8, u8, u8); 9] = [
    (0xeb, 0x6f, 0x92),
    (0xf8, 0x8e, 0x74),
    (0xff, 0xab, 0x61),
    (0xff, 0xc6, 0x5a),
    (0xce, 0xcc, 0x99),
    (0x9a, 0xd0, 0xd2),
    (0x83, 0xd8, 0x79),
    (0xb9, 0x9e, 0x75),
    (0xeb, 0x6f, 0x92),
];

/// How much of the loop (as a fraction) a just-lit dot stays white-hot.
const FLASH_WINDOW: f32 = 0.04;
/// Comet length, as a fraction of the loop.
const COMET_TAIL: f32 = 0.3;
/// Loops per frame for the comet (~2.5s per lap at the ~30ms frame tick).
const COMET_SPEED: f32 = 1.0 / 80.0;
/// Brightness of a dot the fill or comet hasn't reached.
const UNLIT: f32 = 0.22;

/// Build the mark plus wordmark as ratatui lines for a centered `Paragraph`.
///
/// `fraction` is buffer/download progress in `0.0..=1.0`; `None` means the
/// length is unknown.
pub fn loop_mark(frame_count: u64, fraction: Option<f64>) -> Vec<Line<'static>> {
    let order = fill_order();
    let mut lines: Vec<Line<'static>> = MARK
        .iter()
        .enumerate()
        .map(|(row, pattern)| {
            let spans = pattern
                .bytes()
                .enumerate()
                .map(|(col, b)| {
                    if b == b'#' {
                        dot_span(order[row][col], frame_count, fraction)
                    } else {
                        Span::raw(" ")
                    }
                })
                .collect::<Vec<_>>();
            Line::from(spans)
        })
        .collect();
    lines.push(Line::from(""));
    lines.push(wordmark());
    lines
}

fn dot_span(key: f32, frame: u64, fraction: Option<f64>) -> Span<'static> {
    let base = curve_color(key);
    match fraction {
        Some(p) => {
            let p = p.clamp(0.0, 1.0) as f32;
            if p >= 1.0 || key < p - FLASH_WINDOW {
                lit(base, 1.0)
            } else if key < p {
                lit((255, 246, 230), 1.0)
            } else {
                dim(base)
            }
        }
        None => {
            let head = (frame as f32 * COMET_SPEED).fract();
            let behind = (head - key).rem_euclid(1.0);
            if behind < COMET_TAIL {
                lit(base, 1.0 - behind / COMET_TAIL * (1.0 - UNLIT))
            } else {
                dim(base)
            }
        }
    }
}

fn lit(rgb: (u8, u8, u8), brightness: f32) -> Span<'static> {
    Span::styled(
        "●",
        Style::default()
            .fg(scale(rgb, brightness))
            .add_modifier(Modifier::BOLD),
    )
}

fn dim(rgb: (u8, u8, u8)) -> Span<'static> {
    Span::styled("•", Style::default().fg(scale(rgb, UNLIT)))
}

fn wordmark() -> Line<'static> {
    let n = WORDMARK.chars().count();
    let spans = WORDMARK
        .chars()
        .enumerate()
        .map(|(i, c)| {
            // Sweep the top half of the loop's palette: gold → amber → pink.
            let key = 0.25 - 0.25 * i as f32 / (n - 1) as f32;
            Span::styled(
                c.to_string(),
                Style::default()
                    .fg(scale(curve_color(key), 1.0))
                    .add_modifier(Modifier::BOLD),
            )
        })
        .collect::<Vec<_>>();
    Line::from(spans)
}

/// Color at a fill-order position (`0.0..1.0`, starting at the center crossing).
fn curve_color(key: f32) -> (u8, u8, u8) {
    let t = (key * TAU + FRAC_PI_2).rem_euclid(TAU);
    let pos = t / TAU * (STOPS.len() - 1) as f32;
    let i = (pos as usize).min(STOPS.len() - 2);
    let f = pos - i as f32;
    let (a, b) = (STOPS[i], STOPS[i + 1]);
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * f).round() as u8;
    (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

fn scale((r, g, b): (u8, u8, u8), k: f32) -> Color {
    let s = |c: u8| (c as f32 * k).round() as u8;
    Color::Rgb(s(r), s(g), s(b))
}

/// Each dot's position along the loop, in `0.0..1.0`, starting at the center
/// crossing and heading up-left. Found by matching the dot to the nearest
/// point of the lemniscate `x = cos t / (1 + sin²t)`, `y = sin t cos t / (1 + sin²t)`.
fn fill_order() -> &'static [[f32; 41]; 7] {
    static ORDER: OnceLock<[[f32; 41]; 7]> = OnceLock::new();
    ORDER.get_or_init(|| {
        const SAMPLES: usize = 2048;
        const Y_MAX: f32 = 0.353_553_4; // max |y| of the lemniscate (1/(2√2))
        let curve: Vec<(f32, f32, f32)> = (0..SAMPLES)
            .map(|i| {
                let t = TAU * i as f32 / SAMPLES as f32;
                let d = 1.0 + t.sin().powi(2);
                (t, t.cos() / d, t.sin() * t.cos() / d)
            })
            .collect();
        let mut order = [[0.0; 41]; 7];
        let (w, h) = (MARK[0].len() as f32 - 1.0, MARK.len() as f32 - 1.0);
        for (row, pattern) in MARK.iter().enumerate() {
            for (col, b) in pattern.bytes().enumerate() {
                if b != b'#' {
                    continue;
                }
                let x = col as f32 / w * 2.0 - 1.0;
                let y = (row as f32 / h * 2.0 - 1.0) * Y_MAX;
                // Scale y up so both axes weigh the same in the distance.
                let (t, _, _) = curve
                    .iter()
                    .copied()
                    .min_by(|a, b| {
                        let da = (a.1 - x).powi(2) + ((a.2 - y) / Y_MAX).powi(2);
                        let db = (b.1 - x).powi(2) + ((b.2 - y) / Y_MAX).powi(2);
                        da.total_cmp(&db)
                    })
                    .unwrap();
                order[row][col] = (t - FRAC_PI_2).rem_euclid(TAU) / TAU;
            }
        }
        // The curve crosses the center twice; the fill starts there.
        order[MARK.len() / 2][MARK[0].len() / 2] = 0.0;
        order
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row_text(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn mark_rows_share_one_width() {
        for row in MARK {
            assert_eq!(row.len(), MARK[0].len());
        }
        assert_eq!(fill_order()[0].len(), MARK[0].len());
        assert_eq!(fill_order().len(), MARK.len());
    }

    #[test]
    fn mark_is_mirror_symmetric() {
        for row in MARK {
            assert_eq!(row, row.chars().rev().collect::<String>());
        }
        for i in 0..MARK.len() {
            assert_eq!(MARK[i], MARK[MARK.len() - 1 - i]);
        }
    }

    #[test]
    fn complete_progress_lights_every_dot() {
        let lines = loop_mark(0, Some(1.0));
        for (line, pattern) in lines.iter().zip(MARK) {
            let expected: String = pattern
                .chars()
                .map(|c| if c == '#' { '●' } else { ' ' })
                .collect();
            assert_eq!(row_text(line), expected);
        }
        assert_eq!(row_text(lines.last().unwrap()), WORDMARK);
    }

    #[test]
    fn zero_progress_lights_nothing() {
        let lines = loop_mark(7, Some(0.0));
        for line in &lines[..MARK.len()] {
            assert!(!row_text(line).contains('●'));
        }
    }

    #[test]
    fn half_progress_lights_about_half_the_dots() {
        let lines = loop_mark(0, Some(0.5));
        let count = |c: char| -> usize {
            lines[..MARK.len()]
                .iter()
                .map(|l| row_text(l).chars().filter(|&x| x == c).count())
                .sum()
        };
        let (lit, unlit) = (count('●'), count('•'));
        let total = lit + unlit;
        assert!(lit * 10 >= total * 4 && lit * 10 <= total * 6, "{}/{}", lit, total);
    }

    #[test]
    fn fill_starts_at_the_center_crossing() {
        let order = fill_order();
        let first = MARK
            .iter()
            .enumerate()
            .flat_map(|(r, p)| p.bytes().enumerate().map(move |(c, b)| (r, c, b)))
            .filter(|&(_, _, b)| b == b'#')
            .min_by(|a, b| order[a.0][a.1].total_cmp(&order[b.0][b.1]))
            .unwrap();
        assert_eq!((first.0, first.1), (3, 20));
    }

    #[test]
    fn comet_lights_a_partial_arc() {
        let lines = loop_mark(10, None);
        let lit: usize = lines[..MARK.len()]
            .iter()
            .map(|l| row_text(l).chars().filter(|&c| c == '●').count())
            .sum();
        let dots: usize = MARK.iter().map(|r| r.matches('#').count()).sum();
        assert!(lit > 0 && lit < dots, "{}/{}", lit, dots);
    }
}
