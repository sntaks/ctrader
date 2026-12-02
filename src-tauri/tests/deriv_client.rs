mod mock_deriv;

use std::sync::atomic::Ordering;
use std::time::Duration;

use deriv_copy_trader_lib::deriv::{
    ClientConfig, ClientEvent, ClientHandle, DerivConfig, DerivError, RestClient,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::Receiver;
use tokio::time::timeout;

fn rest(base: String, app_id: Option<&str>) -> RestClient {
    RestClient::new(DerivConfig {
        rest_base: base,
        app_id: app_id.map(str::to_string),
    })
}

fn fast_config() -> ClientConfig {
    ClientConfig {
        ping_interval: Duration::from_millis(100),
        pong_timeout: Duration::from_millis(150),
        request_timeout: Duration::from_secs(2),
        backoff_base: Duration::from_millis(20),
        backoff_max: Duration::from_millis(100),
        healthy_after: Duration::from_secs(60),
    }
}

async fn next_event(events: &mut Receiver<ClientEvent>) -> ClientEvent {
    timeout(Duration::from_secs(3), events.recv())
        .await
        .expect("timed out waiting for a client event")
        .expect("client stopped")
}

async fn wait_for(
    events: &mut Receiver<ClientEvent>,
    wanted: impl Fn(&ClientEvent) -> bool,
) -> ClientEvent {
    loop {
        let event = next_event(events).await;
        if wanted(&event) {
            return event;
        }
    }
}

fn is_balance(event: &ClientEvent) -> bool {
    matches!(event, ClientEvent::Message(m) if m["msg_type"] == "balance")
}

#[tokio::test]
async fn accounts_lists_active_accounts_with_numbers_or_strings() {
    let mock = mock_deriv::start().await;
    let accounts = rest(mock.base(), Some(mock_deriv::APP_ID))
        .accounts(mock_deriv::TOKEN)
        .await
        .unwrap();

    let ids: Vec<_> = accounts.iter().map(|a| a.account_id.as_str()).collect();
    assert_eq!(ids, ["DOT100", "ROT200"]);
    assert_eq!(accounts[0].balance, Some(10000.0));
    assert_eq!(accounts[0].is_demo(), Some(true));
    assert_eq!(accounts[1].balance, Some(25.5));
    assert_eq!(accounts[1].is_demo(), Some(false));
}

#[tokio::test]
async fn rest_errors_map_to_clear_causes() {
    let mock = mock_deriv::start().await;

    let bad_token = rest(mock.base(), Some(mock_deriv::APP_ID))
        .accounts("nope")
        .await;
    assert_eq!(bad_token, Err(DerivError::InvalidToken));

    let wrong_app = rest(mock.base(), Some("9999"))
        .accounts(mock_deriv::TOKEN)
        .await;
    assert_eq!(wrong_app, Err(DerivError::MissingAppId));

    let no_app = rest(mock.base(), None).accounts(mock_deriv::TOKEN).await;
    assert_eq!(no_app, Err(DerivError::MissingAppId));

    mock.rate_limited.store(true, Ordering::SeqCst);
    let limited = rest(mock.base(), Some(mock_deriv::APP_ID))
        .accounts(mock_deriv::TOKEN)
        .await;
    assert_eq!(
        limited,
        Err(DerivError::RateLimited {
            retry_after: Some(Duration::from_secs(7))
        })
    );
}

#[tokio::test]
async fn client_connects_subscribes_and_pairs_responses() {
    let mock = mock_deriv::start().await;
    let (client, mut events) = ClientHandle::spawn(
        rest(mock.base(), Some(mock_deriv::APP_ID)),
        mock_deriv::TOKEN.into(),
        "DOT100".into(),
        fast_config(),
    );
    client
        .subscribe(json!({"balance": 1, "subscribe": 1}))
        .await;

    assert_eq!(
        wait_for(&mut events, |e| matches!(e, ClientEvent::Connected { .. })).await,
        ClientEvent::Connected {
            is_demo: Some(true)
        }
    );
    wait_for(&mut events, is_balance).await;

    let reply = client.request(json!({"echo": "hello"})).await.unwrap();
    assert_eq!(reply["echo"], "hello");

    let failed = client.request(json!({"fail": 1})).await;
    assert_eq!(failed.unwrap_err().code(), "InsufficientBalance");

    client.shutdown().await;
}

#[tokio::test]
async fn reconnects_with_a_fresh_otp_and_resubscribes_after_a_drop() {
    let mock = mock_deriv::start().await;
    let (client, mut events) = ClientHandle::spawn(
        rest(mock.base(), Some(mock_deriv::APP_ID)),
        mock_deriv::TOKEN.into(),
        "DOT100".into(),
        fast_config(),
    );
    client
        .subscribe(json!({"balance": 1, "subscribe": 1}))
        .await;
    wait_for(&mut events, is_balance).await;

    let pending = tokio::spawn({
        let client = client.clone();
        async move { client.request(json!({"hang": 1})).await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    mock.drop_sockets();

    assert_eq!(pending.await.unwrap(), Err(DerivError::Disconnected));
    wait_for(&mut events, |e| {
        matches!(e, ClientEvent::Disconnected { .. })
    })
    .await;
    wait_for(&mut events, |e| {
        matches!(e, ClientEvent::Connecting { attempt: 2 })
    })
    .await;
    wait_for(&mut events, |e| matches!(e, ClientEvent::Connected { .. })).await;
    wait_for(&mut events, is_balance).await;

    assert_eq!(mock.otp_calls.load(Ordering::SeqCst), 2);
    assert_eq!(mock.sessions.load(Ordering::SeqCst), 2);
    assert_eq!(mock.received_of("balance"), 2);
    assert_eq!(
        mock.received_of("hang"),
        1,
        "a request in flight is never re-sent"
    );

    client.shutdown().await;
}

#[tokio::test]
async fn a_response_after_the_timeout_is_still_delivered() {
    let mock = mock_deriv::start().await;
    let (client, mut events) = ClientHandle::spawn(
        rest(mock.base(), Some(mock_deriv::APP_ID)),
        mock_deriv::TOKEN.into(),
        "DOT100".into(),
        ClientConfig {
            request_timeout: Duration::from_millis(200),
            ping_interval: Duration::from_secs(30),
            ..fast_config()
        },
    );
    wait_for(&mut events, |e| matches!(e, ClientEvent::Connected { .. })).await;

    assert_eq!(
        client.request(json!({"slow": 400})).await,
        Err(DerivError::Timeout)
    );
    let late = wait_for(
        &mut events,
        |e| matches!(e, ClientEvent::Message(m) if m["msg_type"] == "slow"),
    )
    .await;
    assert_eq!(
        late,
        ClientEvent::Message(json!({"msg_type": "slow", "slow": 400, "req_id": 1}))
    );

    client.shutdown().await;
}

#[tokio::test]
async fn a_lost_pong_is_detected_soon_after_the_ping() {
    let mock = mock_deriv::start().await;
    mock.silent_pings.store(true, Ordering::SeqCst);
    let (client, mut events) = ClientHandle::spawn(
        rest(mock.base(), Some(mock_deriv::APP_ID)),
        mock_deriv::TOKEN.into(),
        "DOT100".into(),
        ClientConfig {
            ping_interval: Duration::from_millis(400),
            pong_timeout: Duration::from_millis(100),
            ..fast_config()
        },
    );
    wait_for(&mut events, |e| matches!(e, ClientEvent::Connected { .. })).await;
    let connected_at = std::time::Instant::now();

    wait_for(&mut events, |e| {
        matches!(e, ClientEvent::Disconnected { .. })
    })
    .await;
    let elapsed = connected_at.elapsed();
    assert!(
        elapsed < Duration::from_millis(700),
        "detected after {elapsed:?}, expected ~500ms not ~800ms"
    );

    client.shutdown().await;
}

#[tokio::test]
async fn reconnects_when_pings_go_unanswered() {
    let mock = mock_deriv::start().await;
    mock.silent_pings.store(true, Ordering::SeqCst);
    let (client, mut events) = ClientHandle::spawn(
        rest(mock.base(), Some(mock_deriv::APP_ID)),
        mock_deriv::TOKEN.into(),
        "DOT100".into(),
        fast_config(),
    );

    let event = wait_for(&mut events, |e| {
        matches!(e, ClientEvent::Disconnected { .. })
    })
    .await;
    let ClientEvent::Disconnected { reason, .. } = event else {
        unreachable!()
    };
    assert!(reason.contains("ping"), "{reason}");

    mock.silent_pings.store(false, Ordering::SeqCst);
    wait_for(&mut events, |e| matches!(e, ClientEvent::Connected { .. })).await;
    assert!(mock.otp_calls.load(Ordering::SeqCst) >= 2);

    client.shutdown().await;
}

#[tokio::test]
async fn a_rejected_token_stops_the_client() {
    let mock = mock_deriv::start().await;
    let (client, mut events) = ClientHandle::spawn(
        rest(mock.base(), Some(mock_deriv::APP_ID)),
        "revoked".into(),
        "DOT100".into(),
        fast_config(),
    );

    assert_eq!(
        wait_for(&mut events, |e| matches!(e, ClientEvent::Fatal(_))).await,
        ClientEvent::Fatal(DerivError::InvalidToken)
    );
    assert!(
        timeout(Duration::from_secs(1), events.recv())
            .await
            .unwrap()
            .is_none(),
        "task ended"
    );
    assert_eq!(
        client.request(json!({"echo": 1})).await,
        Err(DerivError::Disconnected)
    );
}

#[tokio::test]
async fn requests_while_offline_fail_instead_of_queueing() {
    let mock = mock_deriv::start().await;
    mock.rate_limited.store(true, Ordering::SeqCst);
    let (client, mut events) = ClientHandle::spawn(
        rest(mock.base(), Some(mock_deriv::APP_ID)),
        mock_deriv::TOKEN.into(),
        "DOT100".into(),
        ClientConfig { ..fast_config() },
    );

    let event = wait_for(&mut events, |e| {
        matches!(e, ClientEvent::Disconnected { .. })
    })
    .await;
    assert_eq!(
        event,
        ClientEvent::Disconnected {
            reason: "Deriv rate limit reached — try again shortly.".into(),
            retry_in: Duration::from_secs(7)
        }
    );
    assert_eq!(
        client.request(json!({"echo": 1})).await,
        Err(DerivError::Disconnected)
    );
    assert_eq!(
        mock.received
            .lock()
            .unwrap()
            .iter()
            .filter(|m: &&Value| m.get("echo").is_some())
            .count(),
        0
    );

    client.shutdown().await;
}
