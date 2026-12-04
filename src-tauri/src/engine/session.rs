//! One trading session: the master log, the copy decision and the follower copies ("slots").
//!
//! ```text
//! Armed ◀──pause/resume──▶ Paused          (resume clears the log)
//!   │
//!   └─master buy, pattern matched (or pattern off), a slot free, limits reserved─▶ new slot
//!
//! slot:  BuySent ──ack──▶ Open ──settled──▶ (removed)
//!           │ drop/timeout   ▲
//!           └──▶ BuyUnknown ─┘ found        (not found ▶ removed)
//!
//! limit hit or stop asked ─▶ Stopping (no new slots) ─last slot gone─▶ Stopped
//! ```
//! Exactly one follower trade per match: the log is cleared when an order is issued and each
//! match has its own slot. Wait Finish allows one slot; Just Follow up to `max_open_trades`.
//! Worst-case limits are reserved at placement, so open slots can never overshoot them.
//! Pure: the engine does the I/O.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use specta::Type;

use super::contract::CopyContract;
use super::filter::TradeFilter;
use super::pattern::{MasterLog, Pattern, PatternError};
use super::stake::{MIN_STAKE, StakeSettings, Streak, fit_to_stop_loss, round2};

pub const MAX_OPEN_TRADES: u32 = 10;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub max_wins: Option<u32>,
    pub max_losses: Option<u32>,
    pub max_trades: Option<u32>,
    pub take_profit: Option<f64>,
    pub stop_loss: Option<f64>,
}

/// Wait Finish: one follower trade at a time. Just Follow: copy every match, up to a cap.
#[derive(Serialize, Deserialize, Type, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub enum FollowMode {
    #[default]
    WaitFinish,
    JustFollow,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SessionSettings {
    pub pattern: String,
    /// Off: every master buy is copied; the log is still recorded.
    #[serde(default = "yes")]
    pub pattern_enabled: bool,
    pub stake: StakeSettings,
    pub filter: TradeFilter,
    pub limits: Limits,
    #[serde(default)]
    pub follow_mode: FollowMode,
    /// Used only in Just Follow.
    #[serde(default = "three")]
    pub max_open_trades: u32,
}

fn yes() -> bool {
    true
}

fn three() -> u32 {
    3
}

impl Default for SessionSettings {
    fn default() -> Self {
        Self {
            pattern: "1".into(),
            pattern_enabled: yes(),
            stake: StakeSettings::default(),
            filter: TradeFilter::default(),
            limits: Limits::default(),
            follow_mode: FollowMode::default(),
            max_open_trades: three(),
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
    /// Every problem at once, for the settings form. Ranges follow the Laravel app. The pattern is
    /// `None` when it is turned off.
    pub fn validate(&self) -> Result<Option<Pattern>, Vec<FieldError>> {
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

        let pattern = self
            .pattern_enabled
            .then(|| Pattern::parse(&self.pattern))
            .transpose();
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

        if self.follow_mode == FollowMode::JustFollow {
            // A stake that depends on the last result needs that result before the next trade.
            check(
                !s.depends_on_results(),
                "followMode",
                "Martingale and compound need Wait Finish (one open trade).".into(),
            );
            check(
                (1..=MAX_OPEN_TRADES).contains(&self.max_open_trades),
                "maxOpenTrades",
                format!("Between 1 and {MAX_OPEN_TRADES}."),
            );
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
    /// A connection was lost for good (e.g. the token was revoked).
    ConnectionLost,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionState {
    Armed,
    /// The log keeps recording and open slots keep tracking; nothing new is copied.
    Paused,
    Stopped(StopReason),
}

/// One follower copy, from the order until it settles or fails.
#[derive(Debug, Clone, PartialEq)]
pub enum Slot {
    BuySent,
    /// The buy may have opened a contract: reconciled, never re-sent.
    BuyUnknown,
    Open {
        contract_id: String,
    },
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
    /// Paused, stopping or stopped.
    NotArmed,
    /// As many copies are open as the follow mode allows.
    AtCapacity,
    NoMatch,
    Filtered,
    StopLossBudgetSpent,
    /// The open copies could already use up the trade or loss limit.
    LimitReserved,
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
    /// Set when this settlement ended the session.
    pub stopped: Option<StopReason>,
}

#[derive(Debug)]
pub struct Session {
    settings: SessionSettings,
    /// `None` when the pattern is off: every master buy is a match.
    pattern: Option<Pattern>,
    state: SessionState,
    /// match_id → the follower copy for that match.
    slots: BTreeMap<String, Slot>,
    /// match_id → the stake placed, while its slot exists.
    stakes: BTreeMap<String, f64>,
    /// Outcomes since the last match: what the pattern is matched against.
    log: MasterLog,
    stats: Stats,
    streak: Streak,
    stop_requested: bool,
    /// The first auto-stop limit reached while copies were still open: kept until the session stops.
    limit_hit: Option<StopReason>,
}

impl Session {
    pub fn start(settings: SessionSettings) -> Result<Self, Vec<FieldError>> {
        let pattern = settings.validate()?;

        Ok(Self {
            settings,
            pattern,
            state: SessionState::Armed,
            slots: BTreeMap::new(),
            stakes: BTreeMap::new(),
            log: MasterLog::default(),
            stats: Stats::default(),
            streak: Streak::default(),
            stop_requested: false,
            limit_hit: None,
        })
    }

    pub fn state(&self) -> &SessionState {
        &self.state
    }

    pub fn slots(&self) -> &BTreeMap<String, Slot> {
        &self.slots
    }

    /// What the copies not yet settled could lose: the sum of their stakes.
    pub fn stake_at_risk(&self) -> f64 {
        round2(self.stakes.values().sum())
    }

    pub fn max_open(&self) -> usize {
        match self.settings.follow_mode {
            FollowMode::WaitFinish => 1,
            FollowMode::JustFollow => self.settings.max_open_trades as usize,
        }
    }

    pub fn log(&self) -> &MasterLog {
        &self.log
    }

    pub fn pattern(&self) -> Option<&Pattern> {
        self.pattern.as_ref()
    }

    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    pub fn is_stopped(&self) -> bool {
        matches!(self.state, SessionState::Stopped(_))
    }

    /// Why the session will stop once its open copies finish; `None` while it may still copy, and
    /// once it has stopped.
    pub fn stopping(&self) -> Option<StopReason> {
        if self.is_stopped() {
            return None;
        }
        self.limit_hit
            .or(self.stop_requested.then_some(StopReason::User))
    }

    pub fn pause(&mut self) -> bool {
        if self.state != SessionState::Armed || self.stopping().is_some() {
            return false;
        }
        self.state = SessionState::Paused;
        true
    }

    /// Back to copying. The log is cleared, so outcomes from the pause never trigger a copy.
    pub fn resume(&mut self) -> bool {
        if self.state != SessionState::Paused {
            return false;
        }
        self.state = SessionState::Armed;
        self.log.clear();
        true
    }

    /// Master outcomes keep being recorded while copies are open and while paused.
    pub fn on_master_outcome(&mut self, win: bool) {
        if self.is_stopped() {
            return;
        }
        self.log.push(win);
    }

    /// Whether a master buy right now could become a copy: worth fetching its contract details.
    pub fn wants_copy(&self) -> bool {
        self.matches_now() && self.slots.len() < self.max_open()
    }

    /// Armed and the pattern matches (or is off), whether or not a slot is free.
    pub fn matches_now(&self) -> bool {
        self.copying() && self.pattern_matches()
    }

    /// Decide on copying a master buy. On `Place` the log is cleared and a slot waits for the buy result.
    pub fn on_master_contract(&mut self, contract: CopyContract, match_id: String) -> CopyDecision {
        if !self.copying() {
            return CopyDecision::Skip(SkipReason::NotArmed);
        }
        if self.slots.len() >= self.max_open() {
            return CopyDecision::Skip(SkipReason::AtCapacity);
        }
        if !self.pattern_matches() {
            return CopyDecision::Skip(SkipReason::NoMatch);
        }
        if !self
            .settings
            .filter
            .allows(&contract.symbol, &contract.contract_type)
        {
            return CopyDecision::Skip(SkipReason::Filtered);
        }

        let l = &self.settings.limits;
        let open = self.slots.len() as u32;
        if l.max_trades
            .is_some_and(|max| self.stats.trades + open >= max)
            || l.max_losses
                .is_some_and(|max| self.stats.losses + open >= max)
        {
            return CopyDecision::Skip(SkipReason::LimitReserved);
        }

        let stake = self
            .settings
            .stake
            .stake_for(self.streak, contract.buy_price);
        let Some(stake) = fit_to_stop_loss(
            stake,
            l.stop_loss,
            round2(self.stats.profit - self.stake_at_risk()),
        ) else {
            return CopyDecision::Skip(SkipReason::StopLossBudgetSpent);
        };

        let order = MatchOrder {
            match_id: match_id.clone(),
            log_snapshot: self.log.to_string(),
            pattern: self
                .pattern
                .as_ref()
                .map(Pattern::to_string)
                .unwrap_or_default(),
            contract,
            stake,
        };
        self.log.clear();
        self.stats.matches += 1;
        self.slots.insert(match_id.clone(), Slot::BuySent);
        self.stakes.insert(match_id, stake);

        CopyDecision::Place(Box::new(order))
    }

    /// Deriv confirmed the follower buy (directly, or found it while reconciling an unknown buy).
    pub fn on_buy_accepted(&mut self, match_id: &str, contract_id: String) -> bool {
        match self.slots.get_mut(match_id) {
            Some(slot @ (Slot::BuySent | Slot::BuyUnknown)) => {
                *slot = Slot::Open { contract_id };
                true
            }
            _ => false,
        }
    }

    /// The buy's outcome is unknown (socket lost or no answer): it must be reconciled, never re-sent.
    pub fn on_buy_unknown(&mut self, match_id: &str) -> bool {
        match self.slots.get_mut(match_id) {
            Some(slot @ Slot::BuySent) => {
                *slot = Slot::BuyUnknown;
                true
            }
            _ => false,
        }
    }

    /// Deriv refused the buy, or reconciling showed no contract was opened.
    pub fn on_buy_failed(&mut self, match_id: &str) -> bool {
        if !matches!(
            self.slots.get(match_id),
            Some(Slot::BuySent | Slot::BuyUnknown)
        ) {
            return false;
        }
        self.remove_slot(match_id);
        self.stop_if_done();
        true
    }

    pub fn on_follower_settled(&mut self, match_id: &str, profit: f64) -> Option<Settlement> {
        if !matches!(self.slots.get(match_id), Some(Slot::Open { .. })) {
            return None;
        }
        self.remove_slot(match_id);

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

        if self.limit_hit.is_none() {
            self.limit_hit = self.limit_reached();
        }

        Some(Settlement {
            match_id: match_id.into(),
            win,
            profit,
            stopped: self.stop_if_done(),
        })
    }

    /// Stop now when nothing is open; otherwise copy nothing new and stop once the open copies finish.
    pub fn request_stop(&mut self) {
        if self.is_stopped() {
            return;
        }
        self.stop_requested = true;
        self.stop_if_done();
    }

    /// End the session now, even mid-trade: used when a connection is gone for good. An open
    /// contract still settles on Deriv; it is just no longer tracked here.
    pub fn abort(&mut self, reason: StopReason) {
        self.stop_requested = true;
        self.state = SessionState::Stopped(reason);
    }

    /// Armed, with no stop pending.
    fn copying(&self) -> bool {
        self.state == SessionState::Armed && self.stopping().is_none()
    }

    fn pattern_matches(&self) -> bool {
        self.pattern.as_ref().is_none_or(|p| p.matches(&self.log))
    }

    fn remove_slot(&mut self, match_id: &str) {
        self.slots.remove(match_id);
        self.stakes.remove(match_id);
    }

    /// Stop once a stop is pending and no copy is left to track. Returns the reason when it stopped.
    fn stop_if_done(&mut self) -> Option<StopReason> {
        let reason = self.stopping()?;
        if !self.slots.is_empty() {
            return None;
        }
        self.state = SessionState::Stopped(reason);
        Some(reason)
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

    fn just_follow(pattern: &str, max_open: u32) -> SessionSettings {
        SessionSettings {
            follow_mode: FollowMode::JustFollow,
            max_open_trades: max_open,
            ..settings(pattern)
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

    fn is_idle(session: &Session) -> bool {
        session.state() == &SessionState::Armed && session.slots().is_empty()
    }

    fn is_open(session: &Session, match_id: &str) -> bool {
        matches!(session.slots()[match_id], Slot::Open { .. })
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
        assert_eq!(session.slots()["match-1"], Slot::BuySent);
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
        assert_eq!(skip(&mut session), SkipReason::AtCapacity, "buy sent");
        session.on_buy_unknown("a");
        assert_eq!(skip(&mut session), SkipReason::AtCapacity, "buy unknown");
        session.on_buy_accepted("a", "f1".into());
        assert_eq!(skip(&mut session), SkipReason::AtCapacity, "trade open");
        assert!(!session.wants_copy());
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
        assert!(
            !session.on_buy_unknown("a"),
            "an open trade cannot become unknown"
        );
        assert!(is_open(&session, "a"));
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
        assert!(is_idle(&session));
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
            assert_eq!(session.state(), &SessionState::Stopped(expected));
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
        assert!(is_open(&session, "a"), "still tracking the open trade");
        assert_eq!(session.stopping(), Some(StopReason::User));
        feed(&mut session, "1");
        assert_eq!(skip(&mut session), SkipReason::NotArmed);

        let settled = session.on_follower_settled("a", 1.0).unwrap();
        assert_eq!(settled.stopped, Some(StopReason::User));
        assert_eq!(session.stats().wins, 1, "the trade still counts");
        assert_eq!(session.stopping(), None);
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
        assert_eq!(session.state(), &SessionState::Stopped(StopReason::User));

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
        assert_eq!(session.state(), &SessionState::Stopped(StopReason::User));
    }

    // ─── Slots, pause, optional pattern, reserved limits ─────────────────────

    #[test]
    fn just_follow_places_up_to_max_open() {
        let mut session = Session::start(just_follow("1", 2)).unwrap();
        assert_eq!(session.max_open(), 2);

        feed(&mut session, "1");
        place(&mut session, "a");
        feed(&mut session, "1");
        place(&mut session, "b");
        feed(&mut session, "1");
        assert!(!session.wants_copy());
        assert_eq!(skip(&mut session), SkipReason::AtCapacity);
        assert_eq!(session.slots().len(), 2);
    }

    #[test]
    fn wait_finish_allows_one_open() {
        let mut session = Session::start(settings("1")).unwrap();
        assert_eq!(session.max_open(), 1);
        feed(&mut session, "1");
        place(&mut session, "a");
        session.on_buy_accepted("a", "f".into());

        feed(&mut session, "1");
        assert_eq!(skip(&mut session), SkipReason::AtCapacity);
    }

    #[test]
    fn pause_blocks_copies_and_keeps_log() {
        let mut session = Session::start(settings("1")).unwrap();
        assert!(session.pause());
        assert_eq!(session.state(), &SessionState::Paused);

        feed(&mut session, "1");
        assert_eq!(session.log().to_string(), "1");
        assert!(!session.wants_copy());
        assert_eq!(skip(&mut session), SkipReason::NotArmed);

        assert!(session.resume());
        assert!(session.log().is_empty(), "resume clears the log");
        assert_eq!(session.state(), &SessionState::Armed);
        assert!(!session.resume(), "already armed");
    }

    #[test]
    fn pattern_off_copies_every_buy() {
        let mut session = Session::start(SessionSettings {
            pattern_enabled: false,
            ..settings("1")
        })
        .unwrap();
        assert!(session.pattern().is_none());
        assert!(session.wants_copy());
        let order = place(&mut session, "a");
        assert_eq!(order.log_snapshot, "");
        assert_eq!(order.pattern, "");
    }

    #[test]
    fn pattern_off_ignores_an_invalid_pattern() {
        assert!(
            Session::start(SessionSettings {
                pattern_enabled: false,
                ..settings("")
            })
            .is_ok()
        );
    }

    #[test]
    fn pattern_off_still_clears_the_log_on_a_copy() {
        let mut session = Session::start(SessionSettings {
            pattern_enabled: false,
            ..settings("1")
        })
        .unwrap();
        feed(&mut session, "10");
        assert_eq!(place(&mut session, "a").log_snapshot, "10");
        assert!(session.log().is_empty());
    }

    #[test]
    fn stop_loss_reserves_open_stakes() {
        let mut session = Session::start(SessionSettings {
            stake: StakeSettings {
                stake: 6.0,
                max_stake: 50.0,
                ..Default::default()
            },
            limits: Limits {
                stop_loss: Some(10.0),
                ..Default::default()
            },
            ..just_follow("1", 3)
        })
        .unwrap();

        feed(&mut session, "1");
        assert_eq!(place(&mut session, "a").stake, 6.0);
        feed(&mut session, "1");
        assert_eq!(place(&mut session, "b").stake, 4.0);
        assert_eq!(session.stake_at_risk(), 10.0);
        feed(&mut session, "1");
        assert_eq!(skip(&mut session), SkipReason::StopLossBudgetSpent);
    }

    #[test]
    fn max_trades_reserves_open_copies() {
        let mut session = Session::start(SessionSettings {
            limits: Limits {
                max_trades: Some(2),
                ..Default::default()
            },
            ..just_follow("1", 3)
        })
        .unwrap();

        feed(&mut session, "1");
        place(&mut session, "a");
        feed(&mut session, "1");
        place(&mut session, "b");
        feed(&mut session, "1");
        assert_eq!(skip(&mut session), SkipReason::LimitReserved);
    }

    #[test]
    fn max_losses_reserves_open_copies() {
        let mut session = Session::start(SessionSettings {
            limits: Limits {
                max_losses: Some(1),
                ..Default::default()
            },
            ..just_follow("1", 3)
        })
        .unwrap();

        feed(&mut session, "1");
        place(&mut session, "a");
        feed(&mut session, "1");
        assert_eq!(skip(&mut session), SkipReason::LimitReserved);
    }

    #[test]
    fn limit_hit_with_open_copies_stops_after_last_settles() {
        let mut session = Session::start(SessionSettings {
            limits: Limits {
                max_trades: Some(2),
                ..Default::default()
            },
            ..just_follow("1", 2)
        })
        .unwrap();
        feed(&mut session, "1");
        place(&mut session, "a");
        feed(&mut session, "1");
        place(&mut session, "b");
        session.on_buy_accepted("a", "fa".into());
        session.on_buy_accepted("b", "fb".into());

        let a = session.on_follower_settled("a", -1.0).unwrap();
        assert_eq!(a.stopped, None);
        assert!(!session.is_stopped());

        let b = session.on_follower_settled("b", 1.0).unwrap();
        assert_eq!(b.stopped, Some(StopReason::MaxTrades));
        assert_eq!(
            session.state(),
            &SessionState::Stopped(StopReason::MaxTrades)
        );
    }

    #[test]
    fn take_profit_with_open_copies_stops_after_last_settles() {
        let mut session = Session::start(SessionSettings {
            limits: Limits {
                take_profit: Some(1.0),
                ..Default::default()
            },
            ..just_follow("1", 2)
        })
        .unwrap();
        feed(&mut session, "1");
        place(&mut session, "a");
        feed(&mut session, "1");
        place(&mut session, "b");
        session.on_buy_accepted("a", "fa".into());
        session.on_buy_accepted("b", "fb".into());

        assert_eq!(session.on_follower_settled("a", 5.0).unwrap().stopped, None);
        assert_eq!(session.stopping(), Some(StopReason::TakeProfit));
        feed(&mut session, "1");
        assert!(!session.wants_copy());
        assert_eq!(skip(&mut session), SkipReason::NotArmed);
        assert!(!session.is_stopped());

        // The first stop reason reached is kept, whatever B does.
        // B's loss takes the profit back under the take profit: the reason stays latched.
        let b = session.on_follower_settled("b", -4.5).unwrap();
        assert_eq!(session.stats().profit, 0.5);
        assert_eq!(b.stopped, Some(StopReason::TakeProfit));
        assert_eq!(
            session.state(),
            &SessionState::Stopped(StopReason::TakeProfit)
        );
    }

    #[test]
    fn just_follow_is_rejected_only_when_the_stake_follows_results() {
        let stake = |change: fn(&mut StakeSettings)| {
            let mut stake = StakeSettings {
                multiplier: 2.0,
                ..Default::default()
            };
            change(&mut stake);
            SessionSettings {
                stake,
                ..just_follow("1", 2)
            }
        };
        for bad in [
            stake(|s| s.max_martingale = 2),
            stake(|s| s.max_compound = 2),
        ] {
            let errors = bad.validate().unwrap_err();
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].field, "followMode");
            assert_eq!(
                errors[0].message,
                "Martingale and compound need Wait Finish (one open trade)."
            );
        }
        for (fine, why) in [
            (stake(|_| {}), "multiplier alone keeps the stake fixed"),
            (
                stake(|s| {
                    s.multiplier = 1.0;
                    s.max_compound = 2;
                    s.max_martingale = 2;
                }),
                "multiplier 1 keeps the stake fixed",
            ),
            (
                stake(|s| {
                    s.safe_mode = true;
                    s.max_compound = 2;
                    s.max_martingale = 2;
                }),
                "safe mode keeps the stake fixed",
            ),
            (
                stake(|s| {
                    s.follow_master_stake = true;
                    s.max_compound = 2;
                    s.max_martingale = 2;
                }),
                "the master's stake ignores results",
            ),
        ] {
            assert!(fine.validate().is_ok(), "{why}");
        }
        assert!(
            SessionSettings {
                stake: StakeSettings {
                    multiplier: 2.0,
                    max_martingale: 2,
                    ..Default::default()
                },
                ..settings("1")
            }
            .validate()
            .is_ok(),
            "fine with Wait Finish"
        );
    }

    #[test]
    fn max_open_trades_must_be_between_1_and_10_in_just_follow() {
        for bad in [0, 11] {
            let errors = just_follow("1", bad).validate().unwrap_err();
            assert_eq!(errors[0].field, "maxOpenTrades");
        }
        assert!(just_follow("1", 10).validate().is_ok());
    }

    #[test]
    fn stop_with_open_copies_waits() {
        let mut session = Session::start(just_follow("1", 2)).unwrap();
        feed(&mut session, "1");
        place(&mut session, "a");
        session.on_buy_accepted("a", "fa".into());

        session.request_stop();
        assert!(!session.is_stopped());
        feed(&mut session, "1");
        assert_eq!(skip(&mut session), SkipReason::NotArmed);

        let settled = session.on_follower_settled("a", 1.0).unwrap();
        assert_eq!(settled.stopped, Some(StopReason::User));
        assert_eq!(session.state(), &SessionState::Stopped(StopReason::User));
    }

    #[test]
    fn a_stop_while_paused_with_nothing_open_is_immediate() {
        let mut session = Session::start(settings("1")).unwrap();
        session.pause();
        session.request_stop();
        assert_eq!(session.state(), &SessionState::Stopped(StopReason::User));
    }

    #[test]
    fn old_settings_load_with_the_new_defaults() {
        let old = serde_json::json!({
            "pattern": "10",
            "stake": StakeSettings::default(),
            "filter": TradeFilter::default(),
            "limits": Limits::default(),
        });
        let settings: SessionSettings = serde_json::from_value(old).unwrap();
        assert!(settings.pattern_enabled);
        assert_eq!(settings.follow_mode, FollowMode::WaitFinish);
        assert_eq!(settings.max_open_trades, 3);
    }
}
