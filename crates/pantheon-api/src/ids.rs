//! Typed identifiers for every record Pantheon creates.
//!
//! One shape everywhere: `{kind}_{YYYYMMDDHHMMSS}{4 chars}` in UTC, for
//! example `session_20261128095150k3f9`. The kind is readable in a log line,
//! the timestamp sorts lexicographically, and the tail separates records made
//! in the same second.
//!
//! Two rules keep old data readable:
//!
//! - Records written before this module keep their ids. [`parse`] accepts the
//!   historic shapes (`run_…`, `turn_…`, `msg_…`, `sw_…`, `upl_…`) and maps
//!   them to the same kinds, so nothing has to be rewritten.
//! - The reserved `home` session id is not an identifier in this scheme; it
//!   stays a fixed mailbox name and [`short`] returns it unchanged.
//!
//! Secrets are not identifiers. The dashboard lease id (32 random hex) is a
//! bearer credential and deliberately does not come from here.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

/// What a record is. The prefix is part of the stored id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum IdKind {
    Session,
    Subagent,
    Swarm,
    Team,
    Task,
    Turn,
    Call,
    Checkpoint,
    Job,
    Message,
    Upload,
    Worktree,
    Expert,
}

impl IdKind {
    /// Every kind, in the order the docs list them.
    pub const ALL: [IdKind; 13] = [
        IdKind::Session,
        IdKind::Subagent,
        IdKind::Swarm,
        IdKind::Team,
        IdKind::Task,
        IdKind::Turn,
        IdKind::Call,
        IdKind::Checkpoint,
        IdKind::Job,
        IdKind::Message,
        IdKind::Upload,
        IdKind::Worktree,
        IdKind::Expert,
    ];

    /// The prefix this kind writes.
    pub fn name(self) -> &'static str {
        match self {
            IdKind::Session => "session",
            IdKind::Subagent => "subagent",
            IdKind::Swarm => "swarm",
            IdKind::Team => "team",
            IdKind::Task => "task",
            IdKind::Turn => "turn",
            IdKind::Call => "call",
            IdKind::Checkpoint => "checkpoint",
            IdKind::Job => "job",
            IdKind::Message => "message",
            IdKind::Upload => "upload",
            IdKind::Worktree => "worktree",
            IdKind::Expert => "expert",
        }
    }

    /// Read a prefix, including the historic spellings.
    pub fn parse_name(name: &str) -> Option<IdKind> {
        match name {
            "session" | "run" => Some(IdKind::Session),
            "subagent" => Some(IdKind::Subagent),
            "swarm" | "sw" => Some(IdKind::Swarm),
            "team" => Some(IdKind::Team),
            "task" => Some(IdKind::Task),
            "turn" => Some(IdKind::Turn),
            "call" => Some(IdKind::Call),
            "checkpoint" | "cp" => Some(IdKind::Checkpoint),
            "job" => Some(IdKind::Job),
            "message" | "msg" => Some(IdKind::Message),
            "upload" | "upl" => Some(IdKind::Upload),
            "worktree" => Some(IdKind::Worktree),
            "expert" => Some(IdKind::Expert),
            _ => None,
        }
    }
}

/// Crockford base32: no `i`, `l`, `o` or `u`, so an id cannot be misread.
const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

/// Four base32 chars, unique within this process for the first million ids.
///
/// The start offset mixes the pid and the moment the process started, and the
/// counter makes the tail strictly increasing, so two ids stamped in the same
/// second still differ. Two processes can collide only when their start
/// offsets land on the same value; the timestamp prefix keeps that harmless
/// for a human reading a list, and the ledger keys are never truncated.
fn tail() -> String {
    static START: OnceLock<u64> = OnceLock::new();
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let start = *START.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as u64)
            .unwrap_or(0);
        (std::process::id() as u64).wrapping_mul(0x9E37_79B9) ^ nanos.rotate_left(17)
    });
    let n = start.wrapping_add(COUNTER.fetch_add(1, Ordering::Relaxed)) & 0xF_FFFF;
    let mut out = String::with_capacity(4);
    for shift in [15u32, 10, 5, 0] {
        out.push(ALPHABET[((n >> shift) & 0x1F) as usize] as char);
    }
    out
}

/// A fresh id of `kind`: `{kind}_{YYYYMMDDHHMMSS}{4}` in UTC.
pub fn new(kind: IdKind) -> String {
    let stamp = jiff::Timestamp::now().strftime("%Y%m%d%H%M%S");
    format!("{}_{stamp}{}", kind.name(), tail())
}

/// The pieces of an id, borrowed from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed<'a> {
    /// What the record is.
    pub kind: IdKind,
    /// `YYYYMMDDHHMMSS` for a new id, epoch milliseconds for a legacy one.
    pub stamp: &'a str,
    /// The disambiguating tail; empty for a legacy id with no tail.
    pub tail: &'a str,
}

/// Split an id into kind, stamp and tail. `None` for anything unrecognized,
/// including the reserved `home` name.
pub fn parse(id: &str) -> Option<Parsed<'_>> {
    let (prefix, rest) = id.split_once('_')?;
    let kind = IdKind::parse_name(prefix)?;
    if rest.is_empty() {
        return None;
    }
    // New ids put the stamp and the tail together (14 + 4); legacy ids
    // separate them with another underscore. The separator decides, because
    // length cannot: a legacy milliseconds stamp (13 digits) plus `_` plus a
    // 4-digit tail is also 18 characters, and reading that by length took
    // `1764312900000_` as the stamp.
    let (stamp, tail) = if let Some((stamp, tail)) = rest.rsplit_once('_') {
        (stamp, tail)
    } else if rest.len() == 18 && rest.is_char_boundary(14) {
        (&rest[..14], &rest[14..])
    } else {
        (rest, "")
    };
    Some(Parsed { kind, stamp, tail })
}

/// What kind of record an id names, if it is one Pantheon made.
pub fn kind(id: &str) -> Option<IdKind> {
    parse(id).map(|p| p.kind)
}

/// A short, stable label for a list row: `{kind}_{last four}`.
///
/// Display code used to slice ids by position, which assumed the old prefix
/// length; this works for both shapes and for the reserved `home` name.
pub fn short(id: &str) -> String {
    let Some(p) = parse(id) else {
        return id.to_string();
    };
    let tail: String = p
        .tail
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if tail.is_empty() {
        p.kind.name().to_string()
    } else {
        format!("{}_{tail}", p.kind.name())
    }
}

/// When the record was made, in unix milliseconds. Works for both shapes.
pub fn time_ms(id: &str) -> Option<i64> {
    let p = parse(id)?;
    if p.stamp.len() == 14 {
        return jiff::civil::DateTime::strptime("%Y%m%d%H%M%S", p.stamp)
            .ok()
            .and_then(|d| d.to_zoned_datetime(jiff::tz::TimeZone::UTC).ok())
            .map(|z| z.timestamp().as_millisecond());
    }
    p.stamp.parse::<i64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_id_carries_kind_stamp_and_tail() {
        let id = new(IdKind::Session);
        let parsed = parse(&id).expect("round trips");
        assert_eq!(parsed.kind, IdKind::Session);
        assert_eq!(parsed.stamp.len(), 14);
        assert_eq!(parsed.tail.len(), 4);
        assert!(id.starts_with("session_"), "{id}");
        assert!(time_ms(&id).is_some(), "{id}");
        assert_eq!(kind(&id), Some(IdKind::Session));
        assert_eq!(short(&id), format!("session_{}", parsed.tail));
        // The base32 alphabet has no ambiguous letters.
        assert!(!parsed.tail.contains(['i', 'l', 'o', 'u']), "{id}");
    }

    #[test]
    fn every_kind_round_trips_through_its_name() {
        for k in IdKind::ALL {
            assert_eq!(IdKind::parse_name(k.name()), Some(k));
            let id = new(k);
            assert_eq!(kind(&id), Some(k), "{id}");
        }
    }

    #[test]
    fn ids_made_in_one_process_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..10_000 {
            assert!(seen.insert(new(IdKind::Task)), "duplicate id");
        }
    }

    #[test]
    fn lexicographic_order_follows_time_within_a_kind() {
        let first = new(IdKind::Job);
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let second = new(IdKind::Job);
        assert!(first < second, "{first} !< {second}");
        assert!(time_ms(&first) < time_ms(&second));
    }

    #[test]
    fn legacy_shapes_still_parse_and_shorten() {
        let run = "run_1764312900000_0042";
        assert_eq!(kind(run), Some(IdKind::Session));
        assert_eq!(short(run), "session_0042");
        assert_eq!(time_ms(run), Some(1_764_312_900_000));
        assert_eq!(kind("turn_1764312900000_0007"), Some(IdKind::Turn));
        assert_eq!(kind("sw_1764312900000_0042"), Some(IdKind::Swarm));
        assert_eq!(kind("upl_1764312900000_0003"), Some(IdKind::Upload));
        assert_eq!(kind("msg_1764312900000_0009"), Some(IdKind::Message));
        // Every one of those is 18 characters after the kind, the same length
        // as a new id: the timestamp still has to read back.
        for id in [run, "turn_1764312900000_0007", "sw_1764312900000_0042"] {
            assert_eq!(time_ms(id), Some(1_764_312_900_000), "{id}");
        }
        // A legacy id with no tail keeps its whole stamp.
        assert_eq!(time_ms("run_1764312900000"), Some(1_764_312_900_000));
        // A new id whose tail happens to be all digits still splits at 14.
        let numeric_tail = parse("session_202611280951501234").expect("new shape");
        assert_eq!(numeric_tail.stamp, "20261128095150");
        assert_eq!(numeric_tail.tail, "1234");
        // The reserved mailbox keeps its name and is not an id.
        assert_eq!(kind("home"), None);
        assert_eq!(short("home"), "home");
        assert_eq!(parse("nonsense"), None);
    }
}
