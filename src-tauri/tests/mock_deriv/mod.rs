//! A local stand-in for Deriv: the REST accounts/OTP endpoints and an OTP-authenticated WebSocket.

#![allow(dead_code)]

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};
use tokio::sync::broadcast;

pub const TOKEN: &str = "good-token";
pub const APP_ID: &str = "1234";

pub struct Mock {
    pub otp_calls: AtomicUsize,
    pub sessions: AtomicUsize,
    pub received: Mutex<Vec<Value>>,
    /// When set, the REST endpoints answer 429.
    pub rate_limited: AtomicBool,
    /// When set, pings get no answer.
    pub silent_pings: AtomicBool,
    issued: Mutex<HashSet<String>>,
    drop_all: broadcast::Sender<()>,
    addr: Mutex<String>,
}

impl Mock {
    pub fn base(&self) -> String {
        format!("http://{}", self.addr.lock().unwrap())
    }

    /// Cut every open socket without a close frame, like a network drop.
    pub fn drop_sockets(&self) {
        let _ = self.drop_all.send(());
    }

    pub fn received_of(&self, key: &str) -> usize {
        self.received
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.get(key).is_some())
            .count()
    }
}

pub async fn start() -> Arc<Mock> {
    deriv_copy_trader_lib::deriv::install_crypto_provider();

    let (drop_all, _) = broadcast::channel(4);
    let mock = Arc::new(Mock {
        otp_calls: AtomicUsize::new(0),
        sessions: AtomicUsize::new(0),
        received: Mutex::new(Vec::new()),
        rate_limited: AtomicBool::new(false),
        silent_pings: AtomicBool::new(false),
        issued: Mutex::new(HashSet::new()),
        drop_all,
        addr: Mutex::new(String::new()),
    });

    let app = Router::new()
        .route("/trading/v1/options/accounts", get(accounts))
        .route("/trading/v1/options/accounts/{id}/otp", post(otp))
        .route("/trading/v1/options/ws/{kind}", get(ws))
        .with_state(mock.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    *mock.addr.lock().unwrap() = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    mock
}

fn check_auth(mock: &Mock, headers: &HeaderMap) -> Option<Response> {
    if mock.rate_limited.load(Ordering::SeqCst) {
        return Some(
            (
                StatusCode::TOO_MANY_REQUESTS,
                [("retry-after", "7")],
                axum::Json(json!({"errors": [{"status": 429, "code": "RateLimit", "message": "slow down"}]})),
            )
                .into_response(),
        );
    }

    if headers.get("deriv-app-id").and_then(|v| v.to_str().ok()) != Some(APP_ID) {
        return Some(error(
            StatusCode::UNAUTHORIZED,
            "Unauthorized",
            "Deriv-App-ID header is required for PAT tokens",
        ));
    }

    if headers.get("authorization").and_then(|v| v.to_str().ok())
        != Some(&format!("Bearer {TOKEN}"))
    {
        return Some(error(
            StatusCode::UNAUTHORIZED,
            "Unauthorized",
            "Invalid token",
        ));
    }

    None
}

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        axum::Json(
            json!({"errors": [{"status": status.as_u16(), "code": code, "message": message}]}),
        ),
    )
        .into_response()
}

async fn accounts(State(mock): State<Arc<Mock>>, headers: HeaderMap) -> Response {
    if let Some(denied) = check_auth(&mock, &headers) {
        return denied;
    }

    axum::Json(json!({"data": [
        {"account_id": "DOT100", "currency": "USD", "balance": "10000.00", "account_type": "demo", "status": "active"},
        {"account_id": "ROT200", "currency": "USD", "balance": 25.5, "account_type": "real"},
        {"account_id": "ROT300", "currency": "USD", "account_type": "real", "status": "inactive"}
    ]}))
    .into_response()
}

async fn otp(
    State(mock): State<Arc<Mock>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Some(denied) = check_auth(&mock, &headers) {
        return denied;
    }

    let n = mock.otp_calls.fetch_add(1, Ordering::SeqCst) + 1;
    let code = format!("otp-{n}");
    mock.issued.lock().unwrap().insert(code.clone());
    let kind = if id.starts_with('D') { "demo" } else { "real" };

    axum::Json(json!({"data": {"url": format!("ws://{}/trading/v1/options/ws/{kind}?otp={code}", mock.addr.lock().unwrap())}}))
        .into_response()
}

async fn ws(
    State(mock): State<Arc<Mock>>,
    Query(query): Query<std::collections::HashMap<String, String>>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let otp = query.get("otp").cloned().unwrap_or_default();

    // Single use, as on Deriv.
    if !mock.issued.lock().unwrap().remove(&otp) {
        return StatusCode::UNAUTHORIZED.into_response();
    }

    mock.sessions.fetch_add(1, Ordering::SeqCst);
    upgrade.on_upgrade(move |socket| session(mock, socket))
}

async fn session(mock: Arc<Mock>, mut socket: WebSocket) {
    let mut drop_rx = mock.drop_all.subscribe();

    loop {
        tokio::select! {
            _ = drop_rx.recv() => return,
            frame = socket.recv() => {
                let Some(Ok(Message::Text(text))) = frame else { return };
                let request: Value = serde_json::from_str(&text).unwrap();
                mock.received.lock().unwrap().push(request.clone());
                let id = request["req_id"].clone();

                let reply = if request.get("balance").is_some() {
                    Some(json!({"msg_type": "balance", "balance": {"balance": "100.50", "currency": "USD", "id": "sub-1"}, "subscription": {"id": "sub-1"}, "req_id": id}))
                } else if request.get("ping").is_some() {
                    (!mock.silent_pings.load(Ordering::SeqCst)).then(|| json!({"msg_type": "ping", "ping": "pong", "req_id": id}))
                } else if let Some(value) = request.get("echo") {
                    Some(json!({"msg_type": "echo", "echo": value, "req_id": id}))
                } else if let Some(ms) = request.get("slow").and_then(Value::as_u64) {
                    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                    Some(json!({"msg_type": "slow", "slow": ms, "req_id": id}))
                } else if request.get("fail").is_some() {
                    Some(json!({"msg_type": "fail", "error": {"code": "InsufficientBalance", "message": "no money"}, "req_id": id}))
                } else {
                    None // e.g. {"hang": 1}: never answered
                };

                if let Some(reply) = reply
                    && socket.send(Message::Text(reply.to_string().into())).await.is_err()
                {
                    return;
                }
            }
        }
    }
}
