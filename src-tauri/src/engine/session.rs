//! One trading session: the master log, the copy decision and the follower state machine.
//!
//! ```text
//! Armed ──master buy, log ends with pattern──▶ BuySent ──ack──▶ FollowerOpen ──settled──▶ Armed | Stopped
//!                                                 │ drop/timeout                  ▲
//!                                                 └──────▶ BuyUnknown ──found─────┘  (not found ▶ Armed)
//! ```
//! Exactly one follower trade per match: the log is cleared when the order is issued, and no new
//! order can be issued until the session is `Armed` again. Pure: the engine does the I/O.

use serde::{Deserialize, Serialize};
use specta::Type;

use super::contract::CopyContract;
use super::filter::TradeFilter;
use super::pattern::{MasterLog, Pattern, PatternError};
use super::stake::{MIN_STAKE, StakeSettings, Streak, fit_to_stop_loss, round2};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub max_wins: Option<u32>,
    pub max_losses: Option<u32>,
    pub max_trades: Option<u32>,
    pub take_profit: Option<f64>,
    pub stop_loss: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SessionSettings {
    pub pattern: String,
    pub stake: StakeSettings,
    pub filter: TradeFilter,
    /// Also require this many master losses in a row before copying; 0 = off.
    pub wait_for_loss: u32,
    /// Apply `wait_for_loss` only to the first copy of the session.
    pub wait_for_loss_once: bool,
    pub limits: Limits,
}

impl Default for SessionSettings {
    fn default() -> Self {
        Self {
            pattern: "1".into(),
            stake: StakeSettings::default(),
            filter: TradeFilter::default(),
            wait_for_loss: 0,
            wait_for_loss_once: false,
            limits: Limits::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct FieldError {
    pub field: String,
    pub message: String,
}

impl SessionSettings {
    /// Every problem at once, for the settings form. Ranges follow the Laravel app.
    pub fn validate(&self) -> Result<Pattern, Vec<FieldError>> {
        let mut errors = Vec::new();
        let mut check = |ok: bool, field: &str, message: String| {
            if !ok {
                errors.push(FieldError {
                    field: field.into(),
                    message,
                });
            }
        };
        let s = &self.stake;

        let pattern = Pattern::parse(&self.pattern);
        if let Err(error) = &pattern {
            check(false, "pattern", error.to_string());
        }
        check(
            s.max_stake >= MIN_STAKE,
            "stake.maxStake",
            format!("At least {MIN_STAKE}."),
        );
        check(
            (MIN_STAKE..=s.max_stake).contains(&s.stake),
            "stake.stake",
            format!("Between {MIN_STAKE} and {}.", s.max_stake),
        );
        check(
            (1.0..=100.0).contains(&s.multiplier),
            "stake.multiplier",
            "Between 1 and 100.".into(),
        );
        check(
            (1..=50).contains(&s.martingale_after),
            "stake.martingaleAfter",
            "Between 1 and 50.".into(),
        );
        check(
            s.max_martingale <= 50,
            "stake.maxMartingale",
            "At most 50.".into(),
        );
        check(
            s.max_compound <= 50,
            "stake.maxCompound",
            "At most 50.".into(),
        );
        check(
            self.wait_for_loss <= 50,
            "waitForLoss",
            "At most 50.".into(),
        );

        let l = &self.limits;
        for (field, value) in [
            ("limits.maxWins", l.max_wins),
            ("limits.maxLosses", l.max_losses),
            ("limits.maxTrades", l.max_trades),
        ] {
            check(
                value.is_none_or(|v| v >= 1),
                field,
                "At least 1, or leave empty.".into(),
            );
        }
        for (field, value) in [
            ("limits.takeProfit", l.take_profit),
            ("limits.stopLoss", l.stop_loss),
        ] {
            check(
                value.is_none_or(|v| v > 0.0),
                field,
                "Above 0, or leave empty.".into(),
            );
        }

        // A copy only happens once the log ends with the pattern, so the master's losing streak at that
        // moment is the pattern's own trailing losses (unless the pattern is all losses).
        if let Ok(pattern) = &pattern
            && pattern.has_win()
            && self.wait_for_loss as usize > pattern.trailing_losses()
        {
            errors.push(FieldError {
                field: "waitForLoss".into(),
                message: format!(
                    "This pattern ends with {} loss(es), so waiting for {} can never be met.",
                    pattern.trailing_losses(),
                    self.wait_for_loss
                ),
            });
        }

        match pattern {
            Ok(pattern) if errors.is_empty() => Ok(pattern),
            _ => Err(errors),
        }
    }
}

impl From<PatternError> for FieldError {
    fn from(error: PatternError) -> Self {
        Self {
            field: "pattern".into(),
            message: error.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum StopReason {
    User,
    MaxWins,
    MaxLosses,
    MaxTrades,
    TakeProfit,
    StopLoss,
    MaxMartingale,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    Armed,
    BuySent {
        match_id: String,
    },
    BuyUnknown {
        match_id: String,
    },
    FollowerOpen {
        match_id: String,
        contract_id: String,
    },
    Stopped(StopReason),
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchOrder {
    pub match_id: String,
    pub log_snapshot: String,
    pub pattern: String,
    pub contract: CopyContract,
    pub stake: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SkipReason {
    /// A follower trade is in progress, or the session has stopped.
    NotArmed,
    NoMatch,
    Filtered,
    WaitingForLosses,
    StopLossBudgetSpent,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CopyDecision {
    Place(Box<MatchOrder>),
    Skip(SkipReason),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    pub matches: u32,
    pub trades: u32,
    pub wins: u32,
    pub losses: u32,
    pub profit: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settlement {
    pub match_id: String,
    pub win: bool,
    pub profit: f64,
    pub stopped: Option<StopReason>,
}

#[derive(Debug)]
pub struct Session {
    settings: SessionSettings,
    pattern: Pattern,
    phase: Phase,
    /// Outcomes since the last match: what the pattern is matched against.
    log: MasterLog,
    /// Outcomes since the session started, never cleared: what `wait_for_loss` counts.
    history: MasterLog,
    stats: Stats,
    streak: Streak,
    wait_for_loss_used: bool,
    stop_requested: bool,
}

impl Session {
    pub fn start(settings: SessionSettings) -> Result<Self, Vec<FieldError>> {
        let pattern = settings.validate()?;

        Ok(Self {
            settings,
            pattern,
            phase: Phase::Armed,
            log: MasterLog::default(),
            history: MasterLog::default(),
            stats: Stats::default(),
            streak: Streak::default(),
            wait_for_loss_used: false,
            stop_requested: false,
        })
    }

    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    pub fn log(&self) -> &MasterLog {
        &self.log
    }

    pub fn pattern(&self) -> &Pattern {
        &self.pattern
    }

    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    pub fn is_stopped(&self) -> bool {
        matches!(self.phase, Phase::Stopped(_))
    }

    /// Master outcomes keep being recorded while a follower trade is open.
    pub fn on_master_outcome(&mut self, win: bool) {
        if self.is_stopped() {
            return;
        }
        self.log.push(win);
        self.history.push(win);
    }

    /// Whether a master buy right now could become a copy: worth fetching its contract details.
    pub fn wants_copy(&self) -> bool {
        self.phase == Phase::Armed && self.pattern.matches(&self.log)
    }

    /// Decide on copying a master buy. On `Place` the log is cleared and the session waits for the buy result.
    pub fn on_master_contract(&mut self, contract: CopyContract, match_id: String) -> CopyDecision {
        if self.phase != Phase::Armed {
            return CopyDecision::Skip(SkipReason::NotArmed);
        }
        if !self.pattern.matches(&self.log) {
            return CopyDecision::Skip(SkipReason::NoMatch);
        }
        if !self
            .settings
            .filter
            .allows(&contract.symbol, &contract.contract_type)
        {
            return CopyDecision::Skip(SkipReason::Filtered);
        }

        let waits = self.settings.wait_for_loss > 0
            && !(self.settings.wait_for_loss_once && self.wait_for_loss_used);
        if waits && self.history.trailing_losses() < self.settings.wait_for_loss as usize {
            return CopyDecision::Skip(SkipReason::WaitingForLosses);
        }

        let stake = self
            .settings
            .stake
            .stake_for(self.streak, contract.buy_price);
        let Some(stake) =
            fit_to_stop_loss(stake, self.settings.limits.stop_loss, self.stats.profit)
        else {
            return CopyDecision::Skip(SkipReason::StopLossBudgetSpent);
        };

        if waits {
            self.wait_for_loss_used = true;
        }
        let order = MatchOrder {
            match_id: match_id.clone(),
            log_snapshot: self.log.to_string(),
            pattern: self.pattern.to_string(),
            contract,
            stake,
        };
        self.log.clear();
        self.stats.matches += 1;
        self.phase = Phase::BuySent { match_id };

        CopyDecision::Place(Box::new(order))
    }

    /// Deriv confirmed the follower buy (directly, or found it while reconciling an unknown buy).
    pub fn on_buy_accepted(&mut self, match_id: &str, contract_id: String) -> bool {
        match &self.phase {
            Phase::BuySent { match_id: id } | Phase::BuyUnknown { match_id: id }
                if id == match_id =>
            {
                self.phase = Phase::FollowerOpen {
                    match_id: match_id.into(),
                    contract_id,
                };
                true
            }
            _ => false,
        }
    }

    /// The buy's outcome is unknown (socket lost or no answer): it must be reconciled, never re-sent.
    pub fn on_buy_unknown(&mut self, match_id: &str) -> bool {
        match &self.phase {
            Phase::BuySent { match_id: id } if id == match_id => {
                self.phase = Phase::BuyUnknown {
                    match_id: match_id.into(),
                };
                true
            }
            _ => false,
        }
    }

    /// Deriv refused the buy, or reconciling showed no contract was opened.
    pub fn on_buy_failed(&mut self, match_id: &str) -> bool {
        match &self.phase {
            Phase::BuySent { match_id: id } | Phase::BuyUnknown { match_id: id }
                if id == match_id =>
            {
                self.phase = if self.stop_requested {
                    Phase::Stopped(StopReason::User)
                } else {
                    Phase::Armed
                };
                true
            }
            _ => false,
        }
    }

    pub fn on_follower_settled(&mut self, match_id: &str, profit: f64) -> Option<Settlement> {
        match &self.phase {
            Phase::FollowerOpen { match_id: id, .. } if id == match_id => {}
            _ => return None,
        }

        let win = profit > 0.0;
        self.stats.trades += 1;
        self.stats.profit = round2(self.stats.profit + profit);
        if win {
            self.stats.wins += 1;
            self.streak = Streak {
                wins: self.streak.wins + 1,
                losses: 0,
            };
        } else {
            self.stats.losses += 1;
            self.streak = Streak {
                wins: 0,
                losses: self.streak.losses + 1,
            };
        }

        let stopped = self
            .limit_reached()
            .or(self.stop_requested.then_some(StopReason::User));
        self.phase = match stopped {
            Some(reason) => Phase::Stopped(reason),
            None => Phase::Armed,
        };

        Some(Settlement {
            match_id: match_id.into(),
            win,
            profit,
            stopped,
        })
    }

    /// Stop now when idle; with a follower trade in flight, finish tracking it first.
    pub fn request_stop(&mut self) {
        self.stop_requested = true;
        if self.phase == Phase::Armed {
            self.phase = Phase::Stopped(StopReason::User);
        }
    }

    /// The first auto-stop limit reached, checked after every settled follower trade.
    fn limit_reached(&self) -> Option<StopReason> {
        let l = &self.settings.limits;
        let s = &self.stats;

        if l.max_trades.is_some_and(|max| s.trades >= max) {
            return Some(StopReason::MaxTrades);
        }
        if l.max_wins.is_some_and(|max| s.wins >= max) {
            return Some(StopReason::MaxWins);
        }
        if l.max_losses.is_some_and(|max| s.losses >= max) {
            return Some(StopReason::MaxLosses);
        }
        if l.take_profit.is_some_and(|tp| s.profit >= tp) {
            return Some(StopReason::TakeProfit);
        }
        // Also stop once what is left of the stop loss cannot pay the minimum stake: no trade could ever be placed.
        if l.stop_loss
            .is_some_and(|sl| round2(sl + s.profit) < MIN_STAKE)
        {
            return Some(StopReason::StopLoss);
        }
        if self.settings.stake.martingale_exhausted(self.streak) {
            return Some(StopReason::MaxMartingale);
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::filter::TradeTypeGroup;

    fn settings(pattern: &str) -> SessionSettings {
        SessionSettings {
            pattern: pattern.into(),
            ..Default::default()
        }
    }

    fn contract(symbol: &str, contract_type: &str) -> CopyContract {
        CopyContract {
            contract_id: "m1".into(),
            transaction_id: None,
            symbol: symbol.into(),
            contract_type: contract_type.into(),
            duration: 5,
            duration_unit: "t".into(),
            barrier: None,
            barrier2: None,
            buy_price: Some(2.0),
        }
    }

    fn feed(session: &mut Session, outcomes: &str) {
        for c in outcomes.chars() {
            session.on_master_outcome(c == '1');
        }
    }

    fn place(session: &mut Session, match_id: &str) -> MatchOrder {
        match session.on_master_contract(contract("R_50", "DIGITEVEN"), match_id.into()) {
            CopyDecision::Place(order) => *order,
            other => panic!("expected a copy, got {other:?}"),
        }
    }

    fn skip(session: &mut Session) -> SkipReason {
        match session.on_master_contract(contract("R_50", "DIGITEVEN"), "x".into()) {
            CopyDecision::Skip(reason) => reason,
            other => panic!("expected a skip, got {other:?}"),
        }
    }

    /// Place, accept and settle one follower trade.
    fn complete(session: &mut Session, match_id: &str, profit: f64) -> Settlement {
        place(session, match_id);
        assert!(session.on_buy_accepted(match_id, format!("f-{match_id}")));
        session.on_follower_settled(match_id, profit).unwrap()
    }

    #[test]
    fn invalid_settings_are_reported_together() {
        let bad = SessionSettings {
            pattern: "12".into(),
            stake: StakeSettings {
                stake: 0.1,
                multiplier: 0.5,
                ..Default::default()
            },
            limits: Limits {
                max_trades: Some(0),
                stop_loss: Some(-1.0),
                ..Default::default()
            },
            ..Default::default()
        };
        let fields: Vec<String> = Session::start(bad)
            .unwrap_err()
            .into_iter()
            .map(|e| e.field)
            .collect();
        assert_eq!(
            fields,
            [
                "pattern",
                "stake.stake",
                "stake.multiplier",
                "limits.maxTrades",
                "limits.stopLoss"
            ]
        );
    }

    #[test]
    fn copies_the_next_master_buy_once_the_suffix_matches() {
        let mut session = Session::start(settings("101")).unwrap();
        feed(&mut session, "0010");
        assert!(!session.wants_copy());
        assert_eq!(skip(&mut session), SkipReason::NoMatch);

        feed(&mut session, "1");
        assert!(session.wants_copy());
        let order = place(&mut session, "match-1");

        assert_eq!(order.log_snapshot, "00101");
        assert_eq!(order.pattern, "101");
        assert_eq!(order.stake, 1.0);
        assert!(session.log().is_empty(), "the log is cleared on a match");
        assert_eq!(
            session.phase(),
            &Phase::BuySent {
                match_id: "match-1".into()
            }
        );
    }

    #[test]
    fn a_match_on_the_very_first_outcome() {
        let mut session = Session::start(settings("1")).unwrap();
        feed(&mut session, "1");
        place(&mut session, "m");
    }

    #[test]
    fn a_pattern_longer_than_the_log_waits() {
        let mut session = Session::start(settings("1111")).unwrap();
        feed(&mut session, "111");
        assert_eq!(skip(&mut session), SkipReason::NoMatch);
    }

    #[test]
    fn overlapping_patterns_need_fresh_outcomes_after_a_match() {
        let mut session = Session::start(settings("11")).unwrap();
        feed(&mut session, "11");
        complete(&mut session, "a", 1.0);

        // "111" would match again on the shared 1, but the log was cleared at the match.
        feed(&mut session, "1");
        assert_eq!(skip(&mut session), SkipReason::NoMatch);
        feed(&mut session, "1");
        place(&mut session, "b");
    }

    #[test]
    fn never_places_a_second_trade_while_one_is_in_flight() {
        let mut session = Session::start(settings("1")).unwrap();
        feed(&mut session, "1");
        place(&mut session, "a");

        feed(&mut session, "1");
        assert_eq!(skip(&mut session), SkipReason::NotArmed, "buy sent");
        session.on_buy_unknown("a");
        assert_eq!(skip(&mut session), SkipReason::NotArmed, "buy unknown");
        session.on_buy_accepted("a", "f1".into());
        assert_eq!(skip(&mut session), SkipReason::NotArmed, "trade open");
    }

    #[test]
    fn the_log_keeps_recording_while_open_and_can_fire_right_after_settling() {
        let mut session = Session::start(settings("11")).unwrap();
        feed(&mut session, "11");
        place(&mut session, "a");
        session.on_buy_accepted("a", "f1".into());

        feed(&mut session, "11");
        assert_eq!(session.log().to_string(), "11");
        session.on_follower_settled("a", -1.0);

        assert!(session.wants_copy());
        place(&mut session, "b");
    }

    #[test]
    fn results_for_other_matches_are_ignored() {
        let mut session = Session::start(settings("1")).unwrap();
        feed(&mut session, "1");
        place(&mut session, "a");

        assert!(!session.on_buy_accepted("other", "f".into()));
        assert!(session.on_buy_accepted("a", "f".into()));
        assert_eq!(session.on_follower_settled("other", 1.0), None);
        assert!(!session.on_buy_failed("a"), "an open trade cannot fail");
    }

    #[test]
    fn an_unknown_buy_resolves_either_way() {
        let mut session = Session::start(settings("1")).unwrap();
        feed(&mut session, "1");
        place(&mut session, "a");
        session.on_buy_unknown("a");
        assert!(session.on_buy_accepted("a", "found".into()));

        let mut session = Session::start(settings("1")).unwrap();
        feed(&mut session, "1");
        place(&mut session, "b");
        session.on_buy_unknown("b");
        assert!(session.on_buy_failed("b"));
        assert_eq!(session.phase(), &Phase::Armed);
        assert_eq!(session.stats().trades, 0, "a failed buy is not a trade");
        assert_eq!(session.stats().matches, 1);
    }

    #[test]
    fn filtered_trades_are_skipped_without_clearing_the_log() {
        let mut session = Session::start(SessionSettings {
            filter: TradeFilter {
                symbols: vec!["R_10".into()],
                trade_types: vec![TradeTypeGroup::OE],
            },
            ..settings("1")
        })
        .unwrap();
        feed(&mut session, "1");

        assert_eq!(skip(&mut session), SkipReason::Filtered);
        assert_eq!(session.log().to_string(), "1");
        assert!(matches!(
            session.on_master_contract(contract("R_10", "DIGITODD"), "m".into()),
            CopyDecision::Place(_)
        ));
    }

    #[test]
    fn wait_for_loss_that_a_pattern_can_never_meet_is_rejected() {
        let fields = |pattern: &str, wait: u32| -> Vec<String> {
            match Session::start(SessionSettings {
                wait_for_loss: wait,
                ..settings(pattern)
            }) {
                Ok(_) => vec![],
                Err(errors) => errors.into_iter().map(|e| e.field).collect(),
            }
        };

        assert_eq!(fields("101", 1), ["waitForLoss"], "ends in a win");
        assert_eq!(
            fields("100", 3),
            ["waitForLoss"],
            "only two trailing losses"
        );
        assert!(fields("100", 2).is_empty());
        assert!(
            fields("00", 5).is_empty(),
            "an all-loss pattern can count earlier losses"
        );
    }

    #[test]
    fn wait_for_loss_counts_master_losses_before_the_last_match() {
        let mut session = Session::start(SessionSettings {
            wait_for_loss: 3,
            ..settings("0")
        })
        .unwrap();
        feed(&mut session, "10");
        assert_eq!(skip(&mut session), SkipReason::WaitingForLosses);
        feed(&mut session, "00");
        place(&mut session, "a");
    }

    #[test]
    fn wait_for_loss_once_applies_to_the_first_copy_only() {
        let settings_with = |once| SessionSettings {
            wait_for_loss: 2,
            wait_for_loss_once: once,
            ..settings("0")
        };

        for (once, second_copy_placed) in [(true, true), (false, false)] {
            let mut session = Session::start(settings_with(once)).unwrap();
            feed(&mut session, "0");
            assert_eq!(skip(&mut session), SkipReason::WaitingForLosses);
            feed(&mut session, "0");
            complete(&mut session, "a", 1.0);

            feed(&mut session, "10");
            let decision = session.on_master_contract(contract("R_50", "DIGITEVEN"), "b".into());
            assert_eq!(
                matches!(decision, CopyDecision::Place(_)),
                second_copy_placed,
                "once = {once}"
            );
        }
    }

    #[test]
    fn stakes_follow_the_follower_streak() {
        let mut session = Session::start(SessionSettings {
            stake: StakeSettings {
                stake: 1.0,
                multiplier: 2.0,
                max_martingale: 2,
                martingale_after: 1,
                ..Default::default()
            },
            ..settings("1")
        })
        .unwrap();

        feed(&mut session, "1");
        complete(&mut session, "a", -1.0);
        feed(&mut session, "1");
        assert_eq!(place(&mut session, "b").stake, 2.0);
    }

    #[test]
    fn stop_loss_budget_caps_the_stake_and_then_skips() {
        let mut session = Session::start(SessionSettings {
            stake: StakeSettings {
                stake: 5.0,
                ..Default::default()
            },
            limits: Limits {
                stop_loss: Some(8.0),
                ..Default::default()
            },
            ..settings("1")
        })
        .unwrap();

        feed(&mut session, "1");
        complete(&mut session, "a", -5.0);
        feed(&mut session, "1");
        assert_eq!(place(&mut session, "b").stake, 3.0);
        session.on_buy_accepted("b", "f".into());
        let settled = session.on_follower_settled("b", -3.0).unwrap();
        assert_eq!(settled.stopped, Some(StopReason::StopLoss));
    }

    #[test]
    fn the_first_limit_reached_stops_the_session() {
        let cases = [
            (
                Limits {
                    max_trades: Some(2),
                    ..Default::default()
                },
                [1.0, -1.0],
                StopReason::MaxTrades,
            ),
            (
                Limits {
                    max_wins: Some(2),
                    ..Default::default()
                },
                [1.0, 1.0],
                StopReason::MaxWins,
            ),
            (
                Limits {
                    max_losses: Some(2),
                    ..Default::default()
                },
                [-1.0, -1.0],
                StopReason::MaxLosses,
            ),
            (
                Limits {
                    take_profit: Some(1.5),
                    ..Default::default()
                },
                [1.0, 0.95],
                StopReason::TakeProfit,
            ),
            (
                Limits {
                    stop_loss: Some(2.0),
                    ..Default::default()
                },
                [-1.0, -1.0],
                StopReason::StopLoss,
            ),
            // −7.70 of an 8.00 stop loss leaves 0.30: below the minimum stake, so nothing could trade again.
            (
                Limits {
                    stop_loss: Some(8.0),
                    ..Default::default()
                },
                [-5.0, -2.70],
                StopReason::StopLoss,
            ),
            (
                Limits {
                    max_trades: Some(2),
                    max_wins: Some(2),
                    ..Default::default()
                },
                [1.0, 1.0],
                StopReason::MaxTrades,
            ),
        ];

        for (limits, profits, expected) in cases {
            let mut session = Session::start(SessionSettings {
                limits,
                ..settings("1")
            })
            .unwrap();
            feed(&mut session, "1");
            assert_eq!(complete(&mut session, "a", profits[0]).stopped, None);
            feed(&mut session, "1");
            assert_eq!(
                complete(&mut session, "b", profits[1]).stopped,
                Some(expected)
            );
            assert_eq!(session.phase(), &Phase::Stopped(expected));
        }
    }

    #[test]
    fn max_martingale_stop() {
        let mut session = Session::start(SessionSettings {
            stake: StakeSettings {
                multiplier: 2.0,
                martingale_after: 1,
                max_martingale: 1,
                ..Default::default()
            },
            ..settings("1")
        })
        .unwrap();
        feed(&mut session, "1");
        assert_eq!(complete(&mut session, "a", -1.0).stopped, None);
        feed(&mut session, "1");
        assert_eq!(
            complete(&mut session, "b", -2.0).stopped,
            Some(StopReason::MaxMartingale)
        );
    }

    #[test]
    fn a_stop_mid_trade_waits_for_settlement() {
        let mut session = Session::start(settings("1")).unwrap();
        feed(&mut session, "1");
        place(&mut session, "a");
        session.on_buy_accepted("a", "f".into());

        session.request_stop();
        assert!(
            matches!(session.phase(), Phase::FollowerOpen { .. }),
            "still tracking the open trade"
        );
        feed(&mut session, "1");
        assert_eq!(skip(&mut session), SkipReason::NotArmed);

        let settled = session.on_follower_settled("a", 1.0).unwrap();
        assert_eq!(settled.stopped, Some(StopReason::User));
        assert_eq!(session.stats().wins, 1, "the trade still counts");
    }

    #[test]
    fn a_limit_reached_mid_trade_wins_over_a_user_stop() {
        let mut session = Session::start(SessionSettings {
            limits: Limits {
                max_trades: Some(1),
                ..Default::default()
            },
            ..settings("1")
        })
        .unwrap();
        feed(&mut session, "1");
        place(&mut session, "a");
        session.on_buy_accepted("a", "f".into());
        session.request_stop();

        assert_eq!(
            session.on_follower_settled("a", 1.0).unwrap().stopped,
            Some(StopReason::MaxTrades)
        );
    }

    #[test]
    fn stopping_while_idle_is_immediate_and_freezes_the_log() {
        let mut session = Session::start(settings("1")).unwrap();
        session.request_stop();
        assert_eq!(session.phase(), &Phase::Stopped(StopReason::User));

        feed(&mut session, "1");
        assert!(session.log().is_empty());
        assert_eq!(skip(&mut session), SkipReason::NotArmed);
    }

    #[test]
    fn a_stop_during_an_unknown_buy_ends_when_it_resolves_as_failed() {
        let mut session = Session::start(settings("1")).unwrap();
        feed(&mut session, "1");
        place(&mut session, "a");
        session.on_buy_unknown("a");
        session.request_stop();
        session.on_buy_failed("a");
        assert_eq!(session.phase(), &Phase::Stopped(StopReason::User));
    }
}
