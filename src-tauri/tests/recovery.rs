//! Trades left unfinished by an earlier run are looked up again, never bought.

mod mock_deriv;

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use deriv_copy_trader_lib::deriv::limiter::RateLimiter;
use deriv_copy_trader_lib::deriv::{
    ClientConfig, ClientEvent, ClientHandle, DerivConfig, RestClient,
};
use deriv_copy_trader_lib::engine::claims::Claims;
use deriv_copy_trader_lib::engine::runner::{MatchRecord, MatchStatus, SessionStart};
use deriv_copy_trader_lib::engine::session::SessionSettings;
use deriv_copy_trader_lib::recovery::{NOT_FOUND, Recovery};
use deriv_copy_trader_lib::store::db::History;
use mock_deriv::Mock;
use serde_json::{Value, json};
use tokio::time::timeout;

fn contract() -> Value {
    json!({"contract_type": "DIGITEVEN", "underlying_symbol": "R_50", "tick_count": 1})
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as f64
}

fn record(match_id: &str, status: MatchStatus, follower_contract_id: Option<u64>) -> MatchRecord {
    MatchRecord {
        match_id: match_id.into(),
        matched_at: now_ms(),
        master_contract_id: "1".into(),
        symbol: "R_50".into(),
        contract_type: "DIGITEVEN".into(),
        log_snapshot: "1".into(),
        pattern: "1".into(),
        stake: 1.0,
        status,
        follower_contract_id: follower_contract_id.map(|id| id.to_string()),
        profit: None,
        message: None,
        payout: None,
        duration: None,
        duration_unit: None,
        barrier: None,
        longcode: None,
    }
}

/// A finished session on `follower` holding these matches.
fn history_with(follower: &str, records: &[MatchRecord]) -> History {
    let history = History::open_in_memory().unwrap();
    let session = history
        .start_session(
            &SessionStart {
                settings: SessionSettings::default(),
                master_account: mock_deriv::MASTER.into(),
                follower_account: follower.into(),
                currency: "USD".into(),
            },
            0,
        )
        .unwrap();
    for record in records {
        history.upsert_match(session, record, 0).unwrap();
    }
    history.close_unfinished_sessions(1).unwrap();
    history
}

async fn follower(mock: &Mock) -> ClientHandle {
    let rest = RestClient::new(DerivConfig {
        rest_base: mock.base(),
        app_id: Some(mock_deriv::APP_ID.into()),
    });
    let (client, mut events) = ClientHandle::spawn(
        rest,
        mock_deriv::TOKEN.into(),
        mock_deriv::FOLLOWER.into(),
        ClientConfig::default(),
    );
    timeout(Duration::from_secs(5), async {
        while let Some(event) = events.recv().await {
            if matches!(event, ClientEvent::Connected { .. }) {
                break;
            }
        }
    })
    .await
    .expect("follower connects");
    tokio::spawn(async move { while events.recv().await.is_some() {} });
    client
}

fn recovery(history: &History, seen: Arc<Mutex<Vec<MatchRecord>>>) -> Recovery {
    recovery_sharing(history, seen, Claims::default())
}

fn recovery_sharing(
    history: &History,
    seen: Arc<Mutex<Vec<MatchRecord>>>,
    claims: Claims,
) -> Recovery {
    Recovery::new(
        history.clone(),
        Arc::new(RateLimiter::new(80)),
        claims,
        Arc::new(move |record| seen.lock().unwrap().push(record.clone())),
        Duration::from_millis(100),
    )
}

fn status_of(history: &History, match_id: &str) -> (MatchStatus, Option<f64>, Option<String>) {
    let record = history.find_match(match_id).unwrap().unwrap();
    (record.status, record.profit, record.follower_contract_id)
}

#[tokio::test]
async fn settles_finds_or_fails_each_unfinished_trade_without_buying() {
    let mock = mock_deriv::start().await;
    let settled = mock.follower_holds(contract(), 1.0);
    mock.settle(settled, 0.95);
    let unconfirmed_open = mock.follower_holds(contract(), 1.0);
    let unconfirmed_closed = mock.follower_holds(contract(), 1.0);
    mock.settle(unconfirmed_closed, -1.0);

    let history = history_with(
        mock_deriv::FOLLOWER,
        &[
            record("open-settled", MatchStatus::Open, Some(settled)),
            record("sent-open", MatchStatus::BuySent, None),
            record("unknown-closed", MatchStatus::BuyUnknown, None),
            record("sent-nothing", MatchStatus::BuySent, None),
        ],
    );
    let seen = Arc::new(Mutex::new(Vec::new()));
    let client = follower(&mock).await;
    let recovery = recovery(&history, seen.clone());

    let run = tokio::spawn({
        let client = client.clone();
        async move { recovery.run(&client).await }
    });
    // The open one is only settled once Deriv settles it.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        status_of(&history, "sent-open"),
        (MatchStatus::Open, None, Some(unconfirmed_open.to_string()))
    );
    mock.settle(unconfirmed_open, 0.9);
    timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert_eq!(
        status_of(&history, "open-settled"),
        (MatchStatus::Won, Some(0.95), Some(settled.to_string()))
    );
    assert_eq!(
        status_of(&history, "sent-open"),
        (
            MatchStatus::Won,
            Some(0.9),
            Some(unconfirmed_open.to_string())
        )
    );
    assert_eq!(
        status_of(&history, "unknown-closed"),
        (
            MatchStatus::Lost,
            Some(-1.0),
            Some(unconfirmed_closed.to_string())
        )
    );
    let failed = history.find_match("sent-nothing").unwrap().unwrap();
    assert_eq!(
        (failed.status, failed.message.as_deref()),
        (MatchStatus::BuyFailed, Some(NOT_FOUND))
    );

    assert_eq!(mock.buys.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(mock.received_of("buy") + mock.received_of("proposal"), 0);
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .any(|r| r.match_id == "sent-nothing")
    );
}

#[tokio::test]
async fn leaves_trades_of_another_follower_account_alone() {
    let mock = mock_deriv::start().await;
    let history = history_with(
        "ANOTHER",
        &[record("elsewhere", MatchStatus::BuySent, None)],
    );
    let client = follower(&mock).await;

    recovery(&history, Arc::default())
        .run(&client)
        .await
        .unwrap();

    assert_eq!(status_of(&history, "elsewhere").0, MatchStatus::BuySent);
    assert_eq!(mock.received_of("portfolio"), 0);
}

#[tokio::test]
async fn a_contract_deriv_cannot_show_does_not_block_the_others() {
    let mock = mock_deriv::start().await;
    let settled = mock.follower_holds(contract(), 1.0);
    mock.settle(settled, 0.95);
    let history = history_with(
        mock_deriv::FOLLOWER,
        &[
            record("missing", MatchStatus::Open, Some(999_999)),
            record("settled", MatchStatus::Open, Some(settled)),
        ],
    );
    let client = follower(&mock).await;

    recovery(&history, Arc::default()).run(&client).await.unwrap();

    assert_eq!(status_of(&history, "settled").0, MatchStatus::Won);
    let missing = history.find_match("missing").unwrap().unwrap();
    assert_eq!(missing.status, MatchStatus::Open);
    assert!(missing.message.is_some_and(|m| m.contains("999999")));
}

#[tokio::test]
async fn recovers_two_open_rows_of_one_session() {
    let mock = mock_deriv::start().await;
    let first = mock.follower_holds(contract(), 1.0);
    let second = mock.follower_holds(contract(), 1.0);
    mock.settle(first, 0.9);
    mock.settle(second, 0.9);
    let history = history_with(
        mock_deriv::FOLLOWER,
        &[
            record("twin-a", MatchStatus::BuySent, None),
            record("twin-b", MatchStatus::BuySent, None),
        ],
    );
    let client = follower(&mock).await;

    recovery(&history, Arc::default()).run(&client).await.unwrap();

    let a = status_of(&history, "twin-a").2.expect("twin-a tied");
    let b = status_of(&history, "twin-b").2.expect("twin-b tied");
    assert_ne!(a, b);
    let mut found = vec![a, b];
    found.sort();
    let mut expected = vec![first.to_string(), second.to_string()];
    expected.sort();
    assert_eq!(found, expected);
}

#[tokio::test]
async fn never_ties_a_contract_the_engine_claimed_during_the_search() {
    let mock = mock_deriv::start().await;
    let engines = mock.follower_holds(contract(), 1.0);
    let its_own = mock.follower_holds(contract(), 1.0);
    mock.settle(its_own, 0.9);
    let history = history_with(
        mock_deriv::FOLLOWER,
        &[record("unconfirmed", MatchStatus::BuySent, None)],
    );
    let client = follower(&mock).await;
    let claims = Claims::default();

    // The search is out when the running session ties the first contract.
    mock.hold_searches
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let run = tokio::spawn({
        let (client, recovery) = (client.clone(), recovery_sharing(&history, Arc::default(), claims.clone()));
        async move { recovery.run(&client).await }
    });
    timeout(Duration::from_secs(5), async {
        while mock.received_of("portfolio") == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("search sent");
    assert!(claims.claim(&engines.to_string()));
    mock.hold_searches
        .store(false, std::sync::atomic::Ordering::SeqCst);
    timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert_eq!(
        status_of(&history, "unconfirmed"),
        (MatchStatus::Won, Some(0.9), Some(its_own.to_string()))
    );
    assert_eq!(mock.received_of("buy") + mock.received_of("proposal"), 0);
}

/// Removes the temp database even when the test panics.
struct TempDb(std::path::PathBuf);

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[tokio::test]
async fn recovery_releases_a_claim_when_its_save_fails() {
    let mock = mock_deriv::start().await;
    let held = mock.follower_holds(contract(), 1.0);
    let path = std::env::temp_dir().join(format!(
        "recovery-save-fails-{}.db",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _cleanup = TempDb(path.clone());
    let history = History::open(&path).unwrap();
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
    history
        .upsert_match(session, &record("unconfirmed", MatchStatus::BuySent, None), 0)
        .unwrap();
    history.close_unfinished_sessions(1).unwrap();
    // The disk refuses every later update of a match.
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER refuse BEFORE UPDATE ON match_events BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        )
        .unwrap();
    let client = follower(&mock).await;
    let claims = Claims::default();

    let result = recovery_sharing(&history, Arc::default(), claims.clone())
        .run(&client)
        .await;

    let error = result.expect_err("the save fails");
    assert!(error.contains("disk full"), "unexpected error: {error}");
    assert!(!claims.contains(&held.to_string()), "claim released");
}
