//! colour maths for the gate: sRGB hex, WCAG relative luminance and
//! contrast, and the two repairs the gate may make to a colour - snap a
//! value that is within a hair of a design token onto that token, and move
//! a failing text colour until it passes.
//!
//! one place: every rule and every repair goes through these functions, so
//! a finding's number and a repair's decision cannot disagree.

/// 8-bit sRGB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// `#rgb` or `#rrggbb`, with or without the hash.
pub fn parse_hex(text: &str) -> Option<Rgb> {
    let t = text.trim().trim_start_matches('#');
    if !t.is_ascii() {
        return None;
    }
    let hex = |s: &str| u8::from_str_radix(s, 16).ok();
    match t.len() {
        3 => {
            let d = |i: usize| hex(&t[i..i + 1]).map(|v| v * 17);
            Some(Rgb {
                r: d(0)?,
                g: d(1)?,
                b: d(2)?,
            })
        }
        6 => Some(Rgb {
            r: hex(&t[0..2])?,
            g: hex(&t[2..4])?,
            b: hex(&t[4..6])?,
        }),
        _ => None,
    }
}

pub fn hex(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b)
}

fn channel(v: u8) -> f64 {
    let s = f64::from(v) / 255.0;
    if s <= 0.040_45 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

/// WCAG relative luminance, 0 (black) to 1 (white).
pub fn luminance(c: Rgb) -> f64 {
    0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b)
}

/// WCAG contrast ratio, 1.0 to 21.0. symmetric.
pub fn contrast(a: Rgb, b: Rgb) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Body text needs 4.5:1. Large text (24px, or 19px bold) may pass at 3:1.
pub const AA: f64 = 4.5;
pub const AA_LARGE: f64 = 3.0;

pub fn passes_aa(fg: Rgb, bg: Rgb) -> bool {
    contrast(fg, bg) >= AA
}

/// Squared distance in sRGB, which is enough to decide "within a hair of
/// this token" without a colour space that would imply more precision than
/// the check has. 24 per channel is about the point where a person stops
/// seeing two swatches as the same colour.
pub fn distance(a: Rgb, b: Rgb) -> u32 {
    let d = |x: u8, y: u8| {
        let diff = i32::from(x) - i32::from(y);
        (diff * diff) as u32
    };
    d(a.r, b.r) + d(a.g, b.g) + d(a.b, b.b)
}

/// Default snap tolerance: 18 per channel, so `#e0584a` snaps onto
/// `#e05849` but not onto `#d94a3c`... which it should, so the caller
/// passes its own tolerance when it has one.
pub const SNAP: u32 = 3 * 20 * 20;

/// The nearest token within `limit`, as the token's name.
pub fn nearest(c: Rgb, tokens: &[(String, Rgb)], limit: u32) -> Option<String> {
    let mut best: Option<(u32, &str)> = None;
    for (name, value) in tokens {
        let d = distance(c, *value);
        if d <= limit && best.is_none_or(|(top, _)| d < top) {
            best = Some((d, name.as_str()));
        }
    }
    best.map(|(_, name)| name.to_string())
}

/// A chroma proxy: the spread between channels over the brightest one.
/// A near-grey page and a cream page both come out low; a real colour
/// field does not. Used by "the ground is a reflex cream" and by the
/// wireframe "no colour" rule.
pub fn saturation(c: Rgb) -> f64 {
    let (r, g, b) = (f64::from(c.r), f64::from(c.g), f64::from(c.b));
    let hi = r.max(g).max(b);
    let lo = r.min(g).min(b);
    if hi <= 0.0 {
        return 0.0;
    }
    (hi - lo) / hi
}

/// Move `fg` away from `bg` in lightness until it passes `target`, or
/// return `None` when it already passes or cannot be moved (mid-grey on
/// mid-grey at 21:1 is possible; mid-grey on itself never is).
///
/// stepped, not solved: a repair that lands on a legible value beats a
/// closed form that assumes a gamut the document may not have.
pub fn adjust_for_contrast(fg: Rgb, bg: Rgb, target: f64) -> Option<Rgb> {
    if contrast(fg, bg) >= target {
        return None;
    }
    let lighter = luminance(bg) < 0.5;
    let mut best = fg;
    for step in 1..=20 {
        let f = f64::from(step) / 20.0;
        let candidate = if lighter {
            // Toward white by scaling up each channel.
            Rgb {
                r: blend(fg.r, 255, f),
                g: blend(fg.g, 255, f),
                b: blend(fg.b, 255, f),
            }
        } else {
            Rgb {
                r: blend(fg.r, 0, f),
                g: blend(fg.g, 0, f),
                b: blend(fg.b, 0, f),
            }
        };
        best = candidate;
        if contrast(candidate, bg) >= target {
            return Some(candidate);
        }
    }
    if contrast(best, bg) >= target {
        Some(best)
    } else {
        None
    }
}

fn blend(from: u8, to: u8, f: f64) -> u8 {
    let a = f64::from(from);
    let b = f64::from(to);
    (a + (b - a) * f).round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips_in_both_forms() {
        assert_eq!(
            parse_hex("#c2410c"),
            Some(Rgb {
                r: 194,
                g: 65,
                b: 12
            })
        );
        assert_eq!(parse_hex("c2410c"), parse_hex("#c2410c"));
        assert_eq!(
            parse_hex("#fff"),
            Some(Rgb {
                r: 255,
                g: 255,
                b: 255
            })
        );
        assert_eq!(
            hex(Rgb {
                r: 194,
                g: 65,
                b: 12
            }),
            "#c2410c"
        );
        for bad in ["", "#12", "#12345", "#gggggg", "red", "€", "日本", "#ééé"] {
            assert!(parse_hex(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn non_ascii_input_never_panics_and_is_not_a_colour() {
        // 3-byte and 6-byte non-ASCII strings have the same byte length as a
        // 3- or 6-digit hex colour; slicing them used to panic mid-character.
        for bad in ["€", "€€", "日本", "ééé", "éééé"] {
            assert!(parse_hex(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn contrast_matches_the_wcag_ends() {
        let black = Rgb { r: 0, g: 0, b: 0 };
        let white = Rgb {
            r: 255,
            g: 255,
            b: 255,
        };
        assert!((contrast(black, white) - 21.0).abs() < 0.01);
        assert!((contrast(white, white) - 1.0).abs() < 0.001);
        assert_eq!(contrast(black, white), contrast(white, black));
        assert!(passes_aa(black, white));
        assert!(!passes_aa(white, white));
    }

    #[test]
    fn a_hair_of_a_difference_snaps_and_a_real_one_does_not() {
        let tokens = vec![("accent".to_string(), parse_hex("#c2410c").unwrap())];
        let near = parse_hex("#c2410d").unwrap();
        assert_eq!(nearest(near, &tokens, SNAP).as_deref(), Some("accent"));
        let far = parse_hex("#8a1f7a").unwrap();
        assert!(nearest(far, &tokens, SNAP).is_none());
    }

    #[test]
    fn a_failing_text_colour_is_moved_until_it_passes() {
        let bg = parse_hex("#f5f5f4").unwrap();
        let fg = parse_hex("#c9c8c6").unwrap();
        assert!(!passes_aa(fg, bg));
        let fixed = adjust_for_contrast(fg, bg, AA).expect("light ground must darken text");
        assert!(passes_aa(fixed, bg), "{} on {}", hex(fixed), hex(bg));
        assert_eq!(adjust_for_contrast(bg_dark(), bg, AA), None);
    }

    fn bg_dark() -> Rgb {
        parse_hex("#111111").unwrap()
    }

    #[test]
    fn saturation_separates_a_ground_from_a_colour_field() {
        let cream = parse_hex("#faf7f2").unwrap();
        let colour = parse_hex("#1d4ed8").unwrap();
        assert!(saturation(cream) < 0.06);
        assert!(saturation(colour) > 0.4);
    }
}
