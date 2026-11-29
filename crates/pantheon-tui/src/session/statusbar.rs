//! number formatting for the token lines. footer and sidebar render their own
//! lines from [`fmt_count`]; a status bar surface belongs in the footer token
//! line, not here

/// 1234 → "1.2k", 999 → "999", 2_500_000 → "2.5M"
pub fn fmt_count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        format!("{n}")
    }
}

/// 42 → "$0.42", 0 → "" (nothing priced, nothing claimed).
///
/// A call the catalog could not price leaves the total alone rather than
/// estimating: the number is what the provider reported, never a guess.
pub fn fmt_cost(cents: u32) -> String {
    if cents == 0 {
        return String::new();
    }
    format!("${}.{:02}", cents / 100, cents % 100)
}

/// The composer band's extra segments, after the token part: what the
/// session has cost so far and how many claims in the last turn no tool call
/// backed.
///
/// Empty when there is nothing to say, so an idle composer stays quiet -
/// the same rule the token line follows. The join and the separator belong
/// to the caller.
pub fn band_segments(cost_cents: u32, unverified: usize) -> Vec<String> {
    let mut out = Vec::new();
    let cost = fmt_cost(cost_cents);
    if !cost.is_empty() {
        out.push(cost);
    }
    if unverified > 0 {
        out.push(format!("{unverified} unverified"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cost_formats_cents_with_no_trailing_zero() {
        assert_eq!(fmt_cost(0), "");
        assert_eq!(fmt_cost(5), "$0.05");
        assert_eq!(fmt_cost(42), "$0.42");
        assert_eq!(fmt_cost(1234), "$12.34");
    }

    #[test]
    fn band_is_empty_only_when_nothing_was_measured() {
        assert!(band_segments(0, 0).is_empty());
        assert_eq!(band_segments(42, 0), vec!["$0.42".to_string()]);
        assert_eq!(
            band_segments(42, 2),
            vec!["$0.42".to_string(), "2 unverified".to_string()]
        );
        assert_eq!(band_segments(0, 1), vec!["1 unverified".to_string()]);
    }
}
