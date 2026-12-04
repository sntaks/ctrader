//! End to end against the mock Deriv: master trades in, follower buys out, settlement back.

mod mock_deriv;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use deriv_copy_trader_lib::deriv::limiter::RateLimiter;
use deriv_copy_trader_lib::deriv::{ClientConfig, ClientHandle, DerivConfig, RestClient};
use deriv_copy_trader_lib::engine::claims::{Claims, RecoveryClaim};
use deriv_copy_trader_lib::engine::outcomes::Outcome;
use deriv_copy_trader_lib::engine::runner::{
    BoughtContract, EngineConfig, EngineHandle, EngineSink, EngineSnapshot, MatchRecord,
    MatchStatus, SessionStart,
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
    launch_with(settings, refuse_start, &[100, 300, 600]).await
}

/// Start with this reconcile schedule (ms), to drive the searches explicitly.
async fn start_with(settings: SessionSettings, reconcile_ms: &[u64]) -> Harness {
    let (harness, started) = launch_with(settings, false, reconcile_ms).await;
    started.expect("session starts");
    harness
}

fn engine_config(reconcile_ms: &[u64]) -> EngineConfig {
    EngineConfig {
        reconcile_delays: reconcile_ms
            .iter()
            .map(|&ms| Duration::from_millis(ms))
            .collect(),
        retry_delay: Duration::from_millis(200),
        ..Default::default()
    }
}

async fn launch_with(
    settings: SessionSettings,
    refuse_start: bool,
    reconcile_ms: &[u64],
) -> (Harness, Result<(), StartError>) {
    launch_configured(
        settings,
        refuse_start,
        engine_config(reconcile_ms),
        Claims::default(),
    )
    .await
}

async fn launch_configured(
    settings: SessionSettings,
    refuse_start: bool,
    engine_config: EngineConfig,
    claims: Claims,
) -> (Harness, Result<(), StartError>) {
    launch_on(mock_deriv::start().await, settings, refuse_start, engine_config, claims).await
}

/// Start against this mock, which may already hold contracts.
async fn launch_on(
    mock: Arc<Mock>,
    settings: SessionSettings,
    refuse_start: bool,
    engine_config: EngineConfig,
    claims: Claims,
) -> (Harness, Result<(), StartError>) {
    let rest = RestClient::new(DerivConfig {
        rest_base: mock.base(),
        app_id: Some(mock_deriv::APP_ID.into()),
    });
    let (sink, out) = mpsc::unbounded_channel();
    let engine = EngineHandle::spawn(
        Box::new(ChannelSink(sink, refuse_start)),
        Arc::new(RateLimiter::new(80)),
        claims,
        engine_config,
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

impl Harness {
    /// A master win, then a master buy that matches the pattern `1`.
    async fn trigger_match(&mut self) {
        self.master_wins().await;
        self.snapshot_where(|s| s.log == "1", "master win").await;
        self.mock.master_buys(digit_contract(), 2.0, true);
    }

    /// No match record reaches `Open` within `ms`.
    async fn none_open_within(&mut self, ms: u64, what: &str) {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
        while let Ok(Some(out)) = tokio::time::timeout_at(deadline, self.out.recv()).await {
            if let Out::Match(m) = out {
                assert_ne!(m.status, MatchStatus::Open, "{what}: {m:?}");
            }
        }
    }
}

const NEVER: u64 = 60_000;

#[tokio::test]
async fn a_search_result_claimed_meanwhile_is_searched_again_not_failed() {
    // One search per unknown buy: before the fix, a claimed result used it up and failed the copy.
    let mut h = start_with(just_follow("1", 2), &[100]).await;

    // X: bought, its answer held back.
    *h.mock.buy_mode.lock().unwrap() = BuyMode::Hold;
    h.trigger_match().await;
    eventually(|| h.mock.buys.load(Ordering::SeqCst) == 1, "X opened").await;
    let x_contract = h.mock.follower_contracts()[0];

    // Y: bought, but answered without a contract ID. Its search lists X's contract first.
    h.mock.hold_searches.store(true, Ordering::SeqCst);
    *h.mock.buy_mode.lock().unwrap() = BuyMode::NoContractId { open: true };
    h.trigger_match().await;
    let y = h
        .match_where(|m| m.status == MatchStatus::BuyUnknown, "Y unknown")
        .await;
    eventually(|| h.mock.received_of("portfolio") >= 1, "Y's search sent").await;
    let y_contract = h.mock.follower_contracts()[1];

    // X's answer lands while Y's search is out, claiming X's contract.
    h.mock.release_buys.store(true, Ordering::SeqCst);
    let x = h
        .match_where(|m| m.status == MatchStatus::Open, "X open")
        .await;
    assert_eq!(x.follower_contract_id, Some(x_contract.to_string()));
    h.mock.hold_searches.store(false, Ordering::SeqCst);

    let record = h
        .match_where(
            |m| m.match_id == y.match_id && m.status != MatchStatus::BuyUnknown,
            "Y resolved",
        )
        .await;
    assert_eq!(record.status, MatchStatus::Open);
    assert_eq!(record.follower_contract_id, Some(y_contract.to_string()));
    assert_eq!(h.mock.received_of("buy"), 2);
}

#[tokio::test]
async fn a_search_result_waits_while_an_identical_buy_awaits_its_answer() {
    let mut h = start_with(just_follow("1", 2), &[150, NEVER, NEVER]).await;

    // B: bought, its answer held back.
    *h.mock.buy_mode.lock().unwrap() = BuyMode::Hold;
    h.trigger_match().await;
    eventually(|| h.mock.buys.load(Ordering::SeqCst) == 1, "B opened").await;
    let b_contract = h.mock.follower_contracts()[0];

    // A: answered without a contract ID and opened nothing. Its searches see only B's contract.
    *h.mock.buy_mode.lock().unwrap() = BuyMode::NoContractId { open: false };
    h.trigger_match().await;
    let a = h
        .match_where(|m| m.status == MatchStatus::BuyUnknown, "A unknown")
        .await;
    eventually(
        || h.mock.received_of("portfolio") >= 2,
        "A searched twice, deferring",
    )
    .await;
    h.none_open_within(100, "nothing tied while B waits").await;

    h.mock.release_buys.store(true, Ordering::SeqCst);
    let b = h
        .match_where(|m| m.status == MatchStatus::Open, "B open")
        .await;
    assert_ne!(b.match_id, a.match_id);
    assert_eq!(b.follower_contract_id, Some(b_contract.to_string()));
    h.none_open_within(400, "A never takes B's contract").await;
    assert_eq!(h.mock.received_of("buy"), 2);
}

#[tokio::test]
async fn a_stream_buy_goes_to_the_oldest_unknown_copy() {
    let mut h = start_with(just_follow("1", 2), &[50, NEVER, NEVER]).await;
    h.mock.hide_positions.store(true, Ordering::SeqCst);
    *h.mock.buy_mode.lock().unwrap() = BuyMode::NoContractId { open: true };

    let mut unknown = Vec::new();
    for _ in 0..2 {
        h.trigger_match().await;
        let record = h
            .match_where(|m| m.status == MatchStatus::BuyUnknown, "unknown")
            .await;
        unknown.push(record.match_id);
    }
    let contracts = h.mock.follower_contracts();

    // The newer contract streams first: it still goes to the older copy.
    h.mock.announce_follower_buy(contracts[1]);
    let first = h
        .match_where(|m| m.status == MatchStatus::Open, "first tied")
        .await;
    assert_eq!(
        (first.match_id.as_str(), first.follower_contract_id.clone()),
        (unknown[0].as_str(), Some(contracts[1].to_string()))
    );

    h.mock.announce_follower_buy(contracts[0]);
    let second = h
        .match_where(|m| m.status == MatchStatus::Open, "second tied")
        .await;
    assert_eq!(
        (
            second.match_id.as_str(),
            second.follower_contract_id.clone()
        ),
        (unknown[1].as_str(), Some(contracts[0].to_string()))
    );
    assert_eq!(h.mock.received_of("buy"), 2);
}

#[tokio::test]
async fn a_stream_buy_is_left_to_an_identical_buy_still_awaiting_its_answer() {
    let mut h = start_with(just_follow("1", 2), &[50, NEVER, NEVER]).await;
    h.mock.hide_positions.store(true, Ordering::SeqCst);

    // A: unknown, with its own contract.
    *h.mock.buy_mode.lock().unwrap() = BuyMode::NoContractId { open: true };
    h.trigger_match().await;
    let a = h
        .match_where(|m| m.status == MatchStatus::BuyUnknown, "A unknown")
        .await;
    let a_contract = h.mock.follower_contracts()[0];

    // B: bought, its answer held back; its stream buy arrives first.
    *h.mock.buy_mode.lock().unwrap() = BuyMode::Hold;
    h.trigger_match().await;
    eventually(|| h.mock.buys.load(Ordering::SeqCst) == 2, "B opened").await;
    let b_contract = h.mock.follower_contracts()[1];
    h.mock.announce_follower_buy(b_contract);
    h.none_open_within(200, "B's contract not given to A").await;

    h.mock.release_buys.store(true, Ordering::SeqCst);
    let b = h
        .match_where(|m| m.status == MatchStatus::Open, "B open")
        .await;
    assert_eq!(b.follower_contract_id, Some(b_contract.to_string()));

    h.mock.announce_follower_buy(a_contract);
    let open = h
        .match_where(|m| m.status == MatchStatus::Open, "A open")
        .await;
    assert_eq!(
        (open.match_id, open.follower_contract_id),
        (a.match_id, Some(a_contract.to_string()))
    );
    assert_eq!(h.mock.received_of("buy"), 2);
}

#[tokio::test]
async fn a_master_result_from_the_pause_stays_out_of_the_log_after_resume() {
    let mut h = start(settings("1")).await;
    h.engine.pause();
    h.snapshot_where(|s| s.state == SessionStateView::Paused, "paused")
        .await;

    // Settles during the pause; its result is looked up slowly and lands after Resume.
    let unseen = h.mock.master_buys(digit_contract(), 1.0, false);
    h.mock.slow_lookups.lock().unwrap().insert(unseen, 400);
    h.mock.settle(unseen, 0.95);
    eventually(
        || h.mock.received_of("proposal_open_contract") >= 1,
        "lookup sent",
    )
    .await;
    h.engine.resume();
    h.snapshot_where(|s| s.state == SessionStateView::Armed, "resumed")
        .await;

    // Still recorded as a master result…
    timeout(Duration::from_secs(5), async {
        loop {
            if let Some(Out::Outcome(o)) = h.out.recv().await
                && o.contract_id == unseen.to_string()
            {
                return;
            }
        }
    })
    .await
    .expect("the result is recorded");
    // …but it is not in the log, so it cannot trigger a copy.
    let snapshot = h.engine.snapshot().await.unwrap();
    assert_eq!(snapshot.log, "");
    h.mock.master_buys(digit_contract(), 2.0, true);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(h.mock.received_of("buy"), 0);
}

#[tokio::test]
async fn a_buy_sent_long_after_its_match_is_still_reconciled() {
    // The match is stamped 300 s in the past, as if the buy then waited that long on the rate
    // limiter: only the moment the buy itself goes out bounds the search for its contract.
    let offset = Arc::new(AtomicI64::new(-300));
    let clock_offset = offset.clone();
    let config = EngineConfig {
        clock: Arc::new(move || {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64;
            (now + clock_offset.load(Ordering::SeqCst)) as u64
        }),
        ..engine_config(&[50, 100, 150])
    };
    let (mut h, started) = launch_configured(settings("1"), false, config, Claims::default()).await;
    started.expect("session starts");
    *h.mock.buy_mode.lock().unwrap() = BuyMode::DropBeforeReply;
    h.mock.hold_proposals.store(true, Ordering::SeqCst);

    h.trigger_match().await;
    eventually(|| h.mock.received_of("proposal") == 1, "proposal sent").await;
    offset.store(0, Ordering::SeqCst);
    h.mock.hold_proposals.store(false, Ordering::SeqCst);

    let record = h
        .match_where(
            |m| matches!(m.status, MatchStatus::Open | MatchStatus::BuyFailed),
            "resolved",
        )
        .await;
    assert_eq!(record.status, MatchStatus::Open);
    assert_eq!(h.mock.received_of("buy"), 1, "never re-sent");
}

#[tokio::test]
async fn a_repeated_master_buy_is_copied_once() {
    let mut h = start(SessionSettings {
        pattern_enabled: false,
        ..just_follow("1", 3)
    })
    .await;

    let original = h.mock.master_buys(digit_contract(), 2.0, true);
    h.mock.announce_master_buy(original);
    let sentinel = h.mock.master_buys(digit_contract(), 2.0, true);

    h.match_where(
        |m| m.master_contract_id == sentinel.to_string() && m.status == MatchStatus::Open,
        "the next master buy copied",
    )
    .await;
    assert_eq!(h.mock.received_of("proposal"), 2, "one copy per master trade");
    assert_eq!(h.mock.received_of("buy"), 2);
}

#[tokio::test]
async fn a_search_skips_a_contract_recovery_already_tied() {
    // An identical contract from an earlier session, tied by recovery but not saved yet.
    let mock = mock_deriv::start().await;
    let recovered = mock.follower_holds(digit_contract(), 1.0);
    let claims = Claims::default();
    assert!(claims.claim(&recovered.to_string()));
    let (mut h, started) =
        launch_on(mock, settings("1"), false, engine_config(&[50, 100, 150]), claims).await;
    started.expect("session starts");
    *h.mock.buy_mode.lock().unwrap() = BuyMode::DropBeforeReply;

    h.trigger_match().await;
    let record = h
        .match_where(
            |m| matches!(m.status, MatchStatus::Open | MatchStatus::BuyFailed),
            "resolved",
        )
        .await;
    let bought = *h.mock.follower_contracts().last().unwrap();
    assert_ne!(bought, recovered);
    assert_eq!(
        (record.status, record.follower_contract_id),
        (MatchStatus::Open, Some(bought.to_string()))
    );
    assert_eq!(h.mock.received_of("buy"), 1, "never re-sent");
}

#[tokio::test]
async fn derivs_buy_answer_wins_over_a_recovery_claim() {
    let claims = Claims::default();
    let (mut h, started) = launch_on(
        mock_deriv::start().await,
        settings("1"),
        false,
        engine_config(&[50, 100, 150]),
        claims.clone(),
    )
    .await;
    started.expect("session starts");
    *h.mock.buy_mode.lock().unwrap() = BuyMode::Hold;

    h.trigger_match().await;
    eventually(|| h.mock.buys.load(Ordering::SeqCst) == 1, "bought").await;
    // Recovery guesses this contract belongs to an old match before the answer lands.
    let bought = h.mock.follower_contracts()[0];
    assert!(claims.claim(&bought.to_string()));
    h.mock.release_buys.store(true, Ordering::SeqCst);

    let open = h
        .match_where(|m| m.status == MatchStatus::Open, "tracked from Deriv's answer")
        .await;
    assert_eq!(open.follower_contract_id, Some(bought.to_string()));
    assert_eq!(h.mock.received_of("buy"), 1, "never re-sent");
}

#[tokio::test]
async fn recovery_defers_while_a_matching_live_buy_is_unresolved() {
    use deriv_copy_trader_lib::recovery::Recovery;
    use deriv_copy_trader_lib::store::db::History;

    let claims = Claims::default();
    let (mut h, started) = launch_on(
        mock_deriv::start().await,
        settings("1"),
        false,
        engine_config(&[300, 400, 500]),
        claims.clone(),
    )
    .await;
    started.expect("session starts");

    // An earlier session on this follower left a buy just like the live one unconfirmed.
    let history = History::open_in_memory().unwrap();
    let session = history
        .start_session(
            &SessionStart {
                settings: SessionSettings::default(),
                master_account: mock_deriv::MASTER.into(),
                follower_account: mock_deriv::FOLLOWER.into(),
                currency: "USD".into(),
            },
            0,
        )
        .unwrap();
    let earlier = MatchRecord {
        match_id: "earlier".into(),
        matched_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as f64,
        master_contract_id: "1".into(),
        symbol: "R_50".into(),
        contract_type: "DIGITEVEN".into(),
        log_snapshot: "1".into(),
        pattern: "1".into(),
        stake: 1.0,
        status: MatchStatus::BuySent,
        follower_contract_id: None,
        profit: None,
        message: None,
        payout: None,
        duration: None,
        duration_unit: None,
        barrier: None,
        longcode: None,
    };
    history.upsert_match(session, &earlier, 0).unwrap();
    history.close_unfinished_sessions(1).unwrap();

    // The live buy opens a contract but its answer carries no ID: it waits for a search.
    *h.mock.buy_mode.lock().unwrap() = BuyMode::NoContractId { open: true };
    h.trigger_match().await;
    let live = h
        .match_where(|m| m.status == MatchStatus::BuyUnknown, "live buy unknown")
        .await;
    let live_contract = h.mock.follower_contracts()[0];

    // The follower reconnects and recovery runs before the live search.
    let (recovery_client, mut events) = ClientHandle::spawn(
        RestClient::new(DerivConfig {
            rest_base: h.mock.base(),
            app_id: Some(mock_deriv::APP_ID.into()),
        }),
        mock_deriv::TOKEN.into(),
        mock_deriv::FOLLOWER.into(),
        config(),
    );
    tokio::spawn(async move { while events.recv().await.is_some() {} });
    let recovery = Recovery::new(
        history.clone(),
        Arc::new(RateLimiter::new(80)),
        claims.clone(),
        Arc::new(|_| {}),
        Duration::from_millis(100),
    );
    // Had recovery tied the live contract, it would wait here for it to settle.
    timeout(Duration::from_secs(3), recovery.run(&recovery_client))
        .await
        .expect("recovery leaves the live buy's contract alone")
        .unwrap();

    let open = h
        .match_where(
            |m| m.match_id == live.match_id && m.status != MatchStatus::BuyUnknown,
            "live copy resolved",
        )
        .await;
    assert_eq!(
        (open.status, open.follower_contract_id),
        (MatchStatus::Open, Some(live_contract.to_string()))
    );
    h.none_open_within(200, "nothing else opens").await;
    assert_eq!(h.engine.snapshot().await.unwrap().open_count, 1);

    let earlier = history.find_match("earlier").unwrap().unwrap();
    assert_eq!(
        (earlier.status, earlier.follower_contract_id),
        (MatchStatus::BuySent, None)
    );
    assert_eq!(h.mock.received_of("buy"), 1, "never re-sent");
}

/// What recovery would find for a row bought like the live copy: true once no live buy defers it.
/// Takes and gives back its claim, so it can be asked again.
fn recovery_is_free(claims: &Claims, since: u64) -> bool {
    let wanted = BoughtContract {
        symbol: "R_50".into(),
        contract_type: "DIGITEVEN".into(),
        stake: 1.0,
    };
    match claims.claim_for_recovery("probe", &wanted, since) {
        RecoveryClaim::Claimed => {
            claims.release("probe");
            true
        }
        RecoveryClaim::Deferred => false,
        RecoveryClaim::Taken => panic!("nothing else holds the probe contract"),
    }
}

fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[tokio::test]
async fn a_failed_live_buy_stops_deferring_recovery() {
    let claims = Claims::default();
    let (mut h, started) = launch_configured(
        settings("1"),
        false,
        engine_config(&[300, 400, 500]),
        claims.clone(),
    )
    .await;
    started.expect("session starts");
    let since = unix_secs() - 10;
    *h.mock.buy_mode.lock().unwrap() = BuyMode::Reject("InsufficientBalance");

    h.trigger_match().await;
    h.match_where(|m| m.status == MatchStatus::BuyFailed, "buy failed")
        .await;

    eventually(
        || recovery_is_free(&claims, since),
        "recovery no longer deferred after the buy failed",
    )
    .await;
}

#[tokio::test]
async fn a_halted_run_stops_deferring_recovery() {
    let claims = Claims::default();
    let (mut h, started) = launch_configured(
        settings("1"),
        false,
        engine_config(&[300, 400, 500]),
        claims.clone(),
    )
    .await;
    started.expect("session starts");
    let since = unix_secs() - 10;
    *h.mock.buy_mode.lock().unwrap() = BuyMode::Hold;

    h.trigger_match().await;
    eventually(|| h.mock.received_of("buy") == 1, "live buy sent").await;
    assert!(
        !recovery_is_free(&claims, since),
        "the unanswered live buy defers recovery"
    );

    // Both connections are refused for good: the run halts with the buy still unanswered.
    h.mock.reject_token.store(true, Ordering::SeqCst);
    h.mock.drop_sockets();

    eventually(
        || recovery_is_free(&claims, since),
        "recovery no longer deferred after the run halted",
    )
    .await;
}
