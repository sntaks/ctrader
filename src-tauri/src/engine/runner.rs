//! The engine actor: the only owner of the trading session. Deriv events and the results of its own
//! requests arrive as messages; requests run in spawned tasks that report back, so nothing here waits
//! on the network and no lock guards a trading decision.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use specta::Type;
use tokio::sync::{mpsc, oneshot};

use super::contract::CopyContract;
use super::master::{MasterEvent, MasterTracker, contract_profit};
use super::outcomes::{Outcome, OutcomeQueue};
use super::session::{
    CopyDecision, FieldError, MatchOrder, Phase, Session, SessionSettings, SkipReason, Stats,
    StopReason,
};
use crate::deriv::limiter::RateLimiter;
use crate::deriv::messages::{id, msg_type, number, shape};
use crate::deriv::{ClientEvent, ClientHandle, DerivError};
use crate::role::Role;

/// How far before a buy to look when searching for the contract it may have opened.
const RECONCILE_SLACK_SECS: u64 = 10;
/// A buy's contract starts within this long of the search's `since` (slack plus the request
/// timeout, with room to spare). Anything later is another trade on the account.
const BUY_WINDOW_SECS: u64 = 120;

#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// Waits before each search for the contract of an unconfirmed buy. The buy is declared failed
    /// only after every search finds nothing; until then no other buy can happen.
    pub reconcile_delays: Vec<Duration>,
    pub retry_delay: Duration,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            reconcile_delays: vec![
                Duration::from_secs(2),
                Duration::from_secs(10),
                Duration::from_secs(30),
            ],
            retry_delay: Duration::from_secs(5),
        }
    }
}

const WAITING_FOR_RESULTS: &str =
    "Skipped a master trade: earlier master results were still loading.";

/// How long after a failed buy a late confirmation from Deriv is still flagged.
const LATE_CONFIRMATION_SECS: u64 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum PhaseView {
    Idle,
    Armed,
    BuySent,
    BuyUnknown,
    Open,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EngineSnapshot {
    pub running: bool,
    pub phase: PhaseView,
    pub stop_reason: Option<StopReason>,
    pub pattern: Option<String>,
    pub log: String,
    /// How much of the pattern the log has built (for highlighting).
    pub progress: u32,
    pub stats: Stats,
    pub notice: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum MatchStatus {
    BuySent,
    BuyUnknown,
    Open,
    Won,
    Lost,
    BuyFailed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct MatchRecord {
    pub match_id: String,
    /// Unix milliseconds.
    pub matched_at: f64,
    pub master_contract_id: String,
    pub symbol: String,
    pub contract_type: String,
    pub log_snapshot: String,
    pub pattern: String,
    pub stake: f64,
    pub status: MatchStatus,
    pub follower_contract_id: Option<String>,
    pub profit: Option<f64>,
    pub message: Option<String>,
}

/// A session about to start, as the sink records it.
#[derive(Debug, Clone)]
pub struct SessionStart {
    pub settings: SessionSettings,
    pub master_account: String,
    pub follower_account: String,
    pub currency: String,
}

/// Where the engine reports to: the UI and the database.
pub trait EngineSink: Send + 'static {
    fn snapshot(&mut self, snapshot: &EngineSnapshot);
    /// Called before the session starts; if it fails, the session does not start.
    fn session_started(&mut self, start: &SessionStart) -> Result<(), String>;
    fn session_ended(&mut self, reason: StopReason);
    /// A master result, in the order it entered the log.
    fn master_outcome(&mut self, outcome: &Outcome);
    /// Every change of a match. The first call (`BuySent`) happens before the buy is sent; if it
    /// fails, the buy is not sent.
    fn record_match(&mut self, record: &MatchRecord) -> Result<(), String>;
}

#[derive(Debug, Clone, PartialEq)]
pub enum StartError {
    AlreadyRunning,
    InvalidSettings(Vec<FieldError>),
    /// The session could not be saved, so it was not started.
    Storage(String),
}

enum BuyResult {
    Accepted {
        contract_id: String,
    },
    /// Deriv may have opened the contract: reconcile, never re-send.
    Unknown(DerivError),
    Failed(DerivError),
}

enum Input {
    Client(Role, ClientEvent),
    Start {
        settings: SessionSettings,
        master: ClientHandle,
        follower: ClientHandle,
        currency: String,
        reply: oneshot::Sender<Result<(), StartError>>,
    },
    Stop,
    Snapshot(oneshot::Sender<EngineSnapshot>),
    MasterContract {
        transaction: Value,
        result: Result<Value, DerivError>,
    },
    MasterSold {
        contract_id: String,
        result: Result<Value, DerivError>,
    },
    Backfill(Result<Value, DerivError>),
    BuyDone {
        match_id: String,
        result: BuyResult,
    },
    FollowerPoc(Value),
    ResubscribePoc,
    Reconcile,
    Reconciled {
        match_id: String,
        result: Result<Option<String>, DerivError>,
    },
}

#[derive(Clone)]
pub struct EngineHandle {
    inputs: mpsc::UnboundedSender<Input>,
    running: Arc<AtomicBool>,
}

impl EngineHandle {
    pub fn spawn(
        sink: Box<dyn EngineSink>,
        limiter: Arc<RateLimiter>,
        config: EngineConfig,
    ) -> Self {
        let (inputs, receiver) = mpsc::unbounded_channel();
        let running = Arc::new(AtomicBool::new(false));

        let engine = Engine {
            inputs: inputs.clone(),
            sink,
            limiter,
            config,
            running: running.clone(),
            run: None,
            notice: None,
            last_snapshot: None,
        };
        tokio::spawn(engine.run(receiver));

        Self { inputs, running }
    }

    /// Whether a session is running (settings and accounts are locked).
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Forward a Deriv client event. Never blocks.
    pub fn feed(&self, role: Role, event: ClientEvent) {
        let _ = self.inputs.send(Input::Client(role, event));
    }

    pub async fn start(
        &self,
        settings: SessionSettings,
        master: ClientHandle,
        follower: ClientHandle,
        currency: String,
    ) -> Result<(), StartError> {
        let (reply, response) = oneshot::channel();
        let _ = self.inputs.send(Input::Start {
            settings,
            master,
            follower,
            currency,
            reply,
        });
        response.await.unwrap_or(Err(StartError::AlreadyRunning))
    }

    pub fn stop(&self) {
        let _ = self.inputs.send(Input::Stop);
    }

    pub async fn snapshot(&self) -> Option<EngineSnapshot> {
        let (reply, response) = oneshot::channel();
        let _ = self.inputs.send(Input::Snapshot(reply));
        response.await.ok()
    }
}

/// One session's live state and connections.
struct Run {
    session: Session,
    master: ClientHandle,
    follower: ClientHandle,
    currency: String,
    tracker: MasterTracker,
    outcomes: OutcomeQueue,
    master_down_since: Option<u64>,
    follower_connected: bool,
    /// The match in flight, from `BuySent` until it settles or fails.
    current: Option<MatchRecord>,
    /// The order behind `current`, kept for reconciling an unknown buy.
    current_order: Option<(MatchOrder, u64)>,
    reconcile_wanted: bool,
    reconcile_in_flight: bool,
    reconcile_misses: usize,
    reconcile_errors: usize,
    /// The last match whose buy failed, and when: a confirmation arriving after that is flagged.
    last_failed: Option<(MatchRecord, u64)>,
    shapes_logged: [bool; 2],
}

struct Engine {
    inputs: mpsc::UnboundedSender<Input>,
    sink: Box<dyn EngineSink>,
    limiter: Arc<RateLimiter>,
    config: EngineConfig,
    running: Arc<AtomicBool>,
    run: Option<Run>,
    notice: Option<String>,
    last_snapshot: Option<EngineSnapshot>,
}

impl Engine {
    async fn run(mut self, mut receiver: mpsc::UnboundedReceiver<Input>) {
        self.publish();

        while let Some(input) = receiver.recv().await {
            self.handle(input);
            self.publish();
        }
    }

    fn handle(&mut self, input: Input) {
        match input {
            Input::Start {
                settings,
                master,
                follower,
                currency,
                reply,
            } => {
                let _ = reply.send(self.start(settings, master, follower, currency));
            }
            Input::Snapshot(reply) => {
                let _ = reply.send(self.snapshot());
            }
            Input::Stop => {
                if let Some(run) = self.active() {
                    run.session.request_stop();
                }
            }
            other => {
                if self.active().is_some() {
                    self.handle_running(other);
                }
            }
        }
    }

    fn start(
        &mut self,
        settings: SessionSettings,
        master: ClientHandle,
        follower: ClientHandle,
        currency: String,
    ) -> Result<(), StartError> {
        if self.active().is_some() {
            return Err(StartError::AlreadyRunning);
        }
        let session = Session::start(settings.clone()).map_err(StartError::InvalidSettings)?;
        self.sink
            .session_started(&SessionStart {
                settings,
                master_account: master.account_id().to_string(),
                follower_account: follower.account_id().to_string(),
                currency: currency.clone(),
            })
            .map_err(StartError::Storage)?;

        tracing::info!(pattern = %session.pattern(), "session started");
        self.notice = None;
        self.run = Some(Run {
            session,
            master,
            follower,
            currency,
            tracker: MasterTracker::default(),
            outcomes: OutcomeQueue::default(),
            master_down_since: None,
            follower_connected: true,
            current: None,
            current_order: None,
            reconcile_wanted: false,
            reconcile_in_flight: false,
            reconcile_misses: 0,
            reconcile_errors: 0,
            last_failed: None,
            shapes_logged: [false; 2],
        });

        Ok(())
    }

    /// The run, if its session has not stopped.
    fn active(&mut self) -> Option<&mut Run> {
        self.run.as_mut().filter(|run| !run.session.is_stopped())
    }

    fn handle_running(&mut self, input: Input) {
        match input {
            Input::Client(Role::Master, event) => self.on_master_event(event),
            Input::Client(Role::Follower, event) => self.on_follower_event(event),
            Input::MasterContract {
                transaction,
                result,
            } => self.on_master_contract(transaction, result),
            Input::MasterSold {
                contract_id,
                result,
            } => {
                let run = self.run.as_mut().expect("active run");
                let win = match result {
                    Ok(message) => match run
                        .tracker
                        .outcome_from_contract(&message["proposal_open_contract"])
                    {
                        Some(MasterEvent::Outcome { win, .. }) => Some(win),
                        _ => None,
                    },
                    Err(error) => {
                        tracing::warn!(%contract_id, %error, "could not look up a master contract; outcome dropped");
                        None
                    }
                };
                run.outcomes.resolve_contract(&contract_id, win);
                self.flush_outcomes();
            }
            Input::Backfill(result) => self.on_backfill(result),
            Input::BuyDone { match_id, result } => self.on_buy_done(match_id, result),
            Input::FollowerPoc(contract) => self.on_follower_contract(&contract),
            Input::ResubscribePoc => self.subscribe_follower_contract(),
            Input::Reconcile => self.reconcile(),
            Input::Reconciled { match_id, result } => self.on_reconciled(match_id, result),
            Input::Start { .. } | Input::Stop | Input::Snapshot(_) => unreachable!("handled above"),
        }
    }

    // ─── Master ──────────────────────────────────────────────────────────────

    fn on_master_event(&mut self, event: ClientEvent) {
        let run = self.run.as_mut().expect("active run");

        match event {
            ClientEvent::Message(message) if msg_type(&message) == Some("transaction") => {
                match run.tracker.on_transaction(&message["transaction"]) {
                    Some(MasterEvent::Bought { contract_id }) => {
                        // Never decide on a log that is still missing earlier results.
                        if run.outcomes.has_pending() {
                            if run.session.phase() == &Phase::Armed {
                                self.notice = Some(WAITING_FOR_RESULTS.into());
                            }
                            return;
                        }
                        if !run.session.wants_copy() {
                            return;
                        }
                        let transaction = message["transaction"].clone();
                        let request = json!({"proposal_open_contract": 1, "contract_id": numeric(&contract_id)});
                        self.spawn_request(Role::Master, request, move |result| {
                            Input::MasterContract {
                                transaction,
                                result,
                            }
                        });
                    }
                    Some(MasterEvent::Outcome { contract_id, win }) => {
                        run.outcomes.push(Outcome { contract_id, win });
                        self.flush_outcomes();
                    }
                    Some(MasterEvent::NeedsContract { contract_id }) => {
                        run.outcomes.hold_contract(contract_id.clone());
                        let request = json!({"proposal_open_contract": 1, "contract_id": numeric(&contract_id)});
                        self.spawn_request(Role::Master, request, move |result| {
                            Input::MasterSold {
                                contract_id,
                                result,
                            }
                        });
                    }
                    None => {}
                }
            }
            ClientEvent::Disconnected { .. } => {
                run.master_down_since.get_or_insert_with(now_secs);
            }
            ClientEvent::Connected { .. } => {
                if let Some(since) = run.master_down_since.take() {
                    run.outcomes.hold_backfill();
                    let request = json!({
                        "profit_table": 1,
                        "date_from": since.saturating_sub(RECONCILE_SLACK_SECS).to_string(),
                        "sort": "ASC",
                        "limit": 50,
                    });
                    self.spawn_request(Role::Master, request, Input::Backfill);
                }
            }
            ClientEvent::Fatal(error) => self.halt(format!("Master connection stopped: {error}")),
            _ => {}
        }
    }

    fn on_master_contract(&mut self, transaction: Value, result: Result<Value, DerivError>) {
        let contract = match result {
            Ok(message) => message["proposal_open_contract"].clone(),
            Err(error) => {
                self.notice = Some(format!(
                    "Pattern matched but the master contract could not be read: {error}"
                ));
                return;
            }
        };

        let run = self.run.as_mut().expect("active run");
        if run.outcomes.has_pending() {
            self.notice = Some(WAITING_FOR_RESULTS.into());
            return;
        }
        if !run.shapes_logged[0] {
            run.shapes_logged[0] = true;
            tracing::info!(shape = %shape(&contract), "master contract (POC) shape");
        }

        let contract = match CopyContract::parse(&transaction, &contract) {
            Ok(contract) => contract,
            Err(reason) => {
                tracing::info!(%reason, "master trade not copyable; skipped");
                self.notice = Some(format!("Skipped a master trade: {reason}"));
                return;
            }
        };

        let match_id = format!("{:016x}", rand::random::<u64>());
        let order = match run.session.on_master_contract(contract, match_id) {
            CopyDecision::Place(order) => *order,
            CopyDecision::Skip(reason) => {
                tracing::info!(?reason, "pattern matched but the copy was skipped");
                self.notice = skip_notice(&reason);
                return;
            }
        };

        let record = MatchRecord {
            match_id: order.match_id.clone(),
            matched_at: now_millis(),
            master_contract_id: order.contract.contract_id.clone(),
            symbol: order.contract.symbol.clone(),
            contract_type: order.contract.contract_type.clone(),
            log_snapshot: order.log_snapshot.clone(),
            pattern: order.pattern.clone(),
            stake: order.stake,
            status: MatchStatus::BuySent,
            follower_contract_id: None,
            profit: None,
            message: None,
        };

        if let Err(error) = self.sink.record_match(&record) {
            tracing::error!(%error, "could not record the match; buy not sent");
            run.session.on_buy_failed(&order.match_id);
            self.notice = Some(format!(
                "Match not traded: it could not be saved ({error})."
            ));
            return;
        }

        tracing::info!(
            match_id = %order.match_id,
            symbol = %order.contract.symbol,
            contract_type = %order.contract.contract_type,
            duration = %format!("{}{}", order.contract.duration, order.contract.duration_unit),
            stake = order.stake,
            "pattern matched; buying"
        );
        run.current = Some(record);
        run.current_order = Some((order.clone(), now_secs()));
        self.spawn_buy(order);
    }

    fn on_backfill(&mut self, result: Result<Value, DerivError>) {
        let run = self.run.as_mut().expect("active run");
        let mut rows = match result {
            Ok(message) => message["profit_table"]["transactions"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
            Err(error) => {
                self.notice = Some(format!(
                    "Master trades settled while disconnected could not be loaded: {error}"
                ));
                Vec::new()
            }
        };

        if let Some(first) = rows.first() {
            tracing::info!(shape = %shape(first), count = rows.len(), "master backfill row shape");
        }
        rows.sort_by(|a, b| {
            number(&a["sell_time"])
                .unwrap_or(0.0)
                .total_cmp(&number(&b["sell_time"]).unwrap_or(0.0))
        });

        let outcomes = rows
            .iter()
            .filter_map(|row| match run.tracker.outcome_from_row(row) {
                Some(MasterEvent::Outcome { contract_id, win }) => {
                    Some(Outcome { contract_id, win })
                }
                _ => None,
            })
            .collect();
        run.outcomes.resolve_backfill(outcomes);
        self.flush_outcomes();
    }

    fn flush_outcomes(&mut self) {
        let run = self.run.as_mut().expect("active run");
        for outcome in run.outcomes.drain_ready() {
            run.session.on_master_outcome(outcome.win);
            self.sink.master_outcome(&outcome);
        }
    }

    // ─── Follower ────────────────────────────────────────────────────────────

    fn on_follower_event(&mut self, event: ClientEvent) {
        let run = self.run.as_mut().expect("active run");

        match event {
            ClientEvent::Connected { .. } => {
                run.follower_connected = true;
                match run.session.phase() {
                    Phase::FollowerOpen { .. } => self.subscribe_follower_contract(),
                    Phase::BuyUnknown { .. } if run.reconcile_wanted => self.reconcile(),
                    _ => {}
                }
            }
            ClientEvent::Disconnected { .. } => run.follower_connected = false,
            ClientEvent::Fatal(error) => self.halt(format!("Follower connection stopped: {error}")),
            ClientEvent::Message(message) => match msg_type(&message) {
                Some("proposal_open_contract") => {
                    self.on_follower_contract(&message["proposal_open_contract"])
                }
                // A buy answer that arrived after its request gave up.
                Some("buy") => match (
                    run.session.phase().clone(),
                    id(&message["buy"]["contract_id"]),
                ) {
                    (Phase::BuyUnknown { match_id }, Some(contract_id)) => {
                        self.accept(&match_id, contract_id)
                    }
                    (_, Some(contract_id)) => self.on_late_confirmation(contract_id, None),
                    _ => {}
                },
                Some("transaction") => {
                    let transaction = &message["transaction"];
                    let symbol = transaction["underlying_symbol"].as_str();
                    if let (Phase::BuyUnknown { match_id }, Some("buy"), Some(contract_id)) = (
                        run.session.phase().clone(),
                        transaction["action"].as_str(),
                        id(&transaction["contract_id"]),
                    ) && run
                        .current
                        .as_ref()
                        .is_some_and(|c| symbol.is_none_or(|s| s == c.symbol))
                    {
                        self.accept(&match_id, contract_id);
                    } else if transaction["action"].as_str() == Some("buy")
                        && let Some(contract_id) = id(&transaction["contract_id"])
                    {
                        let symbol = symbol.map(str::to_string);
                        self.on_late_confirmation(contract_id, symbol.as_deref());
                    }
                }
                _ => {}
            },
            ClientEvent::Connecting { .. } => {}
        }
    }

    fn spawn_buy(&self, order: MatchOrder) {
        let run = self.run.as_ref().expect("active run");
        let follower = run.follower.clone();
        let currency = run.currency.clone();
        let limiter = self.limiter.clone();
        let inputs = self.inputs.clone();

        tokio::spawn(async move {
            let match_id = order.match_id.clone();
            let result = buy(&follower, &limiter, &order, &currency).await;
            let _ = inputs.send(Input::BuyDone { match_id, result });
        });
    }

    fn on_buy_done(&mut self, match_id: String, result: BuyResult) {
        match result {
            BuyResult::Accepted { contract_id } => self.accept(&match_id, contract_id),
            BuyResult::Failed(error) => self.fail(&match_id, error.to_string()),
            BuyResult::Unknown(error) => {
                let run = self.run.as_mut().expect("active run");
                if !run.session.on_buy_unknown(&match_id) {
                    return;
                }
                tracing::warn!(%match_id, %error, "buy outcome unknown; reconciling");
                run.reconcile_wanted = true;
                let connected = run.follower_connected;
                self.update_current(|record| {
                    record.status = MatchStatus::BuyUnknown;
                    record.message =
                        Some(format!("{error} Checking whether the buy went through…"));
                });
                if connected {
                    let delay = self.config.reconcile_delays[0];
                    self.later(Input::Reconcile, delay);
                }
            }
        }
    }

    fn accept(&mut self, match_id: &str, contract_id: String) {
        let run = self.run.as_mut().expect("active run");
        if !run.session.on_buy_accepted(match_id, contract_id.clone()) {
            return;
        }
        tracing::info!(%match_id, %contract_id, "follower contract open");
        run.reconcile_wanted = false;
        run.reconcile_misses = 0;
        run.reconcile_errors = 0;
        self.update_current(|record| {
            record.status = MatchStatus::Open;
            record.follower_contract_id = Some(contract_id);
            record.message = None;
        });
        self.subscribe_follower_contract();
    }

    fn fail(&mut self, match_id: &str, reason: String) {
        let run = self.run.as_mut().expect("active run");
        if !run.session.on_buy_failed(match_id) {
            return;
        }
        tracing::warn!(%match_id, %reason, "follower buy failed");
        run.reconcile_wanted = false;
        run.reconcile_misses = 0;
        run.reconcile_errors = 0;
        self.notice = Some(format!("Follower buy failed: {reason}"));
        self.update_current(|record| {
            record.status = MatchStatus::BuyFailed;
            record.message = Some(reason);
        });
        let run = self.run.as_mut().expect("active run");
        run.last_failed = run.current.clone().map(|record| (record, now_secs()));
        self.finish_current();
    }

    /// Track the open follower contract to settlement. Sent again after every follower reconnect.
    fn subscribe_follower_contract(&mut self) {
        let run = self.run.as_ref().expect("active run");
        let Phase::FollowerOpen { contract_id, .. } = run.session.phase() else {
            return;
        };
        let request = json!({"proposal_open_contract": 1, "contract_id": numeric(contract_id), "subscribe": 1});
        let inputs = self.inputs.clone();
        let retry_delay = self.config.retry_delay;

        self.spawn_request(Role::Follower, request, move |result| match result {
            Ok(message) => Input::FollowerPoc(message["proposal_open_contract"].clone()),
            Err(DerivError::Disconnected) => Input::FollowerPoc(Value::Null), // resubscribed on reconnect
            Err(error) => {
                tracing::warn!(%error, "follower contract subscription failed; retrying");
                let inputs = inputs.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(retry_delay).await;
                    let _ = inputs.send(Input::ResubscribePoc);
                });
                Input::FollowerPoc(Value::Null)
            }
        });
    }

    fn on_follower_contract(&mut self, contract: &Value) {
        let run = self.run.as_mut().expect("active run");
        let Phase::FollowerOpen {
            match_id,
            contract_id,
        } = run.session.phase().clone()
        else {
            return;
        };
        if id(&contract["contract_id"]).as_deref() != Some(contract_id.as_str()) {
            return;
        }
        if !run.shapes_logged[1] {
            run.shapes_logged[1] = true;
            tracing::info!(shape = %shape(contract), "follower contract (POC) shape");
        }
        let Some(profit) = contract_profit(contract) else {
            return;
        };
        let Some(settlement) = run.session.on_follower_settled(&match_id, profit) else {
            return;
        };

        tracing::info!(%match_id, profit, win = settlement.win, "follower contract settled");
        if let Some(reason) = settlement.stopped {
            self.notice = Some(stop_notice(reason));
        }
        self.update_current(|record| {
            record.status = if settlement.win {
                MatchStatus::Won
            } else {
                MatchStatus::Lost
            };
            record.profit = Some(profit);
        });
        self.finish_current();
    }

    /// Look for the contract an unknown buy may have opened: open positions first, then closed ones.
    fn reconcile(&mut self) {
        let run = self.run.as_ref().expect("active run");
        let (Phase::BuyUnknown { match_id }, Some((order, sent_at))) =
            (run.session.phase(), &run.current_order)
        else {
            return;
        };
        if !run.follower_connected || run.reconcile_in_flight {
            return;
        }

        let follower = run.follower.clone();
        let limiter = self.limiter.clone();
        let inputs = self.inputs.clone();
        let match_id = match_id.clone();
        let order = order.clone();
        let since = sent_at.saturating_sub(RECONCILE_SLACK_SECS);
        self.run.as_mut().expect("active run").reconcile_in_flight = true;

        tokio::spawn(async move {
            let wanted = BoughtContract::of_order(&order);
            let result =
                find_bought_contract(&follower, &limiter, &wanted, since, &HashSet::new()).await;
            let _ = inputs.send(Input::Reconciled { match_id, result });
        });
    }

    /// A search found the contract, found nothing, or could not run. Nothing found is only final
    /// after every scheduled search; errors retry on the same schedule without ever failing the buy.
    fn on_reconciled(&mut self, match_id: String, result: Result<Option<String>, DerivError>) {
        let delays = self.config.reconcile_delays.clone();
        let run = self.run.as_mut().expect("active run");
        run.reconcile_in_flight = false;

        match result {
            Ok(Some(contract_id)) => self.accept(&match_id, contract_id),
            Ok(None) => {
                run.reconcile_misses += 1;
                match delays.get(run.reconcile_misses) {
                    Some(&delay) => self.later(Input::Reconcile, delay),
                    None => self.fail(
                        &match_id,
                        "Deriv shows no contract for this buy; nothing was opened.".into(),
                    ),
                }
            }
            Err(error) => {
                run.reconcile_errors += 1;
                let delay = delays[run.reconcile_errors.min(delays.len() - 1)];
                tracing::warn!(%error, ?delay, "could not check the unconfirmed buy; retrying");
                self.later(Input::Reconcile, delay);
            }
        }
    }

    /// Deriv confirmed a buy after it was declared failed. It cannot be tracked any more, so say so loudly.
    fn on_late_confirmation(&mut self, contract_id: String, symbol: Option<&str>) {
        let run = self.run.as_mut().expect("active run");
        if run.session.phase() != &Phase::Armed {
            return;
        }
        let Some((record, failed_at)) = &run.last_failed else {
            return;
        };
        if now_secs().saturating_sub(*failed_at) > LATE_CONFIRMATION_SECS
            || symbol.is_some_and(|s| s != record.symbol)
        {
            return;
        }

        let mut record = record.clone();
        run.last_failed = None;
        let message = format!(
            "Deriv confirmed this buy after it was marked failed (contract {contract_id}). It is open on the follower account but not tracked here."
        );
        tracing::error!(match_id = %record.match_id, %contract_id, "late buy confirmation for a failed match");
        record.message = Some(message.clone());
        self.notice = Some(message);
        if let Err(error) = self.sink.record_match(&record) {
            tracing::error!(%error, "could not record the late confirmation");
        }
    }

    // ─── Helpers ─────────────────────────────────────────────────────────────

    fn update_current(&mut self, change: impl FnOnce(&mut MatchRecord)) {
        let run = self.run.as_mut().expect("active run");
        let Some(record) = run.current.as_mut() else {
            return;
        };
        change(record);
        if let Err(error) = self.sink.record_match(record) {
            tracing::error!(%error, "could not record a match update");
        }
    }

    fn finish_current(&mut self) {
        let run = self.run.as_mut().expect("active run");
        run.current = None;
        run.current_order = None;
    }

    /// Stop the session because a connection is gone for good.
    fn halt(&mut self, reason: String) {
        tracing::error!(%reason, "stopping the session");
        self.notice = Some(reason);
        let Some(run) = self.run.as_mut() else {
            return;
        };
        run.session.abort(StopReason::ConnectionLost);
        if run.current.is_some() {
            self.update_current(|record| {
                record.message = Some(
                    "The session stopped before this trade finished. It still settles on Deriv; check the follower account."
                        .into(),
                );
            });
        }
    }

    fn spawn_request(
        &self,
        role: Role,
        request: Value,
        into: impl FnOnce(Result<Value, DerivError>) -> Input + Send + 'static,
    ) {
        let run = self.run.as_ref().expect("active run");
        let client = match role {
            Role::Master => run.master.clone(),
            Role::Follower => run.follower.clone(),
        };
        let limiter = self.limiter.clone();
        let inputs = self.inputs.clone();

        tokio::spawn(async move {
            if is_trade_bucket(&request) {
                limiter.acquire().await;
            }
            let result = client.request(request).await;
            let _ = inputs.send(into(result));
        });
    }

    fn later(&self, input: Input, delay: Duration) {
        let inputs = self.inputs.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = inputs.send(input);
        });
    }

    fn snapshot(&self) -> EngineSnapshot {
        let Some(run) = &self.run else {
            return EngineSnapshot {
                running: false,
                phase: PhaseView::Idle,
                stop_reason: None,
                pattern: None,
                log: String::new(),
                progress: 0,
                stats: Stats::default(),
                notice: self.notice.clone(),
            };
        };

        let (phase, stop_reason) = match run.session.phase() {
            Phase::Armed => (PhaseView::Armed, None),
            Phase::BuySent { .. } => (PhaseView::BuySent, None),
            Phase::BuyUnknown { .. } => (PhaseView::BuyUnknown, None),
            Phase::FollowerOpen { .. } => (PhaseView::Open, None),
            Phase::Stopped(reason) => (PhaseView::Stopped, Some(*reason)),
        };

        EngineSnapshot {
            running: !run.session.is_stopped(),
            phase,
            stop_reason,
            pattern: Some(run.session.pattern().to_string()),
            log: run.session.log().to_string(),
            progress: run.session.pattern().progress(run.session.log()) as u32,
            stats: run.session.stats().clone(),
            notice: self.notice.clone(),
        }
    }

    fn publish(&mut self) {
        let snapshot = self.snapshot();
        let was_running = self.running.swap(snapshot.running, Ordering::SeqCst);
        if was_running
            && !snapshot.running
            && let Some(reason) = snapshot.stop_reason
        {
            tracing::info!(?reason, "session stopped");
            self.sink.session_ended(reason);
        }
        if self.last_snapshot.as_ref() != Some(&snapshot) {
            self.sink.snapshot(&snapshot);
            self.last_snapshot = Some(snapshot);
        }
    }
}

/// Price the copy, then buy it. Anything before the `buy` is sent fails cleanly; a `buy` that
/// drops or times out is `Unknown`.
async fn buy(
    follower: &ClientHandle,
    limiter: &RateLimiter,
    order: &MatchOrder,
    currency: &str,
) -> BuyResult {
    limiter.acquire().await;
    let proposal = match follower
        .request(order.contract.proposal_request(order.stake, currency))
        .await
    {
        Ok(proposal) => proposal,
        Err(error) => return BuyResult::Failed(error),
    };
    let Some(proposal_id) = proposal["proposal"]["id"].as_str() else {
        return BuyResult::Failed(DerivError::Api {
            code: "UnexpectedResponse".into(),
            message: "Deriv returned a price without an ID.".into(),
        });
    };

    limiter.acquire().await;
    match follower
        .request(json!({"buy": proposal_id, "price": order.stake}))
        .await
    {
        Ok(response) => match id(&response["buy"]["contract_id"]) {
            Some(contract_id) => BuyResult::Accepted { contract_id },
            None => BuyResult::Unknown(DerivError::Api {
                code: "UnexpectedResponse".into(),
                message: "Deriv confirmed the buy without a contract ID.".into(),
            }),
        },
        Err(error @ (DerivError::Disconnected | DerivError::Timeout)) => BuyResult::Unknown(error),
        Err(error) => BuyResult::Failed(error),
    }
}

/// What a buy would have opened on the follower account.
pub struct BoughtContract<'a> {
    pub symbol: &'a str,
    pub contract_type: &'a str,
    pub stake: f64,
}

impl<'a> BoughtContract<'a> {
    fn of_order(order: &'a MatchOrder) -> Self {
        Self {
            symbol: &order.contract.symbol,
            contract_type: &order.contract.contract_type,
            stake: order.stake,
        }
    }

    pub fn of_record(record: &'a MatchRecord) -> Self {
        Self {
            symbol: &record.symbol,
            contract_type: &record.contract_type,
            stake: record.stake,
        }
    }
}

/// Search the follower's open positions, then its recently closed ones, for the contract a buy
/// opened. Contracts in `taken` already belong to another match.
pub async fn find_bought_contract(
    follower: &ClientHandle,
    limiter: &RateLimiter,
    wanted: &BoughtContract<'_>,
    since: u64,
    taken: &HashSet<String>,
) -> Result<Option<String>, DerivError> {
    let is_wanted = |row: &Value| {
        is_bought_row(row, wanted, since)
            && id(&row["contract_id"]).is_some_and(|c| !taken.contains(&c))
    };
    limiter.acquire().await;
    let portfolio = follower.request(json!({"portfolio": 1})).await?;
    let open = portfolio["portfolio"]["contracts"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if let Some(first) = open.first() {
        tracing::info!(shape = %shape(first), "follower portfolio row shape");
    }
    if let Some(found) = open.iter().find(|row| is_wanted(row)) {
        return Ok(id(&found["contract_id"]));
    }

    limiter.acquire().await;
    let closed = follower
        .request(
            json!({"profit_table": 1, "date_from": since.to_string(), "sort": "ASC", "limit": 50}),
        )
        .await?;
    let rows = closed["profit_table"]["transactions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if let Some(first) = rows.first() {
        tracing::info!(shape = %shape(first), "follower profit table row shape");
    }
    Ok(rows
        .iter()
        .find(|row| is_wanted(row))
        .and_then(|row| id(&row["contract_id"])))
}

/// A portfolio or profit-table row that is the wanted contract: same symbol and type, bought at
/// this stake, bought around the time of the buy.
fn is_bought_row(row: &Value, contract: &BoughtContract, since: u64) -> bool {
    let prefix = format!("{}_{}_", contract.contract_type, contract.symbol);
    let same_contract = match (
        row["contract_type"].as_str(),
        row["underlying_symbol"].as_str().or(row["symbol"].as_str()),
    ) {
        (Some(contract_type), Some(symbol)) => {
            contract_type == contract.contract_type && symbol == contract.symbol
        }
        _ => row["shortcode"]
            .as_str()
            .is_some_and(|code| code.starts_with(&prefix)),
    };
    let recent = number(&row["purchase_time"])
        .is_none_or(|at| at >= since as f64 && at <= (since + BUY_WINDOW_SECS) as f64);
    let same_stake =
        number(&row["buy_price"]).is_none_or(|price| (price - contract.stake).abs() < 0.01);

    same_contract && recent && same_stake
}

fn is_trade_bucket(request: &Value) -> bool {
    ["proposal", "proposal_open_contract", "buy", "sell"]
        .iter()
        .any(|key| request.get(key).is_some())
}

/// Deriv expects numeric contract IDs; keep anything else as text.
pub fn numeric(contract_id: &str) -> Value {
    contract_id
        .parse::<u64>()
        .map(Value::from)
        .unwrap_or_else(|_| json!(contract_id))
}

fn skip_notice(reason: &SkipReason) -> Option<String> {
    match reason {
        SkipReason::Filtered => Some(
            "Pattern matched, but the master's trade is outside your symbol or trade-type filter."
                .into(),
        ),
        SkipReason::StopLossBudgetSpent => Some(
            "Pattern matched, but the stop-loss budget left is below the minimum stake.".into(),
        ),
        SkipReason::NotArmed | SkipReason::NoMatch => None,
    }
}

fn stop_notice(reason: StopReason) -> String {
    match reason {
        StopReason::User => "Stopped.",
        StopReason::MaxWins => "Stopped: win limit reached.",
        StopReason::MaxLosses => "Stopped: loss limit reached.",
        StopReason::MaxTrades => "Stopped: trade limit reached.",
        StopReason::TakeProfit => "Stopped: take profit reached.",
        StopReason::StopLoss => "Stopped: stop loss reached.",
        StopReason::MaxMartingale => "Stopped: the last martingale level lost.",
        StopReason::ConnectionLost => "Stopped: a Deriv connection was lost for good.",
    }
    .into()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn now_millis() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order() -> MatchOrder {
        MatchOrder {
            match_id: "m".into(),
            log_snapshot: "1".into(),
            pattern: "1".into(),
            stake: 1.0,
            contract: CopyContract {
                contract_id: "1".into(),
                transaction_id: None,
                symbol: "R_50".into(),
                contract_type: "DIGITEVEN".into(),
                duration: 1,
                duration_unit: "t".into(),
                barrier: None,
                barrier2: None,
                buy_price: Some(1.0),
            },
        }
    }

    #[test]
    fn recognises_the_orders_contract_in_portfolio_or_profit_table_rows() {
        let order = order();
        let o = BoughtContract::of_order(&order);
        assert!(is_bought_row(
            &json!({"contract_type": "DIGITEVEN", "underlying_symbol": "R_50", "purchase_time": 105, "buy_price": "1.00"}),
            &o,
            100
        ));
        assert!(is_bought_row(
            &json!({"shortcode": "DIGITEVEN_R_50_1.95_105_1T", "purchase_time": 105}),
            &o,
            100
        ));
        assert!(!is_bought_row(
            &json!({"contract_type": "DIGITODD", "underlying_symbol": "R_50", "purchase_time": 105}),
            &o,
            100
        ));
        assert!(
            !is_bought_row(
                &json!({"contract_type": "DIGITEVEN", "underlying_symbol": "R_50", "purchase_time": 90}),
                &o,
                100
            ),
            "bought before"
        );
        assert!(
            !is_bought_row(
                &json!({"contract_type": "DIGITEVEN", "underlying_symbol": "R_50", "buy_price": 5}),
                &o,
                100
            ),
            "another stake"
        );
        assert!(
            !is_bought_row(
                &json!({"contract_type": "DIGITEVEN", "underlying_symbol": "R_50", "purchase_time": 100 + BUY_WINDOW_SECS + 1}),
                &o,
                100
            ),
            "bought long after"
        );
    }

    #[test]
    fn only_trading_calls_use_the_trade_bucket() {
        assert!(is_trade_bucket(&json!({"proposal_open_contract": 1})));
        assert!(!is_trade_bucket(&json!({"profit_table": 1})));
        assert_eq!(numeric("123"), json!(123));
        assert_eq!(numeric("abc"), json!("abc"));
    }
}
