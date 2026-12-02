//! A sliding one-minute window for Deriv's trade bucket (`proposal`, `proposal_open_contract`, `buy`,
//! `sell`), shared by both accounts because Deriv counts per user and both may belong to one person.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use tokio::time::{Instant, sleep_until};

const WINDOW: Duration = Duration::from_secs(60);

/// Live docs (2026-12-02) give 80 per minute for the trade bucket; an older capture said 360.
pub const TRADE_BUCKET_PER_MINUTE: usize = 80;

pub struct RateLimiter {
    per_window: usize,
    sent: Mutex<VecDeque<Instant>>,
}

impl RateLimiter {
    pub fn new(per_minute: usize) -> Self {
        Self {
            per_window: per_minute.max(1),
            sent: Mutex::new(VecDeque::new()),
        }
    }

    /// Wait until one more request fits in the last minute, then count it.
    pub async fn acquire(&self) {
        loop {
            let wait_until = {
                let mut sent = self.sent.lock().unwrap();
                let now = Instant::now();
                while sent
                    .front()
                    .is_some_and(|&at| now.duration_since(at) >= WINDOW)
                {
                    sent.pop_front();
                }

                if sent.len() < self.per_window {
                    sent.push_back(now);
                    return;
                }

                *sent.front().expect("full window is not empty") + WINDOW
            };

            sleep_until(wait_until).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn waits_once_the_window_is_full() {
        let limiter = RateLimiter::new(2);
        let start = Instant::now();

        limiter.acquire().await;
        limiter.acquire().await;
        assert_eq!(start.elapsed(), Duration::ZERO);

        limiter.acquire().await;
        assert_eq!(start.elapsed(), WINDOW);
    }
}
