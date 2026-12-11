//! Visualizer color schemes sampled from album artwork, CarPlay-style.
//!
//! A [`Palette`] is five gradient stops running bass → treble. The default is
//! looper's own warm-to-cool sweep; [`Palette::from_image`] replaces it with
//! the cover's dominant hues, lifted so they stay visible on a dark terminal.

use image::DynamicImage;
use ratatui::style::Color;

pub type Rgb = (u8, u8, u8);

const STOPS: usize = 5;
/// Hue buckets of 15° each.
const HUE_BINS: usize = 24;
/// Two picked colors must sit at least this far apart on the hue wheel.
const MIN_HUE_GAP: f32 = 40.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    stops: [Rgb; STOPS],
}

impl Default for Palette {
    /// Pink (bass) → amber → yellow → lime → cyan (treble).
    fn default() -> Self {
        Self {
            stops: [
                (255, 80, 130),
                (255, 150, 50),
                (220, 210, 60),
                (120, 220, 80),
                (80, 200, 210),
            ],
        }
    }
}

impl Palette {
    /// Dominant chromatic colors of `img`, or `None` when the cover is
    /// effectively grayscale and the default gradient should stay.
    pub fn from_image(img: &DynamicImage) -> Option<Self> {
        let small = img.thumbnail(48, 48).to_rgba8();

        let mut weight = [0.0f32; HUE_BINS];
        let mut sum = [(0.0f32, 0.0f32, 0.0f32); HUE_BINS];
        let mut pixels = 0usize;
        let mut colored = 0usize;
        for px in small.pixels() {
            let [r, g, b, a] = px.0;
            if a < 128 {
                continue;
            }
            pixels += 1;
            // Chroma, not HSL saturation: a near-black navy has high
            // saturation but almost no visible color.
            let chroma = (r.max(g).max(b) - r.min(g).min(b)) as f32 / 255.0;
            if chroma < 0.15 {
                continue;
            }
            colored += 1;
            // Vivid accents outrank large dull areas.
            let w = chroma * chroma;
            let (h, _, _) = rgb_to_hsl((r, g, b));
            let bin = ((h / 360.0) * HUE_BINS as f32) as usize % HUE_BINS;
            weight[bin] += w;
            sum[bin].0 += r as f32 * w;
            sum[bin].1 += g as f32 * w;
            sum[bin].2 += b as f32 * w;
        }

        // A small vivid subject on a dark field still counts; a cover that's
        // gray nearly everywhere keeps the default gradient.
        if colored == 0 || colored * 50 < pixels {
            return None;
        }

        let mut bins: Vec<usize> = (0..HUE_BINS).filter(|&i| weight[i] > 0.0).collect();
        bins.sort_by(|&a, &b| weight[b].total_cmp(&weight[a]));
        let floor = weight[bins[0]] * 0.1;

        let mut picked: Vec<(f32, f32, f32)> = Vec::new();
        for bin in bins {
            if weight[bin] < floor || picked.len() == STOPS {
                break;
            }
            let w = weight[bin];
            let avg = (sum[bin].0 / w, sum[bin].1 / w, sum[bin].2 / w);
            let hsl = rgb_to_hsl((avg.0 as u8, avg.1 as u8, avg.2 as u8));
            if picked
                .iter()
                .all(|p| hue_distance(p.0, hsl.0) >= MIN_HUE_GAP)
            {
                picked.push(hsl);
            }
        }

        let colors: Vec<Rgb> = if picked.len() == 1 {
            // One-hue cover: a lightness ramp of that hue keeps the bass/treble
            // gradient without inventing colors the art doesn't have.
            let (h, s, _) = picked[0];
            [0.55, 0.65, 0.75]
                .iter()
                .map(|&l| hsl_to_rgb((h, s.max(0.55), l)))
                .collect()
        } else {
            picked.sort_by(|a, b| a.0.total_cmp(&b.0));
            // Start just after the widest hue gap, so each neighbor pair blends
            // the short way round and the sweep never doubles back on itself.
            let n = picked.len();
            let gap_after = |i: usize| (picked[(i + 1) % n].0 - picked[i].0).rem_euclid(360.0);
            let widest = (0..n)
                .max_by(|&a, &b| gap_after(a).total_cmp(&gap_after(b)))
                .unwrap();
            picked.rotate_left((widest + 1) % n);
            picked
                .iter()
                .map(|&(h, s, l)| hsl_to_rgb((h, s.max(0.55), l.clamp(0.55, 0.72))))
                .collect()
        };

        let mut stops = [(0, 0, 0); STOPS];
        for (i, stop) in stops.iter_mut().enumerate() {
            *stop = sample(&colors, i as f32 / (STOPS - 1) as f32, lerp_hsl);
        }
        Some(Self { stops })
    }

    /// Color at `t` along the gradient: 0.0 = bass, 1.0 = treble.
    pub fn color_at(&self, t: f32) -> Color {
        let (r, g, b) = sample(&self.stops, t, lerp_rgb);
        Color::Rgb(r, g, b)
    }

    /// Blend from `self` toward `to`; `t` = 0.0 is `self`, 1.0 is `to`.
    pub fn mix(&self, to: &Palette, t: f32) -> Palette {
        let mut stops = self.stops;
        for (stop, target) in stops.iter_mut().zip(to.stops) {
            *stop = lerp_rgb(*stop, target, t);
        }
        Palette { stops }
    }
}

/// Interpolation through `colors`, evenly spaced over `t` in 0..=1.
fn sample(colors: &[Rgb], t: f32, lerp: fn(Rgb, Rgb, f32) -> Rgb) -> Rgb {
    if colors.len() == 1 {
        return colors[0];
    }
    let scaled = t.clamp(0.0, 1.0) * (colors.len() - 1) as f32;
    let lo = scaled.floor() as usize;
    let hi = (lo + 1).min(colors.len() - 1);
    lerp(colors[lo], colors[hi], scaled - lo as f32)
}

fn lerp_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    let ch = |x: u8, y: u8| (x as f32 + t * (y as f32 - x as f32)).round() as u8;
    (ch(a.0, b.0), ch(a.1, b.1), ch(a.2, b.2))
}

/// Blend around the hue wheel (the short way) rather than through RGB, so
/// red → blue passes a bright magenta instead of a dark, muddy purple.
fn lerp_hsl(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    let (ha, sa, la) = rgb_to_hsl(a);
    let (hb, sb, lb) = rgb_to_hsl(b);
    let mut dh = (hb - ha).rem_euclid(360.0);
    if dh > 180.0 {
        dh -= 360.0;
    }
    hsl_to_rgb((ha + t * dh, sa + t * (sb - sa), la + t * (lb - la)))
}

fn hue_distance(a: f32, b: f32) -> f32 {
    let d = (a - b).abs() % 360.0;
    d.min(360.0 - d)
}

/// (hue 0..360, saturation 0..1, lightness 0..1)
fn rgb_to_hsl((r, g, b): Rgb) -> (f32, f32, f32) {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d == 0.0 {
        return (0.0, 0.0, l);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, s, l)
}

fn hsl_to_rgb((h, s, l): (f32, f32, f32)) -> Rgb {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s.min(1.0);
    let hp = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let to_u8 = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    (to_u8(r), to_u8(g), to_u8(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    /// Image split into vertical stripes of the given colors.
    fn stripes(colors: &[Rgb]) -> DynamicImage {
        let w = 60u32;
        let img = RgbaImage::from_fn(w, 60, |x, _| {
            let (r, g, b) = colors[(x as usize * colors.len()) / w as usize];
            Rgba([r, g, b, 255])
        });
        DynamicImage::ImageRgba8(img)
    }

    fn hue_of(c: Rgb) -> f32 {
        rgb_to_hsl(c).0
    }

    #[test]
    fn grayscale_cover_keeps_default() {
        let img = stripes(&[(0, 0, 0), (128, 128, 128), (250, 250, 250)]);
        assert_eq!(Palette::from_image(&img), None);
    }

    #[test]
    fn two_hues_span_the_gradient_the_short_way() {
        let img = stripes(&[(30, 60, 220), (220, 40, 40)]);
        let p = Palette::from_image(&img).unwrap();
        let mut ends = [hue_of(p.stops[0]), hue_of(p.stops[STOPS - 1])];
        ends.sort_by(f32::total_cmp);
        // Red (~0°) at one end, blue (~230°) at the other...
        assert!(
            ends[0] < 20.0 && (200.0..=250.0).contains(&ends[1]),
            "{:?}",
            p.stops
        );
        // ...blended through magenta, not through a green the art lacks.
        let mid = hue_of(p.stops[STOPS / 2]);
        assert!((270.0..=330.0).contains(&mid), "{:?}", p.stops);
    }

    #[test]
    fn vivid_accent_beats_dull_background() {
        // 2/3 muted olive, 1/3 saturated magenta.
        let img = stripes(&[(110, 105, 80), (110, 105, 80), (230, 30, 200)]);
        let p = Palette::from_image(&img).unwrap();
        assert!(p
            .stops
            .iter()
            .any(|&c| (290.0..=320.0).contains(&hue_of(c))));
    }

    #[test]
    fn dark_cover_is_lifted_for_a_dark_terminal() {
        let img = stripes(&[(60, 10, 10), (10, 10, 70)]);
        let p = Palette::from_image(&img).unwrap();
        for c in p.stops {
            assert!(rgb_to_hsl(c).2 >= 0.5, "{:?} too dark", c);
        }
    }

    #[test]
    fn single_hue_cover_ramps_lightness() {
        let img = stripes(&[(20, 140, 60)]);
        let p = Palette::from_image(&img).unwrap();
        let bass = rgb_to_hsl(p.stops[0]);
        let treble = rgb_to_hsl(p.stops[STOPS - 1]);
        assert!(hue_distance(bass.0, treble.0) < 10.0);
        assert!(treble.2 > bass.2);
    }

    #[test]
    fn sweep_never_doubles_back() {
        // Amber, green and red: the widest gap is red → amber the long way
        // round, so the sweep should run red → amber → green with no repeat.
        let img = stripes(&[(230, 160, 40), (60, 200, 60), (220, 40, 60)]);
        let p = Palette::from_image(&img).unwrap();
        let hues: Vec<f32> = p.stops.iter().map(|&c| hue_of(c)).collect();
        let mut dirs = hues.windows(2).map(|w| {
            let mut d = (w[1] - w[0]).rem_euclid(360.0);
            if d > 180.0 {
                d -= 360.0;
            }
            d.signum()
        });
        let first = dirs.next().unwrap();
        assert!(dirs.all(|d| d == first), "{:?}", hues);
    }

    #[test]
    fn mix_endpoints_and_midpoint() {
        let a = Palette::default();
        let b = Palette {
            stops: [(0, 0, 0); STOPS],
        };
        assert_eq!(a.mix(&b, 0.0), a);
        assert_eq!(a.mix(&b, 1.0), b);
        assert_eq!(a.mix(&b, 0.5).stops[0], (128, 40, 65));
    }

    #[test]
    fn default_gradient_endpoints() {
        let p = Palette::default();
        assert_eq!(p.color_at(0.0), Color::Rgb(255, 80, 130));
        assert_eq!(p.color_at(1.0), Color::Rgb(80, 200, 210));
    }
}
