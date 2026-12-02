//! The follower pattern and the master log it is matched against. `1` = win, `0` = loss.

use std::fmt;

pub const MAX_PATTERN_LEN: usize = 20;

/// How many outcomes the master log keeps for display; matching only ever needs the last `MAX_PATTERN_LEN`.
const LOG_CAPACITY: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern(Vec<bool>);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PatternError {
    #[error("Enter a pattern of 1s and 0s.")]
    Empty,
    #[error("Use only 1 (win) and 0 (loss).")]
    InvalidCharacter,
    #[error("The pattern can be at most {MAX_PATTERN_LEN} long.")]
    TooLong,
}

impl Pattern {
    pub fn parse(text: &str) -> Result<Self, PatternError> {
        let text = text.trim();

        if text.is_empty() {
            return Err(PatternError::Empty);
        }
        if text.len() > MAX_PATTERN_LEN {
            return Err(PatternError::TooLong);
        }

        text.chars()
            .map(|c| match c {
                '1' => Ok(true),
                '0' => Ok(false),
                _ => Err(PatternError::InvalidCharacter),
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Losses at the end of the pattern.
    pub fn trailing_losses(&self) -> usize {
        self.0.iter().rev().take_while(|&&win| !win).count()
    }

    pub fn has_win(&self) -> bool {
        self.0.contains(&true)
    }

    /// The log ends with the whole pattern.
    pub fn matches(&self, log: &MasterLog) -> bool {
        log.0.ends_with(&self.0)
    }

    /// How much of the pattern the log has built so far: the longest `k` such that the log ends with the
    /// pattern's first `k` outcomes. Equals `len()` on a match.
    pub fn progress(&self, log: &MasterLog) -> usize {
        (0..=self.0.len().min(log.0.len()))
            .rev()
            .find(|&k| log.0.ends_with(&self.0[..k]))
            .unwrap_or(0)
    }
}

impl fmt::Display for Pattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&to_digits(&self.0))
    }
}

/// Settled master outcomes since the last match, oldest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MasterLog(Vec<bool>);

impl MasterLog {
    pub fn push(&mut self, win: bool) {
        self.0.push(win);
        if self.0.len() > LOG_CAPACITY {
            self.0.drain(..self.0.len() - LOG_CAPACITY);
        }
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Losses at the end of the log.
    pub fn trailing_losses(&self) -> usize {
        self.0.iter().rev().take_while(|&&win| !win).count()
    }
}

impl fmt::Display for MasterLog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&to_digits(&self.0))
    }
}

fn to_digits(outcomes: &[bool]) -> String {
    outcomes
        .iter()
        .map(|&win| if win { '1' } else { '0' })
        .collect()
}

#[cfg(test)]
pub fn log(digits: &str) -> MasterLog {
    let mut log = MasterLog::default();
    for c in digits.chars() {
        log.push(c == '1');
    }
    log
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(text: &str) -> Pattern {
        Pattern::parse(text).unwrap()
    }

    #[test]
    fn validates_input() {
        assert_eq!(Pattern::parse(""), Err(PatternError::Empty));
        assert_eq!(Pattern::parse("  "), Err(PatternError::Empty));
        assert_eq!(Pattern::parse("10a"), Err(PatternError::InvalidCharacter));
        assert_eq!(Pattern::parse("1 0"), Err(PatternError::InvalidCharacter));
        assert_eq!(Pattern::parse(&"1".repeat(21)), Err(PatternError::TooLong));
        assert_eq!(p(&"0".repeat(20)).len(), 20);
        assert_eq!(p(" 101 ").to_string(), "101");
    }

    #[test]
    fn matches_only_a_suffix() {
        assert!(p("101").matches(&log("1111010001101")));
        assert!(!p("101").matches(&log("1011")));
        assert!(
            p("1").matches(&log("1")),
            "a match on the very first outcome"
        );
    }

    #[test]
    fn a_pattern_longer_than_the_log_never_matches() {
        assert!(!p("1111").matches(&log("111")));
        assert!(!p("1").matches(&log("")));
    }

    #[test]
    fn progress_tracks_the_pattern_as_it_builds() {
        let pattern = p("1101");
        assert_eq!(pattern.progress(&log("")), 0);
        assert_eq!(pattern.progress(&log("0")), 0);
        assert_eq!(pattern.progress(&log("01")), 1);
        assert_eq!(pattern.progress(&log("011")), 2);
        assert_eq!(pattern.progress(&log("0110")), 3);
        assert_eq!(pattern.progress(&log("01101")), 4);
        // 111 → the best prefix ending the log is "11", not a restart.
        assert_eq!(pattern.progress(&log("111")), 2);
    }

    #[test]
    fn counts_trailing_losses() {
        assert_eq!(log("1100").trailing_losses(), 2);
        assert_eq!(log("1").trailing_losses(), 0);
        assert_eq!(log("").trailing_losses(), 0);
    }

    #[test]
    fn the_log_keeps_a_bounded_tail() {
        let mut long = MasterLog::default();
        for i in 0..500 {
            long.push(i % 2 == 0);
        }
        assert_eq!(long.len(), LOG_CAPACITY);
        assert!(p("10").matches(&long), "the newest outcomes are kept");
    }
}
