//! Follower stake rules ported from Laravel's `CopyTradeJob`: fixed, follow-master, martingale and
//! compound, held between the Deriv minimum and the ceiling, then fitted to the stop-loss budget.

use serde::{Deserialize, Serialize};
use specta::Type;

pub const MIN_STAKE: f64 = 0.35;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum MaxMartingaleAction {
    /// Stop the session once the losing streak passes the last martingale level.
    Stop,
    /// Keep trading at the last martingale level.
    Continue,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct StakeSettings {
    pub stake: f64,
    pub follow_master_stake: bool,
    /// Turns martingale and compound off.
    pub safe_mode: bool,
    /// ≥ 1. Martingale and compound only apply when it is above 1.
    pub multiplier: f64,
    /// Consecutive follower losses before martingale starts (≥ 1).
    pub martingale_after: u32,
    /// Martingale levels; 0 = off.
    pub max_martingale: u32,
    pub on_max_martingale: MaxMartingaleAction,
    /// Compound levels after consecutive wins; 0 = off.
    pub max_compound: u32,
    pub max_stake: f64,
}

impl Default for StakeSettings {
    fn default() -> Self {
        Self {
            stake: 1.0,
            follow_master_stake: false,
            safe_mode: false,
            multiplier: 1.0,
            martingale_after: 1,
            max_martingale: 0,
            on_max_martingale: MaxMartingaleAction::Stop,
            max_compound: 0,
            max_stake: 1000.0,
        }
    }
}

/// The follower's current streak: settled results since the session started.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Streak {
    pub wins: u32,
    pub losses: u32,
}

impl StakeSettings {
    /// The stake to place, held between the Deriv minimum and `max_stake`.
    pub fn stake_for(&self, streak: Streak, master_buy_price: Option<f64>) -> f64 {
        self.uncapped(streak, master_buy_price)
            .min(self.max_stake)
            .max(MIN_STAKE)
    }

    /// Whether the stake can change with the follower's results: the exact cases where
    /// [`Self::uncapped`] reaches its martingale or compound branch. The UI's Just Follow lock
    /// (`needsWaitFinish` in SettingsForm.svelte) must use the same condition.
    pub fn depends_on_results(&self) -> bool {
        !self.follow_master_stake
            && !self.safe_mode
            && self.multiplier > 1.0
            && (self.max_martingale > 0 || self.max_compound > 0)
    }

    fn uncapped(&self, streak: Streak, master_buy_price: Option<f64>) -> f64 {
        if self.follow_master_stake {
            return master_buy_price.unwrap_or(self.stake).max(MIN_STAKE);
        }

        if self.safe_mode || self.multiplier <= 1.0 {
            return self.stake;
        }

        if self.max_martingale > 0 && streak.losses >= self.martingale_after {
            let level = (streak.losses - self.martingale_after + 1).min(self.max_martingale);
            return round2(self.stake * self.multiplier.powi(level as i32));
        }

        if self.max_compound > 0 && streak.wins > 0 {
            let level = streak.wins.min(self.max_compound);
            return round2(self.stake * self.multiplier.powi(level as i32));
        }

        self.stake
    }

    /// The losing streak has gone past the last martingale level and the settings say stop.
    pub fn martingale_exhausted(&self, streak: Streak) -> bool {
        self.max_martingale > 0
            && self.on_max_martingale == MaxMartingaleAction::Stop
            && !self.safe_mode
            && streak.losses >= self.martingale_after + self.max_martingale
    }
}

/// Cap the stake to what the stop loss still allows: `stop_loss + session_profit`, where the caller
/// passes the realised P/L minus the stakes still open. `None` means the budget is below the Deriv
/// minimum and the trade must be skipped.
pub fn fit_to_stop_loss(stake: f64, stop_loss: Option<f64>, session_profit: f64) -> Option<f64> {
    let Some(stop_loss) = stop_loss else {
        return Some(stake);
    };

    let budget = round2(stop_loss + session_profit);
    (budget >= MIN_STAKE).then(|| stake.min(budget))
}

pub fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn martingale() -> StakeSettings {
        StakeSettings {
            stake: 1.0,
            multiplier: 2.0,
            martingale_after: 2,
            max_martingale: 3,
            ..Default::default()
        }
    }

    fn losses(n: u32) -> Streak {
        Streak { wins: 0, losses: n }
    }

    #[test]
    fn fixed_stake_by_default() {
        assert_eq!(
            StakeSettings::default().stake_for(losses(5), Some(9.0)),
            1.0
        );
    }

    #[test]
    fn follows_the_master_stake() {
        let s = StakeSettings {
            follow_master_stake: true,
            stake: 2.0,
            ..Default::default()
        };
        assert_eq!(s.stake_for(Streak::default(), Some(7.5)), 7.5);
        assert_eq!(s.stake_for(Streak::default(), None), 2.0);
        assert_eq!(s.stake_for(Streak::default(), Some(0.1)), MIN_STAKE);
    }

    #[test]
    fn martingale_starts_after_the_threshold_and_caps_its_level() {
        let s = martingale();
        assert_eq!(s.stake_for(losses(1), None), 1.0);
        assert_eq!(s.stake_for(losses(2), None), 2.0);
        assert_eq!(s.stake_for(losses(3), None), 4.0);
        assert_eq!(s.stake_for(losses(4), None), 8.0);
        assert_eq!(s.stake_for(losses(9), None), 8.0);
    }

    #[test]
    fn compound_grows_after_wins() {
        let s = StakeSettings {
            stake: 1.0,
            multiplier: 1.5,
            max_compound: 2,
            ..Default::default()
        };
        assert_eq!(s.stake_for(Streak { wins: 1, losses: 0 }, None), 1.5);
        assert_eq!(s.stake_for(Streak { wins: 5, losses: 0 }, None), 2.25);
    }

    #[test]
    fn safe_mode_and_a_unit_multiplier_disable_progressions() {
        assert_eq!(
            StakeSettings {
                safe_mode: true,
                ..martingale()
            }
            .stake_for(losses(4), None),
            1.0
        );
        assert_eq!(
            StakeSettings {
                multiplier: 1.0,
                ..martingale()
            }
            .stake_for(losses(4), None),
            1.0
        );
    }

    #[test]
    fn stakes_are_held_between_the_minimum_and_the_ceiling() {
        let s = StakeSettings {
            max_stake: 5.0,
            ..martingale()
        };
        assert_eq!(s.stake_for(losses(4), None), 5.0);

        let followed = StakeSettings {
            follow_master_stake: true,
            max_stake: 5.0,
            ..Default::default()
        };
        assert_eq!(followed.stake_for(Streak::default(), Some(50.0)), 5.0);

        let tiny = StakeSettings {
            stake: 0.1,
            ..Default::default()
        };
        assert_eq!(tiny.stake_for(Streak::default(), None), MIN_STAKE);
    }

    #[test]
    fn martingale_stop_after_the_last_level() {
        let s = martingale();
        assert!(!s.martingale_exhausted(losses(4)));
        assert!(s.martingale_exhausted(losses(5)));
        assert!(
            !StakeSettings {
                on_max_martingale: MaxMartingaleAction::Continue,
                ..s.clone()
            }
            .martingale_exhausted(losses(9))
        );
        assert!(
            !StakeSettings {
                safe_mode: true,
                ..s
            }
            .martingale_exhausted(losses(9))
        );
    }

    #[test]
    fn stop_loss_budget_caps_or_skips() {
        assert_eq!(fit_to_stop_loss(4.0, None, -100.0), Some(4.0));
        assert_eq!(fit_to_stop_loss(4.0, Some(10.0), -7.0), Some(3.0));
        assert_eq!(fit_to_stop_loss(4.0, Some(10.0), -9.65), Some(0.35));
        assert_eq!(fit_to_stop_loss(4.0, Some(10.0), -9.66), None);
        assert_eq!(fit_to_stop_loss(4.0, Some(10.0), -10.0), None);
        assert_eq!(fit_to_stop_loss(4.0, Some(10.0), 5.0), Some(4.0));
    }
}
