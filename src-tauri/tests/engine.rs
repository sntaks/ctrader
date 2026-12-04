//! End to end against the mock Deriv: master trades in, follower buys out, settlement back.

mod mock_deriv;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use deriv_copy_trader_lib::deriv::limiter::RateLimiter;
use deriv_copy_trader_lib::deriv::{ClientConfig, ClientHandle, DerivConfig, RestClient};
use deriv_copy_trader_lib::engine::outcomes::Outcome;
use deriv_copy_trader_lib::engine::runner::{
    EngineConfig, EngineHandle, EngineSink, EngineSnapshot, MatchRecord, MatchStatus, SessionStart,
    SessionStateView, StartError,
};
use deriv_copy_trader_lib::engine::session::{FollowMode, Limits, SessionSettings, StopReason};
use deriv_copy_trader_lib::role::Role;
use mock_deriv::{BuyMode, Mock};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::timeout;

#[derive(Debug)]
enum Out {
    Snapshot(EngineSnapshot),
    Match(MatchRecord),
    Started(SessionStart),
    Ended(StopReason),
    Outcome(Outcome),
}

/// Sends everything to the test. With `refuse_start` set, saving a session fails.
struct ChannelSink(mpsc::UnboundedSender<Out>, bool);

impl EngineSink for ChannelSink {
    fn snapshot(&mut self, snapshot: &EngineSnapshot) {
        let _ = self.0.send(Out::Snapshot(snapshot.clone()));
    }

    fn session_started(&mut self, start: &SessionStart) -> Result<(), String> {
        if self.1 {
            return Err("disk full".into());
        }
        let _ = self.0.send(Out::Started(start.clone()));
        Ok(())
    }

    fn session_ended(&mut self, reason: StopReason) {
        let _ = self.0.send(Out::Ended(reason));
    }

    fn master_outcome(&mut self, outcome: &Outcome) {
        let _ = self.0.send(Out::Outcome(outcome.clone()));
    }

    fn record_match(&mut self, record: &MatchRecord) -> Result<(), String> {
        let _ = self.0.send(Out::Match(record.clone()));
        Ok(())
    }
}

struct Harness {
    mock: Arc<Mock>,
    engine: EngineHandle,
    out: mpsc::UnboundedReceiver<Out>,
}

fn config() -> ClientConfig {
    ClientConfig {
        ping_interval: Duration::from_secs(30),
        pong_timeout: Duration::from_secs(10),
        request_timeout: Duration::from_secs(2),
        backoff_base: Duration::from_millis(50),
        backoff_max: Duration::from_millis(200),
        healthy_after: Duration::from_secs(60),
    }
}

/// A digit contract the parser can copy.
fn digit_contract() -> Value {
    json!({"contract_type": "DIGITEVEN", "underlying_symbol": "R_50", "tick_count": 1})
}

async fn start(settings: SessionSettings) -> Harness {
    let (harness, started) = launch(settings, false).await;
    started.expect("session starts");
    harness
}

async fn launch(
    settings: SessionSettings,
    refuse_start: bool,
) -> (Harness, Result<(), StartError>) {
    let mock = mock_deriv::start().await;
    let rest = RestClient::new(DerivConfig {
        rest_base: mock.base(),
        app_id: Some(mock_deriv::APP_ID.into()),
    });
    let (sink, out) = mpsc::unbounded_channel();
    let engine = EngineHandle::spawn(
        Box::new(ChannelSink(sink, refuse_start)),
        Arc::new(RateLimiter::new(80)),
        EngineConfig {
            reconcile_delays: vec![
                Duration::from_millis(100),
                Duration::from_millis(300),
                Duration::from_millis(600),
            ],
            retry_delay: Duration::from_millis(200),
        },
    );

    let mut clients = Vec::new();
    for (role, account) in [
        (Role::Master, mock_deriv::MASTER),
        (Role::Follower, mock_deriv::FOLLOWER),
    ] {
        let (client, mut events) = ClientHandle::spawn(
            rest.clone(),
            mock_deriv::TOKEN.into(),
            account.into(),
            config(),
        );
        client
            .subscribe(json!({"transaction": 1, "subscribe": 1}))
            .await;
        let feed = engine.clone();
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                feed.feed(role, event);
            }
        });
        clients.push(client);
    }

    eventually(
        || mock.received_of("transaction") >= 2,
        "both accounts subscribed",
    )
    .await;
    let started = engine
        .start(
            settings,
            clients[0].clone(),
            clients[1].clone(),
            "USD".into(),
        )
        .await;

    (Harness { mock, engine, out }, started)
}

async fn eventually(condition: impl Fn() -> bool, what: &str) {
    timeout(Duration::from_secs(5), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for: {what}"));
}

impl Harness {
    async fn snapshot_where(
        &mut self,
        wanted: impl Fn(&EngineSnapshot) -> bool,
        what: &str,
    ) -> EngineSnapshot {
        timeout(Duration::from_secs(5), async {
            loop {
                if let Some(Out::Snapshot(s)) = self.out.recv().await
                    && wanted(&s)
                {
                    return s;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for snapshot: {what}"))
    }

    async fn match_where(
        &mut self,
        wanted: impl Fn(&MatchRecord) -> bool,
        what: &str,
    ) -> MatchRecord {
        timeout(Duration::from_secs(5), async {
            loop {
                if let Some(Out::Match(m)) = self.out.recv().await
                    && wanted(&m)
                {
                    return m;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for match: {what}"))
    }

    /// The master wins one trade, so the log reads `…1`.
    async fn master_wins(&mut self) {
        let contract = self.mock.master_buys(digit_contract(), 1.0, true);
        tokio::time::sleep(Duration::from_millis(50)).await;
        self.mock.settle(contract, 0.95);
    }

    async fn open_match(&mut self) -> MatchRecord {
        self.master_wins().await;
        self.snapshot_where(|s| s.log.ends_with('1'), "a master win logged")
            .await;
        self.mock.master_buys(digit_contract(), 2.0, true);
        self.match_where(|m| m.status == MatchStatus::Open, "follower contract open")
            .await
    }
}

fn settings(pattern: &str) -> SessionSettings {
    SessionSettings {
        pattern: pattern.into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn copies_the_next_master_buy_after_a_match_and_settles_it() {
    let mut h = start(settings("1")).await;

    // No outcome yet: the first master buy is not copied.
    h.mock.master_buys(digit_contract(), 1.0, true);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(h.mock.buys.load(Ordering::SeqCst), 0);

    let open = h.open_match().await;
    assert_eq!(open.log_snapshot, "1");
    assert_eq!(
        (
            open.symbol.as_str(),
            open.contract_type.as_str(),
            open.stake
        ),
        ("R_50", "DIGITEVEN", 1.0)
    );

    let proposal = &h.mock.requests_of("proposal")[0];
    assert_eq!(proposal["underlying_symbol"], "R_50");
    assert_eq!(proposal["contract_type"], "DIGITEVEN");
    assert_eq!(
        (
            proposal["duration"].clone(),
            proposal["duration_unit"].clone()
        ),
        (json!(1), json!("t"))
    );
    assert_eq!(proposal["currency"], "USD");

    let follower_contract: u64 = open.follower_contract_id.unwrap().parse().unwrap();
    h.mock.settle(follower_contract, 0.9);

    let won = h
        .match_where(|m| m.status == MatchStatus::Won, "follower won")
        .await;
    assert_eq!(won.profit, Some(0.9));
    let snapshot = h
        .snapshot_where(|s| s.stats.trades == 1, "stats updated")
        .await;
    assert_eq!(
        (snapshot.state, snapshot.stats.wins),
        (SessionStateView::Armed, 1)
    );
}

#[tokio::test]
async fn never_buys_twice_while_a_follower_trade_is_open() {
    let mut h = start(settings("1")).await;
    h.open_match().await;

    // The log matches again, and the master buys again, while the follower trade is open.
    h.master_wins().await;
    h.snapshot_where(|s| s.log == "1", "outcome logged while open")
        .await;
    h.mock.master_buys(digit_contract(), 1.0, true);
    tokio::time::sleep(Duration::from_millis(200)).await;

    assert_eq!(h.mock.buys.load(Ordering::SeqCst), 1);
    assert_eq!(h.mock.received_of("proposal"), 1);
}

#[tokio::test]
async fn recovers_an_open_contract_that_settled_during_a_disconnect() {
    let mut h = start(settings("1")).await;
    let open = h.open_match().await;
    let follower_contract: u64 = open.follower_contract_id.unwrap().parse().unwrap();

    h.mock.go_offline().await;
    h.mock.settle(follower_contract, -1.0); // nobody is listening
    h.mock.go_online();

    let lost = h
        .match_where(|m| m.status == MatchStatus::Lost, "settlement recovered")
        .await;
    assert_eq!(lost.profit, Some(-1.0));
    assert_eq!(h.mock.buys.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_lost_buy_reply_is_reconciled_without_buying_again() {
    let mut h = start(settings("1")).await;
    *h.mock.buy_mode.lock().unwrap() = BuyMode::DropBeforeReply;

    h.master_wins().await;
    h.snapshot_where(|s| s.log == "1", "master win").await;
    h.mock.master_buys(digit_contract(), 2.0, true);

    h.match_where(
        |m| m.status == MatchStatus::BuyUnknown,
        "buy outcome unknown",
    )
    .await;
    *h.mock.buy_mode.lock().unwrap() = BuyMode::Normal;

    let open = h
        .match_where(|m| m.status == MatchStatus::Open, "found by reconciling")
        .await;
    assert_eq!(
        open.follower_contract_id,
        Some(h.mock.follower_contracts()[0].to_string())
    );
    assert_eq!(h.mock.buys.load(Ordering::SeqCst), 1, "never re-sent");
    assert!(h.mock.received_of("portfolio") >= 1);
}

#[tokio::test]
async fn a_rejected_buy_fails_the_match_and_rearms() {
    let mut h = start(settings("1")).await;
    *h.mock.buy_mode.lock().unwrap() = BuyMode::Reject("InsufficientBalance");

    h.master_wins().await;
    h.snapshot_where(|s| s.log == "1", "master win").await;
    h.mock.master_buys(digit_contract(), 2.0, true);

    let failed = h
        .match_where(|m| m.status == MatchStatus::BuyFailed, "buy failed")
        .await;
    assert!(failed.message.unwrap().contains("enough balance"));
    let snapshot = h
        .snapshot_where(
            |s| s.state == SessionStateView::Armed && s.log.is_empty(),
            "re-armed",
        )
        .await;
    assert_eq!(snapshot.stats.trades, 0);
}

#[tokio::test]
async fn a_rate_limited_proposal_fails_without_buying() {
    let mut h = start(settings("1")).await;
    *h.mock.proposal_error.lock().unwrap() = Some("RateLimit");

    h.master_wins().await;
    h.snapshot_where(|s| s.log == "1", "master win").await;
    h.mock.master_buys(digit_contract(), 2.0, true);

    let failed = h
        .match_where(|m| m.status == MatchStatus::BuyFailed, "proposal refused")
        .await;
    assert!(failed.message.unwrap().contains("rate limit"));
    assert_eq!(h.mock.received_of("buy"), 0);
}

#[tokio::test]
async fn backfills_master_trades_settled_during_a_disconnect() {
    let mut h = start(settings("10")).await;
    let first = h.mock.master_buys(digit_contract(), 1.0, true);
    tokio::time::sleep(Duration::from_millis(50)).await;
    h.mock.settle(first, 0.95);
    h.snapshot_where(|s| s.log == "1", "first win").await;

    // While the master is offline it buys and loses; only the backfill can see it.
    h.mock.go_offline().await;
    let second = h.mock.master_buys(digit_contract(), 1.0, true);
    h.mock.settle(second, -1.0);
    h.mock.go_online();

    h.snapshot_where(|s| s.log == "10", "loss backfilled after the win")
        .await;
    assert!(h.mock.received_of("profit_table") >= 1);
}

#[tokio::test]
async fn scores_a_sale_whose_buy_was_never_seen() {
    let mut h = start(settings("11")).await;
    let before_start = h.mock.master_buys(digit_contract(), 1.0, false);
    h.mock.settle(before_start, 0.95);

    h.snapshot_where(|s| s.log == "1", "looked up and logged")
        .await;
}

#[tokio::test]
async fn an_auto_stop_limit_ends_the_session_after_settlement() {
    let mut h = start(SessionSettings {
        limits: Limits {
            max_trades: Some(1),
            ..Default::default()
        },
        ..settings("1")
    })
    .await;
    let open = h.open_match().await;
    h.mock
        .settle(open.follower_contract_id.unwrap().parse().unwrap(), 0.9);

    let snapshot = h
        .snapshot_where(|s| s.state == SessionStateView::Stopped, "stopped")
        .await;
    assert_eq!(snapshot.stop_reason, Some(StopReason::MaxTrades));
    assert!(!snapshot.running && !h.engine.is_running());
}

#[tokio::test]
async fn stop_mid_trade_waits_for_settlement() {
    let mut h = start(settings("1")).await;
    let open = h.open_match().await;

    h.engine.stop();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(h.engine.is_running(), "still tracking the open trade");

    h.mock
        .settle(open.follower_contract_id.unwrap().parse().unwrap(), 0.9);
    let snapshot = h
        .snapshot_where(
            |s| s.state == SessionStateView::Stopped,
            "stopped after settling",
        )
        .await;
    assert_eq!(
        (snapshot.stop_reason, snapshot.stats.wins),
        (Some(StopReason::User), 1)
    );
}

#[tokio::test]
async fn never_copies_while_an_earlier_master_result_is_still_loading() {
    let mut h = start(settings("1")).await;
    h.master_wins().await;
    h.snapshot_where(|s| s.log == "1", "master win").await;

    // A sale whose buy was never seen: its result (a loss) takes a while to look up…
    let unseen = h.mock.master_buys(digit_contract(), 1.0, false);
    h.mock.slow_lookups.lock().unwrap().insert(unseen, 500);
    h.mock.settle(unseen, -1.0);
    tokio::time::sleep(Duration::from_millis(50)).await;

    // …and the master buys again meanwhile. The log reads "1" but is really "10".
    h.mock.master_buys(digit_contract(), 1.0, true);

    h.snapshot_where(|s| s.log == "10", "the loss lands").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        h.mock.received_of("proposal"),
        0,
        "no copy decided on an incomplete log"
    );
}

#[tokio::test]
async fn an_unconfirmed_buy_is_searched_again_before_it_is_declared_failed() {
    let mut h = start(settings("1")).await;
    *h.mock.buy_mode.lock().unwrap() = BuyMode::DropBeforeReply;
    h.mock.hide_positions.store(true, Ordering::SeqCst);

    h.master_wins().await;
    h.snapshot_where(|s| s.log == "1", "master win").await;
    h.mock.master_buys(digit_contract(), 2.0, true);
    h.match_where(
        |m| m.status == MatchStatus::BuyUnknown,
        "buy outcome unknown",
    )
    .await;

    // The first search finds nothing (Deriv is slow to list the contract)…
    eventually(|| h.mock.received_of("profit_table") >= 1, "a first search").await;
    *h.mock.buy_mode.lock().unwrap() = BuyMode::Normal;
    h.mock.hide_positions.store(false, Ordering::SeqCst);

    // …a later one does. The match never shows as failed in between.
    let record = h
        .match_where(|m| m.status != MatchStatus::BuyUnknown, "resolved")
        .await;
    assert_eq!(record.status, MatchStatus::Open);
    assert_eq!(h.mock.buys.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_unconfirmed_buy_fails_only_after_every_search_misses() {
    let mut h = start(settings("1")).await;
    *h.mock.buy_mode.lock().unwrap() = BuyMode::DropBeforeReply;
    h.mock.hide_positions.store(true, Ordering::SeqCst);

    h.master_wins().await;
    h.snapshot_where(|s| s.log == "1", "master win").await;
    h.mock.master_buys(digit_contract(), 2.0, true);

    let failed = h
        .match_where(|m| m.status == MatchStatus::BuyFailed, "declared failed")
        .await;
    assert!(failed.message.unwrap().contains("no contract"));
    assert!(
        h.mock.received_of("portfolio") >= 3,
        "searched once per scheduled attempt"
    );
}

#[tokio::test]
async fn records_the_session_its_master_results_and_its_end() {
    let mut h = start(settings("00")).await;
    let contract = h.mock.master_buys(digit_contract(), 1.0, true);
    tokio::time::sleep(Duration::from_millis(50)).await;
    h.mock.settle(contract, 0.95);

    let mut started = Vec::new();
    let mut outcomes = Vec::new();
    let mut ended = Vec::new();
    let mut stopping = false;
    timeout(Duration::from_secs(5), async {
        while let Some(out) = h.out.recv().await {
            match out {
                Out::Started(s) => started.push((s.master_account, s.follower_account)),
                Out::Outcome(o) => outcomes.push((o.contract_id, o.win)),
                Out::Ended(reason) => ended.push(reason),
                Out::Snapshot(s) if s.log == "1" && !stopping => {
                    stopping = true;
                    h.engine.stop();
                }
                Out::Snapshot(s) if s.state == SessionStateView::Stopped => break,
                _ => {}
            }
        }
    })
    .await
    .expect("session stops");
    tokio::time::sleep(Duration::from_millis(50)).await;
    while let Ok(out) = h.out.try_recv() {
        if let Out::Ended(reason) = out {
            ended.push(reason);
        }
    }
    assert_eq!(
        started,
        [(
            mock_deriv::MASTER.to_string(),
            mock_deriv::FOLLOWER.to_string()
        )]
    );
    assert_eq!(outcomes, [(contract.to_string(), true)]);
    assert_eq!(ended, [StopReason::User]);
}

#[tokio::test]
async fn does_not_start_a_session_it_cannot_save() {
    let (h, started) = launch(settings("1"), true).await;
    assert!(matches!(started, Err(StartError::Storage(_))));
    assert!(!h.engine.is_running());
}

fn just_follow(pattern: &str, max_open: u32) -> SessionSettings {
    SessionSettings {
        follow_mode: FollowMode::JustFollow,
        max_open_trades: max_open,
        ..settings(pattern)
    }
}

#[tokio::test]
async fn just_follow_opens_a_second_copy_while_the_first_is_open() {
    let mut h = start(just_follow("1", 2)).await;
    let a = h.open_match().await;
    let b = h.open_match().await;
    assert_ne!(a.match_id, b.match_id);
    assert_ne!(a.follower_contract_id, b.follower_contract_id);
    assert_eq!(h.mock.buys.load(Ordering::SeqCst), 2);

    let open = h.engine.snapshot().await.unwrap();
    assert_eq!((open.open_count, open.max_open), (2, 2));

    for (record, profit) in [(a, 0.9), (b, -1.0)] {
        h.mock.settle(
            record.follower_contract_id.unwrap().parse().unwrap(),
            profit,
        );
    }
    let snapshot = h
        .snapshot_where(|s| s.stats.trades == 2, "both settled")
        .await;
    assert_eq!(
        (
            snapshot.stats.wins,
            snapshot.stats.losses,
            snapshot.open_count
        ),
        (1, 1, 0)
    );
    assert_eq!(snapshot.state, SessionStateView::Armed);
}

#[tokio::test]
async fn two_open_copies_survive_a_follower_drop() {
    let mut h = start(just_follow("1", 2)).await;
    let a = h.open_match().await;
    let b = h.open_match().await;

    h.mock.go_offline().await;
    h.mock
        .settle(a.follower_contract_id.unwrap().parse().unwrap(), 0.9);
    h.mock
        .settle(b.follower_contract_id.unwrap().parse().unwrap(), -1.0);
    h.mock.go_online();

    let mut settled = Vec::new();
    while settled.len() < 2 {
        let record = h
            .match_where(
                |m| matches!(m.status, MatchStatus::Won | MatchStatus::Lost),
                "settlements recovered",
            )
            .await;
        settled.push((record.match_id, record.status));
    }
    settled.sort_by_key(|(id, _)| *id != a.match_id);
    assert_eq!(
        settled,
        [
            (a.match_id.clone(), MatchStatus::Won),
            (b.match_id.clone(), MatchStatus::Lost)
        ]
    );
    assert_eq!(h.mock.received_of("buy"), 2);
}

#[tokio::test]
async fn two_unknown_buys_reconcile_to_different_contracts() {
    let mut h = start(just_follow("1", 2)).await;
    *h.mock.buy_mode.lock().unwrap() = BuyMode::DropBeforeReply;
    h.mock.hide_positions.store(true, Ordering::SeqCst);

    let mut unknown = Vec::new();
    for _ in 0..2 {
        h.master_wins().await;
        h.snapshot_where(|s| s.log == "1", "master win").await;
        eventually(
            || h.mock.open_sockets.load(Ordering::SeqCst) >= 2,
            "follower back",
        )
        .await;
        h.mock.master_buys(digit_contract(), 2.0, true);
        let record = h
            .match_where(
                |m| m.status == MatchStatus::BuyUnknown,
                "buy outcome unknown",
            )
            .await;
        unknown.push(record.match_id);
    }
    // Same symbol, type and stake: only the claimed set tells the two contracts apart.
    *h.mock.buy_mode.lock().unwrap() = BuyMode::Normal;
    h.mock.hide_positions.store(false, Ordering::SeqCst);

    let mut found = std::collections::HashMap::new();
    while found.len() < 2 {
        let record = h
            .match_where(|m| m.status == MatchStatus::Open, "found by reconciling")
            .await;
        found.insert(record.match_id, record.follower_contract_id.unwrap());
    }
    let mut contracts: Vec<String> = found.values().cloned().collect();
    contracts.sort();
    contracts.dedup();
    assert_eq!(contracts.len(), 2, "each match has its own contract");
    assert!(unknown.iter().all(|id| found.contains_key(id)));
    assert_eq!(h.mock.received_of("buy"), 2, "never re-sent");
}

#[tokio::test]
async fn pause_skips_copies_and_resume_clears_the_log() {
    let mut h = start(settings("1")).await;
    h.engine.pause();
    h.snapshot_where(|s| s.state == SessionStateView::Paused, "paused")
        .await;

    h.master_wins().await;
    h.snapshot_where(|s| s.log == "1", "logged while paused")
        .await;
    h.mock.master_buys(digit_contract(), 2.0, true);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(h.mock.received_of("proposal"), 0, "no copy while paused");

    h.engine.resume();
    let snapshot = h
        .snapshot_where(|s| s.state == SessionStateView::Armed, "resumed")
        .await;
    assert_eq!(snapshot.log, "");
    assert!(snapshot.running);
}
