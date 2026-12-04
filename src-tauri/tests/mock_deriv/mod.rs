//! A local stand-in for Deriv: REST accounts/OTP and an OTP-authenticated WebSocket that can play
//! master trades, take follower buys and settle contracts.

#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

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
pub const MASTER: &str = "DOT100";
pub const FOLLOWER: &str = "DOT200";

#[derive(Debug, Clone, PartialEq)]
pub enum BuyMode {
    Normal,
    /// Open the contract, then drop the socket before replying.
    DropBeforeReply,
    Reject(&'static str),
    /// Open the contract, but hold the reply (and the stream buy) until `release_buys` is set.
    Hold,
    /// Reply without a contract ID, having opened a contract or not.
    NoContractId {
        open: bool,
    },
}

#[derive(Clone)]
enum Push {
    Transaction { account: String, message: Value },
    Contract { contract_id: u64, message: Value },
}

struct Contract {
    account: String,
    poc: Value,
}

pub struct Mock {
    pub otp_calls: AtomicUsize,
    pub sessions: AtomicUsize,
    /// Sockets open right now.
    pub open_sockets: AtomicUsize,
    /// While set, no new socket can be opened (OTP requests fail).
    pub offline: AtomicBool,
    pub buys: AtomicUsize,
    pub received: Mutex<Vec<Value>>,
    pub rate_limited: AtomicBool,
    /// While set, every REST call answers as if the token were invalid (a fatal, not retried).
    pub reject_token: AtomicBool,
    pub silent_pings: AtomicBool,
    pub buy_mode: Mutex<BuyMode>,
    /// `proposal_open_contract` lookups (not subscriptions) for these contracts answer after this many ms.
    pub slow_lookups: Mutex<HashMap<u64, u64>>,
    /// While set, `portfolio` and `profit_table` show nothing.
    pub hide_positions: AtomicBool,
    /// When set, proposals fail with this Deriv error code.
    pub proposal_error: Mutex<Option<&'static str>>,
    /// Lets held buy replies go.
    pub release_buys: AtomicBool,
    /// While set, `portfolio` replies wait (the request still counts as received).
    pub hold_searches: AtomicBool,
    /// While set, `proposal` replies wait (the request still counts as received).
    pub hold_proposals: AtomicBool,
    issued: Mutex<HashMap<String, String>>,
    contracts: Mutex<HashMap<u64, Contract>>,
    next_contract: AtomicU64,
    drop_all: broadcast::Sender<()>,
    push: broadcast::Sender<Push>,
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

    /// Drop every socket and refuse new ones until [`Mock::go_online`].
    pub async fn go_offline(&self) {
        self.offline.store(true, Ordering::SeqCst);
        self.drop_sockets();
        while self.open_sockets.load(Ordering::SeqCst) > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    pub fn go_online(&self) {
        self.offline.store(false, Ordering::SeqCst);
    }

    pub fn received_of(&self, key: &str) -> usize {
        self.received
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.get(key).is_some())
            .count()
    }

    pub fn requests_of(&self, key: &str) -> Vec<Value> {
        self.received
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.get(key).is_some())
            .cloned()
            .collect()
    }

    /// The master buys a contract with these `proposal_open_contract` fields. With `announce`
    /// unset the buy is never streamed (as if made before the session started).
    pub fn master_buys(&self, fields: Value, buy_price: f64, announce: bool) -> u64 {
        let contract_id = self.open_contract(MASTER, fields, buy_price);
        if announce {
            self.announce_buy(MASTER, contract_id);
        }
        contract_id
    }

    /// Stream a master buy again, as a repeated stream message would.
    pub fn announce_master_buy(&self, contract_id: u64) {
        self.announce_buy(MASTER, contract_id);
    }

    /// Close a contract at `profit`. Streams the sale and the final contract to whoever listens.
    pub fn settle(&self, contract_id: u64, profit: f64) {
        let (account, poc) = {
            let mut contracts = self.contracts.lock().unwrap();
            let contract = contracts.get_mut(&contract_id).expect("known contract");
            let buy_price: f64 = contract.poc["buy_price"].as_str().unwrap().parse().unwrap();
            let sell_price = buy_price + profit;
            contract.poc["is_sold"] = json!(1);
            contract.poc["is_expired"] = json!(1);
            contract.poc["status"] = json!(if profit > 0.0 { "won" } else { "lost" });
            contract.poc["profit"] = json!(format!("{profit:.2}"));
            contract.poc["sell_price"] = json!(format!("{sell_price:.2}"));
            contract.poc["sell_time"] = json!(now());
            (contract.account.clone(), contract.poc.clone())
        };

        let _ = self.push.send(Push::Transaction {
            account,
            message: json!({"msg_type": "transaction", "transaction": {
                "action": "sell", "contract_id": contract_id, "amount": poc["sell_price"].as_str().unwrap().parse::<f64>().unwrap(),
                "underlying_symbol": poc["underlying_symbol"],
            }}),
        });
        let _ = self.push.send(Push::Contract {
            contract_id,
            message: json!({"msg_type": "proposal_open_contract", "proposal_open_contract": poc, "subscription": {"id": "poc"}}),
        });
    }

    /// A contract already on the follower account, as if bought in an earlier run.
    pub fn follower_holds(&self, fields: Value, buy_price: f64) -> u64 {
        self.open_contract(FOLLOWER, fields, buy_price)
    }

    pub fn follower_contracts(&self) -> Vec<u64> {
        let contracts = self.contracts.lock().unwrap();
        let mut ids: Vec<u64> = contracts
            .iter()
            .filter(|(_, c)| c.account == FOLLOWER)
            .map(|(id, _)| *id)
            .collect();
        ids.sort();
        ids
    }

    fn open_contract(&self, account: &str, fields: Value, buy_price: f64) -> u64 {
        let contract_id = self.next_contract.fetch_add(1, Ordering::SeqCst);
        let mut poc = json!({
            "contract_id": contract_id,
            "buy_price": format!("{buy_price:.2}"),
            "is_sold": 0,
            "is_expired": 0,
            "status": "open",
            "purchase_time": now(),
            "date_start": now(),
        });
        for (key, value) in fields.as_object().unwrap() {
            poc[key] = value.clone();
        }
        self.contracts.lock().unwrap().insert(
            contract_id,
            Contract {
                account: account.into(),
                poc,
            },
        );
        contract_id
    }

    /// Stream a follower buy, as Deriv does for every contract bought on the account.
    pub fn announce_follower_buy(&self, contract_id: u64) {
        self.announce_buy(FOLLOWER, contract_id);
    }

    fn announce_buy(&self, account: &str, contract_id: u64) {
        let poc = self.contracts.lock().unwrap()[&contract_id].poc.clone();
        let price: f64 = poc["buy_price"].as_str().unwrap().parse().unwrap();
        let _ = self.push.send(Push::Transaction {
            account: account.into(),
            message: json!({"msg_type": "transaction", "transaction": {
                "action": "buy", "contract_id": contract_id, "amount": -price, "underlying_symbol": poc["underlying_symbol"],
            }}),
        });
    }

    fn rows(&self, account: &str, sold: bool) -> Vec<Value> {
        if self.hide_positions.load(Ordering::SeqCst) {
            return Vec::new();
        }
        let contracts = self.contracts.lock().unwrap();
        let mut rows: Vec<Value> = contracts
            .iter()
            .filter(|(_, c)| c.account == account && (c.poc["is_sold"] == 1) == sold)
            .map(|(id, c)| {
                json!({
                    "contract_id": id, "contract_type": c.poc["contract_type"], "underlying_symbol": c.poc["underlying_symbol"],
                    "buy_price": c.poc["buy_price"], "sell_price": c.poc["sell_price"], "sell_time": c.poc["sell_time"],
                    "purchase_time": c.poc["purchase_time"],
                })
            })
            .collect();
        rows.sort_by_key(|row| row["contract_id"].as_u64());
        rows
    }
}

fn account_of(mock: &Mock, contract_id: u64) -> String {
    mock.contracts.lock().unwrap()[&contract_id].account.clone()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

pub async fn start() -> Arc<Mock> {
    deriv_copy_trader_lib::deriv::install_crypto_provider();

    let (drop_all, _) = broadcast::channel(4);
    let (push, _) = broadcast::channel(64);
    let mock = Arc::new(Mock {
        otp_calls: AtomicUsize::new(0),
        sessions: AtomicUsize::new(0),
        open_sockets: AtomicUsize::new(0),
        offline: AtomicBool::new(false),
        buys: AtomicUsize::new(0),
        received: Mutex::new(Vec::new()),
        rate_limited: AtomicBool::new(false),
        reject_token: AtomicBool::new(false),
        silent_pings: AtomicBool::new(false),
        buy_mode: Mutex::new(BuyMode::Normal),
        proposal_error: Mutex::new(None),
        release_buys: AtomicBool::new(false),
        hold_searches: AtomicBool::new(false),
        hold_proposals: AtomicBool::new(false),
        slow_lookups: Mutex::new(HashMap::new()),
        hide_positions: AtomicBool::new(false),
        issued: Mutex::new(HashMap::new()),
        contracts: Mutex::new(HashMap::new()),
        next_contract: AtomicU64::new(5000),
        drop_all,
        push,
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

    if mock.reject_token.load(Ordering::SeqCst) {
        return Some(error(
            StatusCode::UNAUTHORIZED,
            "Unauthorized",
            "Invalid token",
        ));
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
    if mock.offline.load(Ordering::SeqCst) {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "InternalServerError",
            "offline",
        );
    }

    let n = mock.otp_calls.fetch_add(1, Ordering::SeqCst) + 1;
    let code = format!("otp-{n}");
    mock.issued.lock().unwrap().insert(code.clone(), id.clone());
    let kind = if id.starts_with('D') { "demo" } else { "real" };

    axum::Json(json!({"data": {"url": format!("ws://{}/trading/v1/options/ws/{kind}?otp={code}", mock.addr.lock().unwrap())}}))
        .into_response()
}

async fn ws(
    State(mock): State<Arc<Mock>>,
    Query(query): Query<HashMap<String, String>>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let otp = query.get("otp").cloned().unwrap_or_default();

    // Single use, as on Deriv.
    let Some(account) = mock.issued.lock().unwrap().remove(&otp) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };

    mock.sessions.fetch_add(1, Ordering::SeqCst);
    upgrade.on_upgrade(move |socket| async move {
        mock.open_sockets.fetch_add(1, Ordering::SeqCst);
        session(mock.clone(), socket, account).await;
        mock.open_sockets.fetch_sub(1, Ordering::SeqCst);
    })
}

async fn session(mock: Arc<Mock>, mut socket: WebSocket, account: String) {
    let mut drop_rx = mock.drop_all.subscribe();
    let mut push_rx = mock.push.subscribe();
    let mut transactions = false;
    let mut watched: HashSet<u64> = HashSet::new();
    let mut proposals: HashMap<String, Value> = HashMap::new();
    let (delayed_tx, mut delayed_rx) = tokio::sync::mpsc::unbounded_channel::<Value>();

    loop {
        let outgoing = tokio::select! {
            _ = drop_rx.recv() => return,
            Some(message) = delayed_rx.recv() => vec![message],
            push = push_rx.recv() => match push {
                Ok(Push::Transaction { account: to, message }) if transactions && to == account => vec![message],
                Ok(Push::Contract { contract_id, message }) if watched.contains(&contract_id) => vec![message],
                _ => vec![],
            },
            frame = socket.recv() => {
                let Some(Ok(Message::Text(text))) = frame else { return };
                let request: Value = serde_json::from_str(&text).unwrap();
                mock.received.lock().unwrap().push(request.clone());
                let id = request["req_id"].clone();

                if request.get("balance").is_some() {
                    vec![json!({"msg_type": "balance", "balance": {"balance": "100.50", "currency": "USD", "id": "sub-1"}, "subscription": {"id": "sub-1"}, "req_id": id})]
                } else if request.get("transaction").is_some() {
                    transactions = true;
                    vec![json!({"msg_type": "transaction", "subscription": {"id": "tx"}, "req_id": id})]
                } else if request.get("ping").is_some() {
                    if mock.silent_pings.load(Ordering::SeqCst) { vec![] } else { vec![json!({"msg_type": "ping", "ping": "pong", "req_id": id})] }
                } else if let Some(value) = request.get("echo") {
                    vec![json!({"msg_type": "echo", "echo": value, "req_id": id})]
                } else if request.get("fail").is_some() {
                    vec![json!({"msg_type": "fail", "error": {"code": "InsufficientBalance", "message": "no money"}, "req_id": id})]
                } else if let Some(ms) = request.get("slow").and_then(Value::as_u64) {
                    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                    vec![json!({"msg_type": "slow", "slow": ms, "req_id": id})]
                } else if request.get("proposal_open_contract").is_some() {
                    let contract_id = request["contract_id"].as_u64().unwrap_or_default();
                    match mock.contracts.lock().unwrap().get(&contract_id) {
                        Some(contract) if contract.account == account => {
                            let reply = json!({"msg_type": "proposal_open_contract", "proposal_open_contract": contract.poc, "req_id": id});
                            if request["subscribe"] == 1 {
                                watched.insert(contract_id);
                            }
                            match mock.slow_lookups.lock().unwrap().get(&contract_id) {
                                Some(&ms) if request["subscribe"] != 1 => {
                                    let delayed_tx = delayed_tx.clone();
                                    tokio::spawn(async move {
                                        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                                        let _ = delayed_tx.send(reply);
                                    });
                                    vec![]
                                }
                                _ => vec![reply],
                            }
                        }
                        _ => vec![json!({"msg_type": "proposal_open_contract", "error": {"code": "ContractNotFound", "message": "no such contract"}, "req_id": id})],
                    }
                } else if request.get("proposal").is_some() {
                    match *mock.proposal_error.lock().unwrap() {
                        Some(code) => vec![json!({"msg_type": "proposal", "error": {"code": code, "message": "proposal refused"}, "req_id": id})],
                        None => {
                            let proposal_id = format!("prop-{}", proposals.len() + 1);
                            proposals.insert(proposal_id.clone(), request.clone());
                            let reply = json!({"msg_type": "proposal", "proposal": {"id": proposal_id, "ask_price": request["amount"]}, "req_id": id});
                            if mock.hold_proposals.load(Ordering::SeqCst) {
                                let (mock, delayed_tx) = (mock.clone(), delayed_tx.clone());
                                tokio::spawn(async move {
                                    while mock.hold_proposals.load(Ordering::SeqCst) {
                                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                                    }
                                    let _ = delayed_tx.send(reply);
                                });
                                vec![]
                            } else {
                                vec![reply]
                            }
                        }
                    }
                } else if let Some(proposal_id) = request.get("buy").and_then(Value::as_str) {
                    let Some(proposal) = proposals.remove(proposal_id) else {
                        let reply = json!({"msg_type": "buy", "error": {"code": "InvalidContractProposal", "message": "unknown proposal"}, "req_id": id});
                        let _ = socket.send(Message::Text(reply.to_string().into())).await;
                        continue;
                    };
                    let mode = mock.buy_mode.lock().unwrap().clone();
                    if let BuyMode::Reject(code) = mode {
                        vec![json!({"msg_type": "buy", "error": {"code": code, "message": "buy refused"}, "req_id": id})]
                    } else if mode == (BuyMode::NoContractId { open: false }) {
                        vec![json!({"msg_type": "buy", "buy": {}, "req_id": id})]
                    } else {
                        mock.buys.fetch_add(1, Ordering::SeqCst);
                        let price = request["price"].as_f64().unwrap();
                        let fields = json!({
                            "contract_type": proposal["contract_type"], "underlying_symbol": proposal["underlying_symbol"],
                            "currency": proposal["currency"],
                        });
                        let contract_id = mock.open_contract(&account, fields, price);
                        if mode == BuyMode::DropBeforeReply {
                            return;
                        }
                        if mode == (BuyMode::NoContractId { open: true }) {
                            let _ = socket.send(Message::Text(json!({"msg_type": "buy", "buy": {}, "req_id": id}).to_string().into())).await;
                            continue;
                        }
                        if mode == BuyMode::Hold {
                            let (mock, delayed_tx) = (mock.clone(), delayed_tx.clone());
                            tokio::spawn(async move {
                                while !mock.release_buys.load(Ordering::SeqCst) {
                                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                                }
                                mock.announce_buy(&account_of(&mock, contract_id), contract_id);
                                let _ = delayed_tx.send(json!({"msg_type": "buy", "buy": {"contract_id": contract_id, "buy_price": price, "transaction_id": contract_id + 1}, "req_id": id}));
                            });
                            continue;
                        }
                        mock.announce_buy(&account, contract_id);
                        vec![json!({"msg_type": "buy", "buy": {"contract_id": contract_id, "buy_price": price, "transaction_id": contract_id + 1}, "req_id": id})]
                    }
                } else if request.get("portfolio").is_some() {
                    let reply = json!({"msg_type": "portfolio", "portfolio": {"contracts": mock.rows(&account, false)}, "req_id": id});
                    if mock.hold_searches.load(Ordering::SeqCst) {
                        let (mock, delayed_tx) = (mock.clone(), delayed_tx.clone());
                        tokio::spawn(async move {
                            while mock.hold_searches.load(Ordering::SeqCst) {
                                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                            }
                            let _ = delayed_tx.send(reply);
                        });
                        vec![]
                    } else {
                        vec![reply]
                    }
                } else if request.get("profit_table").is_some() {
                    let rows = mock.rows(&account, true);
                    vec![json!({"msg_type": "profit_table", "profit_table": {"count": rows.len(), "transactions": rows}, "req_id": id})]
                } else {
                    vec![] // e.g. {"hang": 1}: never answered
                }
            }
        };

        for message in outgoing {
            if socket
                .send(Message::Text(message.to_string().into()))
                .await
                .is_err()
            {
                return;
            }
        }
    }
}
