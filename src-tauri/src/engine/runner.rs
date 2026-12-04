//! The engine actor: the only owner of the trading session. Deriv events and the results of its own
//! requests arrive as messages; requests run in spawned tasks that report back, so nothing here waits
//! on the network and no lock guards a trading decision.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use specta::Type;
use tokio::sync::{mpsc, oneshot};

use super::claims::Claims;
use super::contract::CopyContract;
use super::master::{MasterEvent, MasterTracker, contract_profit};
use super::outcomes::{Outcome, OutcomeQueue};
use super::session::{
    CopyDecision, FieldError, MatchOrder, Session, SessionSettings, SessionState, SkipReason, Slot,
    Stats, StopReason,
};
use crate::deriv::limiter::RateLimiter;
use crate::deriv::messages::{id, msg_type, number, shape};
use crate::deriv::{ClientEvent, ClientHandle, DerivError};
use crate::role::Role;

/// How far before a buy to look when searching for the contract it may have opened.
const RECONCILE_SLACK_SECS: u64 = 10;
/// A buy's contract starts within this long of the search's `since` (slack plus the request
/// timeout, with room to spare). Anything later is another trade on the account.
pub(crate) const BUY_WINDOW_SECS: u64 = 120;

/// Unix seconds now.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

#[derive(Clone)]
pub struct EngineConfig {
    /// Waits before each search for the contract of an unconfirmed buy. The buy is declared failed
    /// only after every search finds nothing; until then its slot stays taken.
    pub reconcile_delays: Vec<Duration>,
    pub retry_delay: Duration,
    /// Stamps when a buy was sent, which bounds the search for its contract.
    pub clock: Clock,
}

impl std::fmt::Debug for EngineConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineConfig")
            .field("reconcile_delays", &self.reconcile_delays)
            .field("retry_delay", &self.retry_delay)
            .finish_non_exhaustive()
    }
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
            clock: Arc::new(now_secs),
        }
    }
}

const WAITING_FOR_RESULTS: &str =
    "Skipped a master trade: earlier master results were still loading.";

const NOTHING_FOUND: &str = "Deriv shows no contract for this buy; nothing was opened.";

/// How long after a failed buy a late confirmation from Deriv is still flagged.
const LATE_CONFIRMATION_SECS: u64 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum SessionStateView {
    Idle,
    Armed,
    Paused,
    /// A limit was hit or a stop asked for: no new copies, the open ones finish first.
    Stopping,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EngineSnapshot {
    pub running: bool,
    pub state: SessionStateView,
    pub stop_reason: Option<StopReason>,
    pub pattern: Option<String>,
    pub pattern_enabled: bool,
    pub log: String,
    /// How much of the pattern the log has built (for highlighting).
    pub progress: u32,
    pub stats: Stats,
    /// Follower copies not settled yet (bought, being bought or being checked).
    pub open_count: u32,
    pub max_open: u32,
    /// Unix milliseconds.
    pub started_at: Option<f64>,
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
    /// Absent on rows saved before these details were kept.
    pub payout: Option<f64>,
    pub duration: Option<u32>,
    pub duration_unit: Option<String>,
    pub barrier: Option<String>,
    pub longcode: Option<String>,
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
    /// Follower contracts already tied to a match: a search must not hand one out twice.
    fn known_contracts(&mut self) -> HashSet<String> {
        HashSet::new()
    }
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
        /// The `buy` object of the response; empty when found by reconciling.
        details: Value,
    },
    /// Deriv may have opened the contract: reconcile, never re-send.
    Unknown {
        error: DerivError,
        /// Unix seconds, taken when the `buy` went out (after any wait on the rate limiter).
        sent_at: u64,
    },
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
    Pause,
    Resume,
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
    ResubscribePoc(String),
    /// Queue this match's unconfirmed buy for a search.
    Reconcile(String),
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
        claims: Claims,
        config: EngineConfig,
    ) -> Self {
        let (inputs, receiver) = mpsc::unbounded_channel();
        let running = Arc::new(AtomicBool::new(false));

        let engine = Engine {
            inputs: inputs.clone(),
            sink,
            limiter,
            claims,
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

    /// Stop copying; the master log and open copies keep being tracked.
    pub fn pause(&self) {
        let _ = self.inputs.send(Input::Pause);
    }

    /// Copy again, starting from an empty log.
    pub fn resume(&self) {
        let _ = self.inputs.send(Input::Resume);
    }

    pub async fn snapshot(&self) -> Option<EngineSnapshot> {
        let (reply, response) = oneshot::channel();
        let _ = self.inputs.send(Input::Snapshot(reply));
        response.await.ok()
    }
}

/// A follower copy from `BuySent` until it settles or fails.
struct OpenCopy {
    record: MatchRecord,
    /// Kept for reconciling an unknown buy.
    order: MatchOrder,
    /// Unix seconds: when the match was made, then when its `buy` went out.
    sent_at: u64,
    /// A contract subscription was sent since the follower last connected.
    subscribed: bool,
    reconcile_misses: usize,
    reconcile_errors: usize,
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
    /// Unix milliseconds.
    started_at: f64,
    /// match_id → its copy, mirroring the session's slots.
    open: BTreeMap<String, OpenCopy>,
    /// Unknown buys waiting for a search. Searches run one at a time, so two of them can never
    /// claim the same contract.
    reconcile_queue: VecDeque<String>,
    reconcile_in_flight: Option<String>,
    /// Master contracts already copied: a repeated buy message never places a second copy.
    copied_masters: HashSet<String>,
    /// The last match whose buy failed, and when: a confirmation arriving after that is flagged.
    last_failed: Option<(MatchRecord, u64)>,
    shapes_logged: [bool; 3],
}

impl Run {
    /// Another buy of the same contract and stake is still waiting for its answer.
    fn twin_waiting(&self, match_id: &str) -> bool {
        let Some(copy) = self.open.get(match_id) else {
            return false;
        };
        let wanted = BoughtContract::of_order(&copy.order);
        self.open.iter().any(|(id, other)| {
            id != match_id
                && self.session.slots().get(id) == Some(&Slot::BuySent)
                && BoughtContract::of_order(&other.order).same_as(&wanted)
        })
    }
}

struct Engine {
    inputs: mpsc::UnboundedSender<Input>,
    sink: Box<dyn EngineSink>,
    limiter: Arc<RateLimiter>,
    /// Follower contracts tied to a match, shared with recovery.
    claims: Claims,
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
                    if let Some(reason) = run.session.stopping() {
                        let open = run.open.len();
                        self.notice = Some(finishing_notice(reason, open));
                    }
                }
            }
            Input::Pause => {
                if let Some(run) = self.active() {
                    run.session.pause();
                }
            }
            Input::Resume => {
                if let Some(run) = self.active()
                    && run.session.resume()
                {
                    // Results from the pause still being looked up never reach the new log.
                    run.outcomes.mute_queued();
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

        tracing::info!(pattern = ?session.pattern().map(ToString::to_string), max_open = session.max_open(), "session started");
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
            started_at: now_millis(),
            open: BTreeMap::new(),
            reconcile_queue: VecDeque::new(),
            reconcile_in_flight: None,
            copied_masters: HashSet::new(),
            last_failed: None,
            shapes_logged: [false; 3],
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
            Input::ResubscribePoc(match_id) => {
                if let Some(copy) = self
                    .run
                    .as_mut()
                    .expect("active run")
                    .open
                    .get_mut(&match_id)
                {
                    copy.subscribed = false;
                }
                self.subscribe_follower_contract(&match_id);
            }
            Input::Reconcile(match_id) => {
                self.queue_reconcile(match_id);
                self.reconcile();
            }
            Input::Reconciled { match_id, result } => self.on_reconciled(match_id, result),
            Input::Start { .. }
            | Input::Stop
            | Input::Pause
            | Input::Resume
            | Input::Snapshot(_) => unreachable!("handled above"),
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
                            if run.session.wants_copy() {
                                self.notice = Some(WAITING_FOR_RESULTS.into());
                            }
                            return;
                        }
                        if !run.session.wants_copy() {
                            if run.session.matches_now() {
                                self.notice = skip_notice(&SkipReason::AtCapacity, run.open.len());
                            }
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

        if run.copied_masters.contains(&contract.contract_id) {
            tracing::info!(master_contract_id = %contract.contract_id, "master buy seen again; already copied");
            return;
        }
        let match_id = format!("{:016x}", rand::random::<u64>());
        let order = match run.session.on_master_contract(contract, match_id) {
            CopyDecision::Place(order) => {
                run.copied_masters.insert(order.contract.contract_id.clone());
                *order
            }
            CopyDecision::Skip(reason) => {
                tracing::info!(?reason, "pattern matched but the copy was skipped");
                self.notice = skip_notice(&reason, run.open.len());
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
            payout: None,
            duration: Some(order.contract.duration),
            duration_unit: Some(order.contract.duration_unit.clone()),
            barrier: order.contract.barrier.clone(),
            longcode: None,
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
        run.open.insert(
            order.match_id.clone(),
            OpenCopy {
                record,
                order: order.clone(),
                sent_at: (self.config.clock)(),
                subscribed: false,
                reconcile_misses: 0,
                reconcile_errors: 0,
            },
        );
        self.claims.buy_pending(
            &order.match_id,
            BoughtContract::of_order(&order),
            (self.config.clock)(),
        );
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
        for (outcome, muted) in run.outcomes.drain_ready_marked() {
            if !muted {
                run.session.on_master_outcome(outcome.win);
            }
            self.sink.master_outcome(&outcome);
        }
    }

    // ─── Follower ────────────────────────────────────────────────────────────

    fn on_follower_event(&mut self, event: ClientEvent) {
        let run = self.run.as_mut().expect("active run");

        match event {
            ClientEvent::Connected { .. } => {
                run.follower_connected = true;
                let mut open = Vec::new();
                for (match_id, slot) in run.session.slots() {
                    match slot {
                        Slot::Open { .. } => open.push(match_id.clone()),
                        Slot::BuyUnknown => {
                            if !run.reconcile_queue.contains(match_id)
                                && run.reconcile_in_flight.as_ref() != Some(match_id)
                            {
                                run.reconcile_queue.push_back(match_id.clone());
                            }
                        }
                        Slot::BuySent => {}
                    }
                }
                for match_id in open {
                    self.subscribe_follower_contract(&match_id);
                }
                self.reconcile();
            }
            ClientEvent::Disconnected { .. } => {
                run.follower_connected = false;
                for copy in run.open.values_mut() {
                    copy.subscribed = false;
                }
            }
            ClientEvent::Fatal(error) => self.halt(format!("Follower connection stopped: {error}")),
            ClientEvent::Message(message) => match msg_type(&message) {
                Some("proposal_open_contract") => {
                    self.on_follower_contract(&message["proposal_open_contract"])
                }
                // A buy answer that arrived after its request gave up.
                Some("buy") => {
                    if let Some(contract_id) = id(&message["buy"]["contract_id"]) {
                        let stake = number(&message["buy"]["buy_price"]);
                        self.on_stream_buy(contract_id, None, None, stake);
                    }
                }
                Some("transaction") => {
                    let transaction = &message["transaction"];
                    if transaction["action"].as_str() == Some("buy")
                        && let Some(contract_id) = id(&transaction["contract_id"])
                    {
                        let symbol = transaction["underlying_symbol"].as_str();
                        let contract_type = transaction["contract_type"].as_str();
                        let stake = number(&transaction["amount"]).map(f64::abs);
                        self.on_stream_buy(contract_id, symbol, contract_type, stake);
                    }
                }
                _ => {}
            },
            ClientEvent::Connecting { .. } => {}
        }
    }

    /// The follower stream reported a buy. A contract no match holds yet belongs to the oldest
    /// unconfirmed buy that looks the same, unless a buy still waiting for its answer could own it.
    fn on_stream_buy(
        &mut self,
        contract_id: String,
        symbol: Option<&str>,
        contract_type: Option<&str>,
        stake: Option<f64>,
    ) {
        let run = self.run.as_ref().expect("active run");
        if self.claims.contains(&contract_id) {
            return;
        }
        let looks_like = |match_id: &String, copy: &OpenCopy, wanted: &Slot| {
            run.session.slots().get(match_id) == Some(wanted)
                && symbol.is_none_or(|s| s == copy.record.symbol)
                && contract_type.is_none_or(|t| t == copy.record.contract_type)
                && stake.is_none_or(|p| (p - copy.record.stake).abs() < 0.01)
        };
        if run
            .open
            .iter()
            .any(|(match_id, copy)| looks_like(match_id, copy, &Slot::BuySent))
        {
            return; // its own answer decides
        }
        let oldest_unknown = run
            .open
            .iter()
            .filter(|(match_id, copy)| looks_like(match_id, copy, &Slot::BuyUnknown))
            .min_by(|a, b| a.1.record.matched_at.total_cmp(&b.1.record.matched_at))
            .map(|(match_id, _)| match_id.clone());
        match oldest_unknown {
            Some(match_id) => {
                self.accept(&match_id, contract_id, &Value::Null, false);
            }
            None => self.on_late_confirmation(contract_id, symbol),
        }
    }

    fn spawn_buy(&self, order: MatchOrder) {
        let run = self.run.as_ref().expect("active run");
        let follower = run.follower.clone();
        let currency = run.currency.clone();
        let limiter = self.limiter.clone();
        let inputs = self.inputs.clone();
        let clock = self.config.clock.clone();

        tokio::spawn(async move {
            let match_id = order.match_id.clone();
            let result = buy(&follower, &limiter, &clock, &order, &currency).await;
            let _ = inputs.send(Input::BuyDone { match_id, result });
        });
    }

    fn on_buy_done(&mut self, match_id: String, result: BuyResult) {
        match result {
            BuyResult::Accepted {
                contract_id,
                details,
            } => {
                let run = self.run.as_mut().expect("active run");
                if !run.shapes_logged[2] {
                    run.shapes_logged[2] = true;
                    tracing::info!(
                        payout = %json_type(&details["payout"]),
                        longcode = %json_type(&details["longcode"]),
                        "first buy response: detail fields"
                    );
                }
                self.accept(&match_id, contract_id, &details, true);
            }
            BuyResult::Failed(error) => self.fail(&match_id, error.to_string()),
            BuyResult::Unknown { error, sent_at } => {
                let run = self.run.as_mut().expect("active run");
                if !run.session.on_buy_unknown(&match_id) {
                    return;
                }
                if let Some(copy) = run.open.get_mut(&match_id) {
                    copy.sent_at = sent_at;
                }
                tracing::warn!(%match_id, %error, "buy outcome unknown; reconciling");
                let connected = run.follower_connected;
                self.update(&match_id, |record| {
                    record.status = MatchStatus::BuyUnknown;
                    record.message =
                        Some(format!("{error} Checking whether the buy went through…"));
                });
                // Disconnected: queued when the follower is back.
                if connected {
                    let delay = self.config.reconcile_delays[0];
                    self.later(Input::Reconcile(match_id), delay);
                }
            }
        }
    }

    /// Tie the contract to this match. False when the match is no longer waiting for its buy, or
    /// the contract already belongs to another match. A guess (stream or search) loses to any
    /// earlier claim. Deriv's own answer to this buy only loses to another copy of this session
    /// tracking the contract: a recovery guess must never leave a bought contract untracked.
    fn accept(
        &mut self,
        match_id: &str,
        contract_id: String,
        details: &Value,
        answered: bool,
    ) -> bool {
        let run = self.run.as_mut().expect("active run");
        if !matches!(
            run.session.slots().get(match_id),
            Some(Slot::BuySent | Slot::BuyUnknown)
        ) {
            return false;
        }
        let tracked_here = run
            .session
            .slots()
            .values()
            .any(|slot| matches!(slot, Slot::Open { contract_id: c } if *c == contract_id));
        if !self.claims.claim(&contract_id) {
            if !answered || tracked_here {
                tracing::error!(%match_id, %contract_id, "contract already belongs to another match; not tied twice");
                return false;
            }
            tracing::error!(%match_id, %contract_id, "Deriv answered this buy with a contract recovery had tied to an earlier match; tracking it here");
        }
        run.session.on_buy_accepted(match_id, contract_id.clone());
        self.claims.buy_resolved(match_id);
        tracing::info!(%match_id, %contract_id, "follower contract open");
        run.reconcile_queue.retain(|id| id != match_id);
        self.update(match_id, |record| {
            record.status = MatchStatus::Open;
            record.follower_contract_id = Some(contract_id);
            record.message = None;
            fill_details(record, &details);
        });
        self.subscribe_follower_contract(match_id);
        true
    }

    fn fail(&mut self, match_id: &str, reason: String) {
        let run = self.run.as_mut().expect("active run");
        if !run.session.on_buy_failed(match_id) {
            return;
        }
        tracing::warn!(%match_id, %reason, "follower buy failed");
        self.notice = Some(match run.session.stopping() {
            Some(stop) => format!(
                "Follower buy failed: {}. {}",
                reason.trim_end_matches('.'),
                finishing_notice(stop, run.session.slots().len())
            ),
            None => format!("Follower buy failed: {reason}"),
        });
        self.update(match_id, |record| {
            record.status = MatchStatus::BuyFailed;
            record.message = Some(reason);
        });
        let run = self.run.as_mut().expect("active run");
        if let Some(copy) = run.open.get(match_id) {
            run.last_failed = Some((copy.record.clone(), now_secs()));
        }
        self.finish(match_id);
    }

    /// Track an open follower contract to settlement. Sent again after every follower reconnect.
    fn subscribe_follower_contract(&mut self, match_id: &str) {
        let run = self.run.as_mut().expect("active run");
        let Some(Slot::Open { contract_id }) = run.session.slots().get(match_id) else {
            return;
        };
        let Some(copy) = run.open.get_mut(match_id) else {
            return;
        };
        if copy.subscribed {
            return;
        }
        copy.subscribed = true;
        let request = json!({"proposal_open_contract": 1, "contract_id": numeric(contract_id), "subscribe": 1});
        let inputs = self.inputs.clone();
        let retry_delay = self.config.retry_delay;
        let match_id = match_id.to_string();

        self.spawn_request(Role::Follower, request, move |result| match result {
            Ok(message) => Input::FollowerPoc(message["proposal_open_contract"].clone()),
            Err(DerivError::Disconnected) => Input::FollowerPoc(Value::Null), // resubscribed on reconnect
            Err(error) => {
                tracing::warn!(%error, "follower contract subscription failed; retrying");
                let inputs = inputs.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(retry_delay).await;
                    let _ = inputs.send(Input::ResubscribePoc(match_id));
                });
                Input::FollowerPoc(Value::Null)
            }
        });
    }

    fn on_follower_contract(&mut self, contract: &Value) {
        let run = self.run.as_mut().expect("active run");
        let Some(contract_id) = id(&contract["contract_id"]) else {
            return;
        };
        let Some(match_id) = run.session.slots().iter().find_map(|(match_id, slot)| {
            matches!(slot, Slot::Open { contract_id: c } if *c == contract_id)
                .then(|| match_id.clone())
        }) else {
            return;
        };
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
        let still_open = run.session.slots().len();
        if let Some(reason) = settlement.stopped {
            self.notice = Some(stop_notice(reason));
        } else if let Some(reason) = run.session.stopping() {
            self.notice = Some(finishing_notice(reason, still_open));
        }
        let details = contract.clone();
        self.update(&match_id, |record| {
            record.status = if settlement.win {
                MatchStatus::Won
            } else {
                MatchStatus::Lost
            };
            record.profit = Some(profit);
            fill_details(record, &details);
        });
        self.finish(&match_id);
    }

    fn queue_reconcile(&mut self, match_id: String) {
        let run = self.run.as_mut().expect("active run");
        if run.session.slots().get(&match_id) == Some(&Slot::BuyUnknown)
            && !run.reconcile_queue.contains(&match_id)
            && run.reconcile_in_flight.as_ref() != Some(&match_id)
        {
            run.reconcile_queue.push_back(match_id);
        }
    }

    /// Search for the contract the next queued unknown buy may have opened: open positions first,
    /// then closed ones. One search at a time.
    fn reconcile(&mut self) {
        let Engine {
            run,
            sink,
            limiter,
            inputs,
            claims,
            ..
        } = self;
        let run = run.as_mut().expect("active run");
        if !run.follower_connected || run.reconcile_in_flight.is_some() {
            return;
        }
        let (match_id, order, sent_at) = loop {
            let Some(match_id) = run.reconcile_queue.pop_front() else {
                return;
            };
            if run.session.slots().get(&match_id) == Some(&Slot::BuyUnknown)
                && let Some(copy) = run.open.get(&match_id)
            {
                break (match_id, copy.order.clone(), copy.sent_at);
            }
        };

        let mut taken = sink.known_contracts();
        taken.extend(claims.all());
        let follower = run.follower.clone();
        let limiter = limiter.clone();
        let inputs = inputs.clone();
        let since = sent_at.saturating_sub(RECONCILE_SLACK_SECS);
        run.reconcile_in_flight = Some(match_id.clone());

        tokio::spawn(async move {
            let wanted = BoughtContract::of_order(&order);
            let result = find_bought_contract(&follower, &limiter, &wanted, since, &taken).await;
            let _ = inputs.send(Input::Reconciled { match_id, result });
        });
    }

    /// A search found the contract, found nothing, or could not run. Nothing found is only final
    /// after every scheduled search; errors retry on the same schedule without ever failing the buy.
    fn on_reconciled(&mut self, match_id: String, result: Result<Option<String>, DerivError>) {
        let delays = self.config.reconcile_delays.clone();
        let run = self.run.as_mut().expect("active run");
        if run.reconcile_in_flight.as_ref() == Some(&match_id) {
            run.reconcile_in_flight = None;
        }
        if run.session.slots().get(&match_id) != Some(&Slot::BuyUnknown) {
            self.reconcile();
            return;
        }
        let claimed_meanwhile = matches!(&result, Ok(Some(c)) if self.claims.contains(c));
        let twin_waiting = run.twin_waiting(&match_id);
        let Some(copy) = run.open.get_mut(&match_id) else {
            self.reconcile();
            return;
        };

        match result {
            // Tied to another match while this search ran: search again now, skipping it. Not a
            // miss: the contract found may be one of many, and this one may well be open.
            Ok(Some(_)) if claimed_meanwhile => run.reconcile_queue.push_back(match_id),
            // A buy just like this one still waits for its answer, and the contract found may be
            // its own: look again once that answer is in.
            Ok(Some(_)) if twin_waiting => self.later(Input::Reconcile(match_id), delays[0]),
            // Claimed by recovery between the check above and now: search again too.
            Ok(Some(contract_id)) => {
                if !self.accept(&match_id, contract_id, &Value::Null, false) {
                    let run = self.run.as_mut().expect("active run");
                    run.reconcile_queue.push_back(match_id);
                }
            }
            Ok(None) => {
                copy.reconcile_misses += 1;
                match delays.get(copy.reconcile_misses) {
                    Some(&delay) => self.later(Input::Reconcile(match_id), delay),
                    None => self.fail(&match_id, NOTHING_FOUND.into()),
                }
            }
            Err(error) => {
                copy.reconcile_errors += 1;
                let delay = delays[copy.reconcile_errors.min(delays.len() - 1)];
                tracing::warn!(%match_id, %error, ?delay, "could not check the unconfirmed buy; retrying");
                self.later(Input::Reconcile(match_id), delay);
            }
        }
        self.reconcile();
    }

    /// Deriv confirmed a buy after it was declared failed. It cannot be tracked any more, so say so loudly.
    fn on_late_confirmation(&mut self, contract_id: String, symbol: Option<&str>) {
        let run = self.run.as_mut().expect("active run");
        // While any buy is unresolved, the contract may be its own.
        if run
            .session
            .slots()
            .values()
            .any(|slot| !matches!(slot, Slot::Open { .. }))
        {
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

    fn update(&mut self, match_id: &str, change: impl FnOnce(&mut MatchRecord)) {
        let run = self.run.as_mut().expect("active run");
        let Some(copy) = run.open.get_mut(match_id) else {
            return;
        };
        change(&mut copy.record);
        if let Err(error) = self.sink.record_match(&copy.record) {
            tracing::error!(%error, "could not record a match update");
        }
    }

    fn finish(&mut self, match_id: &str) {
        let run = self.run.as_mut().expect("active run");
        run.open.remove(match_id);
        run.reconcile_queue.retain(|id| id != match_id);
        self.claims.buy_resolved(match_id);
    }

    /// Stop the session because a connection is gone for good.
    fn halt(&mut self, reason: String) {
        tracing::error!(%reason, "stopping the session");
        self.notice = Some(reason);
        let Some(run) = self.run.as_mut() else {
            return;
        };
        run.session.abort(StopReason::ConnectionLost);
        let unfinished: Vec<String> = run.open.keys().cloned().collect();
        for match_id in unfinished {
            // No answer reaches a stopped session: recovery takes these over.
            self.claims.buy_resolved(&match_id);
            self.update(&match_id, |record| {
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
                state: SessionStateView::Idle,
                stop_reason: None,
                pattern: None,
                pattern_enabled: false,
                log: String::new(),
                progress: 0,
                stats: Stats::default(),
                open_count: 0,
                max_open: 0,
                started_at: None,
                notice: self.notice.clone(),
            };
        };

        let session = &run.session;
        let (state, stop_reason) = match session.state() {
            SessionState::Stopped(reason) => (SessionStateView::Stopped, Some(*reason)),
            _ if session.stopping().is_some() => (SessionStateView::Stopping, None),
            SessionState::Paused => (SessionStateView::Paused, None),
            SessionState::Armed => (SessionStateView::Armed, None),
        };

        EngineSnapshot {
            running: !session.is_stopped(),
            state,
            stop_reason,
            pattern: session.pattern().map(ToString::to_string),
            pattern_enabled: session.pattern().is_some(),
            log: session.log().to_string(),
            progress: session
                .pattern()
                .map_or(0, |pattern| pattern.progress(session.log()) as u32),
            stats: session.stats().clone(),
            open_count: session.slots().len() as u32,
            max_open: session.max_open() as u32,
            started_at: Some(run.started_at),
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
    clock: &Clock,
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
    let sent_at = clock();
    let unknown = |error| BuyResult::Unknown { error, sent_at };
    match follower
        .request(json!({"buy": proposal_id, "price": order.stake}))
        .await
    {
        Ok(response) => match id(&response["buy"]["contract_id"]) {
            Some(contract_id) => BuyResult::Accepted {
                contract_id,
                details: response["buy"].clone(),
            },
            None => unknown(DerivError::Api {
                code: "UnexpectedResponse".into(),
                message: "Deriv confirmed the buy without a contract ID.".into(),
            }),
        },
        Err(error @ (DerivError::Disconnected | DerivError::Timeout)) => unknown(error),
        Err(error) => BuyResult::Failed(error),
    }
}

/// A JSON value's type name; never the value.
fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "absent",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Fill payout and longcode from a buy response or a contract update, keeping what is already known.
fn fill_details(record: &mut MatchRecord, source: &Value) {
    if record.payout.is_none() {
        record.payout = number(&source["payout"]);
    }
    if record.longcode.is_none() {
        record.longcode = source["longcode"]
            .as_str()
            .filter(|text| !text.is_empty())
            .map(str::to_string);
    }
}

/// What a buy would have opened on the follower account.
#[derive(Debug, Clone)]
pub struct BoughtContract {
    pub symbol: String,
    pub contract_type: String,
    pub stake: f64,
}

impl BoughtContract {
    fn of_order(order: &MatchOrder) -> Self {
        Self {
            symbol: order.contract.symbol.clone(),
            contract_type: order.contract.contract_type.clone(),
            stake: order.stake,
        }
    }

    pub(crate) fn same_as(&self, other: &BoughtContract) -> bool {
        self.symbol == other.symbol
            && self.contract_type == other.contract_type
            && (self.stake - other.stake).abs() < 0.01
    }

    pub fn of_record(record: &MatchRecord) -> Self {
        Self {
            symbol: record.symbol.clone(),
            contract_type: record.contract_type.clone(),
            stake: record.stake,
        }
    }
}

/// Search the follower's open positions, then its recently closed ones, for the contract a buy
/// opened. Contracts in `taken` already belong to another match.
pub async fn find_bought_contract(
    follower: &ClientHandle,
    limiter: &RateLimiter,
    wanted: &BoughtContract,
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

fn skip_notice(reason: &SkipReason, open: usize) -> Option<String> {
    match reason {
        SkipReason::AtCapacity => Some(format!(
            "Skipped: {open} {} already open.",
            if open == 1 { "copy" } else { "copies" }
        )),
        SkipReason::Filtered => Some(
            "Pattern matched, but the master's trade is outside your symbol or trade-type filter."
                .into(),
        ),
        SkipReason::StopLossBudgetSpent => Some(
            "Pattern matched, but the stop-loss budget left is below the minimum stake.".into(),
        ),
        SkipReason::LimitReserved => {
            Some("Skipped: the open copies could already reach the trade or loss limit.".into())
        }
        SkipReason::NotArmed | SkipReason::NoMatch => None,
    }
}

/// What ended (or is ending) the session; `None` for a stop the user asked for.
fn reason_text(reason: StopReason) -> Option<&'static str> {
    match reason {
        StopReason::User => None,
        StopReason::MaxWins => Some("win limit reached"),
        StopReason::MaxLosses => Some("loss limit reached"),
        StopReason::MaxTrades => Some("trade limit reached"),
        StopReason::TakeProfit => Some("take profit reached"),
        StopReason::StopLoss => Some("stop loss reached"),
        StopReason::MaxMartingale => Some("the last martingale level lost"),
        StopReason::ConnectionLost => Some("a Deriv connection was lost for good"),
    }
}

fn stop_notice(reason: StopReason) -> String {
    match reason_text(reason) {
        Some(text) => format!("Stopped: {text}."),
        None => "Stopped.".into(),
    }
}

fn finishing_notice(reason: StopReason, open: usize) -> String {
    let trades = if open == 1 { "trade" } else { "trades" };
    match reason_text(reason) {
        Some(text) => format!("Stopping: {text}; finishing {open} open {trades}."),
        None => format!("Stopping: finishing {open} open {trades}."),
    }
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
