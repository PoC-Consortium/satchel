//! Keeps the scheduler's log readable: an event that says the same thing as
//! last time is not written again.
//!
//! The engine looks at every open swap on every pass and reports what it
//! found, so a swap that is waiting ("holding refund until the timelock", "not
//! enough gas", a relay that is down) reports the same thing every pass. The
//! first report goes to the log as usual. Repeats drop to debug level, with a
//! reminder at the usual level every [`REMIND`], so a swap that is stuck for
//! hours still shows up in a log that only keeps info and above.
//!
//! Only the log is affected. The events themselves, as the `tick` RPC returns
//! them, are untouched.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How often a report that keeps repeating is written again.
const REMIND: Duration = Duration::from_secs(10 * 60);
/// A report not seen for this long is forgotten (its swap has moved on).
const FORGET: Duration = Duration::from_secs(60 * 60);

#[derive(Default)]
pub struct Repeats {
    /// (swap, action, shape of the detail) -> when it was last written out.
    seen: HashMap<(String, String, String), Instant>,
}

impl Repeats {
    /// Whether this report should be written at its usual level (`true`) or
    /// is a repeat that belongs at debug level (`false`).
    pub fn is_news(&mut self, swap: &str, action: &str, detail: &str, now: Instant) -> bool {
        if self.seen.len() > 4096 {
            self.seen.retain(|_, at| now.duration_since(*at) < FORGET);
        }
        let key = (swap.to_owned(), action.to_owned(), shape(detail));
        match self.seen.get(&key) {
            Some(at) if now.duration_since(*at) < REMIND => false,
            _ => {
                self.seen.insert(key, now);
                true
            }
        }
    }
}

/// The detail with every run of digits replaced by one `#`, so "chain time
/// 1766650000 < timelock 1766650480" is the same report a pass later.
fn shape(detail: &str) -> String {
    let mut out = String::with_capacity(detail.len());
    let mut in_digits = false;
    for c in detail.chars() {
        if c.is_ascii_digit() {
            if !in_digits {
                out.push('#');
            }
            in_digits = true;
        } else {
            out.push(c);
            in_digits = false;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repeat_is_quiet_until_the_reminder() {
        let mut r = Repeats::default();
        let t0 = Instant::now();
        let hold = |now: u64| format!("holding refund: chain time {now} < timelock 500");
        assert!(r.is_news("s1", "account-leg", &hold(100), t0));
        // A pass later only the clock moved: not news.
        assert!(!r.is_news(
            "s1",
            "account-leg",
            &hold(130),
            t0 + Duration::from_secs(30)
        ));
        assert!(!r.is_news(
            "s1",
            "account-leg",
            &hold(400),
            t0 + REMIND - Duration::from_secs(1)
        ));
        // Still stuck after the interval: said once more, then quiet again.
        assert!(r.is_news("s1", "account-leg", &hold(700), t0 + REMIND));
        assert!(!r.is_news(
            "s1",
            "account-leg",
            &hold(730),
            t0 + REMIND + Duration::from_secs(30)
        ));
    }

    #[test]
    fn something_different_is_news() {
        let mut r = Repeats::default();
        let t = Instant::now();
        assert!(r.is_news("s1", "error", "no gas for the claim", t));
        // Another swap, another action, or other words: each is news.
        assert!(r.is_news("s2", "error", "no gas for the claim", t));
        assert!(r.is_news("s1", "reveal-refused", "no gas for the claim", t));
        assert!(r.is_news("s1", "error", "endpoint unreachable", t));
        assert!(!r.is_news("s1", "error", "no gas for the claim", t));
    }
}
