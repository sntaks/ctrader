//! One long-lived WebSocket per Deriv account.
//!
//! The task gets a fresh OTP URL on every (re)connect, re-sends the persistent subscriptions,
//! pairs responses with requests by `req_id`, pings to catch silent drops, and backs off between
//! attempts. Requests are never queued across a reconnect: a request in flight when the socket
//! drops fails with [`DerivError::Disconnected`], so a buy is never sent late or twice by this layer.

use std::collections::HashMap;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep, sleep_until, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use super::messages::{req_id, ws_error};
use super::{DerivError, RestClient};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type Reply = oneshot::Sender<Result<Value, DerivError>>;

#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub ping_interval: Duration,
    pub pong_timeout: Duration,
    pub request_timeout: Duration,
    pub backoff_base: Duration,
    pub backoff_max: Duration,
    /// A session that lasted this long resets the backoff.
    pub healthy_after: Duration,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            ping_interval: Duration::from_secs(30),
            pong_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(15),
            backoff_base: Duration::from_secs(1),
            backoff_max: Duration::from_secs(60),
            healthy_after: Duration::from_secs(60),
        }
    }
}

impl ClientConfig {
    /// Upper bound of the delay before attempt `n` (1-based); the actual delay is jittered between half and all of it.
    pub fn backoff(&self, attempt: u32) -> Duration {
        let factor = 2u32.saturating_pow(attempt.saturating_sub(1).min(16));
        self.backoff_base
            .saturating_mul(factor)
            .min(self.backoff_max)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClientEvent {
    Connecting {
        attempt: u32,
    },
    Connected {
        is_demo: Option<bool>,
    },
    Disconnected {
        reason: String,
        retry_in: Duration,
    },
    /// A message nobody awaited: subscription updates and their first responses.
    Message(Value),
    /// Retrying cannot help (e.g. the token was rejected). The task has stopped.
    Fatal(DerivError),
}

enum Command {
    Request { message: Value, reply: Reply },
    Subscribe { message: Value },
    Shutdown,
}

#[derive(Clone)]
pub struct ClientHandle {
    commands: mpsc::Sender<Command>,
    request_timeout: Duration,
    account_id: String,
}

impl ClientHandle {
    /// The Deriv account this connection trades on.
    pub fn account_id(&self) -> &str {
        &self.account_id
    }

    pub fn spawn(
        rest: RestClient,
        token: String,
        account_id: String,
        config: ClientConfig,
    ) -> (Self, mpsc::Receiver<ClientEvent>) {
        let (commands, command_rx) = mpsc::channel(64);
        let (event_tx, events) = mpsc::channel(256);
        let handle = Self {
            commands,
            request_timeout: config.request_timeout,
            account_id: account_id.clone(),
        };

        tokio::spawn(
            Task {
                rest,
                token,
                account_id,
                config,
                commands: command_rx,
                events: event_tx,
                subscriptions: Vec::new(),
                next_req_id: 1,
            }
            .run(),
        );

        (handle, events)
    }

    /// Send one request and wait for its response. A Deriv `error` comes back as `Err`.
    ///
    /// [`DerivError::Disconnected`] and [`DerivError::Timeout`] both mean the outcome is unknown:
    /// Deriv may have acted on the request. A response that arrives after a timeout is still
    /// delivered, as a [`ClientEvent::Message`].
    pub async fn request(&self, message: Value) -> Result<Value, DerivError> {
        let (reply, response) = oneshot::channel();
        self.commands
            .send(Command::Request { message, reply })
            .await
            .map_err(|_| DerivError::Disconnected)?;

        match timeout(self.request_timeout, response).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(DerivError::Disconnected),
            Err(_) => Err(DerivError::Timeout),
        }
    }

    /// A subscription that lives for the whole client: sent now and again after every reconnect.
    /// Its updates arrive as [`ClientEvent::Message`].
    pub async fn subscribe(&self, message: Value) {
        let _ = self.commands.send(Command::Subscribe { message }).await;
    }

    pub async fn shutdown(&self) {
        let _ = self.commands.send(Command::Shutdown).await;
    }
}

enum SessionEnd {
    Shutdown,
    Lost(String),
}

struct Task {
    rest: RestClient,
    token: String,
    account_id: String,
    config: ClientConfig,
    commands: mpsc::Receiver<Command>,
    events: mpsc::Sender<ClientEvent>,
    subscriptions: Vec<Value>,
    next_req_id: u64,
}

impl Task {
    async fn run(mut self) {
        let mut attempt = 1;

        loop {
            self.emit(ClientEvent::Connecting { attempt }).await;

            let (reason, retry_after) = match self.connect().await {
                Ok((socket, is_demo)) => {
                    tracing::info!(account = %self.account_id, ?is_demo, "Deriv socket connected");
                    self.emit(ClientEvent::Connected { is_demo }).await;
                    let started = Instant::now();

                    match self.session(socket).await {
                        SessionEnd::Shutdown => return,
                        SessionEnd::Lost(reason) => {
                            if started.elapsed() >= self.config.healthy_after {
                                attempt = 1;
                            }
                            (reason, None)
                        }
                    }
                }
                Err(error) if !error.is_retryable() => {
                    tracing::warn!(account = %self.account_id, code = error.code(), "Deriv connection stopped");
                    self.emit(ClientEvent::Fatal(error)).await;
                    return;
                }
                Err(error) => {
                    let retry_after = match &error {
                        DerivError::RateLimited { retry_after } => *retry_after,
                        _ => None,
                    };
                    (error.to_string(), retry_after)
                }
            };

            let retry_in = retry_after.unwrap_or_else(|| jitter(self.config.backoff(attempt)));
            tracing::warn!(account = %self.account_id, %reason, ?retry_in, "Deriv socket down");
            self.emit(ClientEvent::Disconnected { reason, retry_in })
                .await;

            if self.wait_offline(retry_in).await {
                return;
            }
            attempt = attempt.saturating_add(1);
        }
    }

    async fn connect(&self) -> Result<(Socket, Option<bool>), DerivError> {
        let url = self.rest.otp_url(&self.token, &self.account_id).await?;
        let is_demo = if url.contains("/ws/demo") {
            Some(true)
        } else if url.contains("/ws/real") {
            Some(false)
        } else {
            None
        };

        let (socket, _) = timeout(self.config.request_timeout, connect_async(url.as_str()))
            .await
            .map_err(|_| DerivError::Timeout)?
            .map_err(|e| DerivError::Network(e.to_string().replace(&url, "<otp url>")))?;

        Ok((socket, is_demo))
    }

    /// Sleep before the next attempt while still answering commands. True when asked to shut down.
    async fn wait_offline(&mut self, delay: Duration) -> bool {
        let deadline = sleep(delay);
        tokio::pin!(deadline);

        loop {
            tokio::select! {
                _ = &mut deadline => return false,
                command = self.commands.recv() => match command {
                    None | Some(Command::Shutdown) => return true,
                    Some(Command::Request { reply, .. }) => {
                        let _ = reply.send(Err(DerivError::Disconnected));
                    }
                    Some(Command::Subscribe { message }) => self.subscriptions.push(message),
                },
            }
        }
    }

    async fn session(&mut self, mut socket: Socket) -> SessionEnd {
        let mut pending: HashMap<u64, Reply> = HashMap::new();
        let mut awaiting_pong: Option<(u64, Instant)> = None;
        let mut ticker = interval_at(
            Instant::now() + self.config.ping_interval,
            self.config.ping_interval,
        );
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

        for subscription in self.subscriptions.clone() {
            let id = self.take_req_id();
            if let Err(reason) = send(&mut socket, with_req_id(subscription, id)).await {
                return SessionEnd::Lost(reason);
            }
        }

        let end = loop {
            let pong_deadline = awaiting_pong
                .map(|(_, sent_at)| sent_at + self.config.pong_timeout)
                .unwrap_or_else(Instant::now);

            tokio::select! {
                frame = socket.next() => match frame {
                    Some(Ok(Message::Text(text))) => {
                        let Ok(message) = serde_json::from_str::<Value>(&text) else { continue };
                        let id = req_id(&message);

                        if id.is_some() && id == awaiting_pong.map(|(ping_id, _)| ping_id) {
                            awaiting_pong = None;
                        } else if let Some(reply) = id.and_then(|id| pending.remove(&id)) {
                            let result = match ws_error(&message) {
                                Some(error) => Err(error),
                                None => Ok(message.clone()),
                            };
                            if reply.send(result).is_err() {
                                // The caller gave up waiting; the answer still matters (e.g. a late buy).
                                self.emit(ClientEvent::Message(message)).await;
                            }
                        } else {
                            self.emit(ClientEvent::Message(message)).await;
                        }
                    }
                    Some(Ok(Message::Close(frame))) => {
                        break SessionEnd::Lost(format!("closed by Deriv{}", frame.map(|f| format!(": {}", f.reason)).unwrap_or_default()));
                    }
                    Some(Ok(_)) => {}
                    Some(Err(error)) => break SessionEnd::Lost(error.to_string()),
                    None => break SessionEnd::Lost("connection closed".into()),
                },
                command = self.commands.recv() => match command {
                    None | Some(Command::Shutdown) => {
                        let _ = socket.close(None).await;
                        break SessionEnd::Shutdown;
                    }
                    Some(Command::Request { message, reply }) => {
                        let id = self.take_req_id();
                        if let Err(reason) = send(&mut socket, with_req_id(message, id)).await {
                            let _ = reply.send(Err(DerivError::Disconnected));
                            break SessionEnd::Lost(reason);
                        }
                        pending.insert(id, reply);
                    }
                    Some(Command::Subscribe { message }) => {
                        self.subscriptions.push(message.clone());
                        let id = self.take_req_id();
                        if let Err(reason) = send(&mut socket, with_req_id(message, id)).await {
                            break SessionEnd::Lost(reason);
                        }
                    }
                },
                _ = sleep_until(pong_deadline), if awaiting_pong.is_some() => {
                    break SessionEnd::Lost("Deriv stopped answering pings".into());
                }
                _ = ticker.tick() => {
                    pending.retain(|_, reply| !reply.is_closed());

                    if awaiting_pong.is_some() {
                        continue;
                    }

                    let id = self.take_req_id();
                    if let Err(reason) = send(&mut socket, json!({"ping": 1, "req_id": id})).await {
                        break SessionEnd::Lost(reason);
                    }
                    awaiting_pong = Some((id, Instant::now()));
                }
            }
        };

        for (_, reply) in pending {
            let _ = reply.send(Err(DerivError::Disconnected));
        }

        end
    }

    fn take_req_id(&mut self) -> u64 {
        let id = self.next_req_id;
        self.next_req_id += 1;
        id
    }

    async fn emit(&self, event: ClientEvent) {
        let _ = self.events.send(event).await;
    }
}

fn with_req_id(mut message: Value, id: u64) -> Value {
    if let Some(object) = message.as_object_mut() {
        object.insert("req_id".into(), json!(id));
    }
    message
}

async fn send(socket: &mut Socket, message: Value) -> Result<(), String> {
    socket
        .send(Message::text(message.to_string()))
        .await
        .map_err(|e| e.to_string())
}

fn jitter(max: Duration) -> Duration {
    let half = max / 2;
    half + Duration::from_secs_f64(half.as_secs_f64() * rand::random::<f64>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_up_to_the_cap() {
        let config = ClientConfig::default();
        assert_eq!(config.backoff(1), Duration::from_secs(1));
        assert_eq!(config.backoff(2), Duration::from_secs(2));
        assert_eq!(config.backoff(4), Duration::from_secs(8));
        assert_eq!(config.backoff(30), Duration::from_secs(60));
    }

    #[test]
    fn jitter_stays_between_half_and_full() {
        for _ in 0..100 {
            let delay = jitter(Duration::from_secs(10));
            assert!(delay >= Duration::from_secs(5) && delay <= Duration::from_secs(10));
        }
    }
}
