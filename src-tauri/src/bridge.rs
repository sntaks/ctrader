//! Engine output to the UI and the history database.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tauri::AppHandle;
use tauri_specta::Event;

use crate::engine::outcomes::Outcome;
use crate::engine::runner::{EngineSink, EngineSnapshot, MatchRecord, SessionStart};
use crate::engine::session::StopReason;
use crate::events::{EngineChanged, MatchChanged, SessionStopped};
use crate::recovery::now_millis;
use crate::store::db::History;

/// How the window may close while a session runs.
#[derive(Default)]
pub struct QuitFlags {
    /// The user chose to close now: let the window go.
    pub allow_close: AtomicBool,
    /// The user chose to stop and close once nothing is left to track.
    pub quit_when_idle: AtomicBool,
}

pub struct TauriSink {
    pub app: AppHandle,
    pub history: History,
    pub quit: Arc<QuitFlags>,
    /// The session being recorded. Kept after it ends, so a late update still finds its session.
    pub session_id: Option<i64>,
    /// Set when the session ends; announced with the final snapshot, which carries the final stats.
    pub stopped: Option<StopReason>,
}

impl EngineSink for TauriSink {
    fn snapshot(&mut self, snapshot: &EngineSnapshot) {
        let _ = EngineChanged(snapshot.clone()).emit(&self.app);
        if !snapshot.running
            && let Some(reason) = self.stopped.take()
            && reason != StopReason::User
        {
            let _ = SessionStopped {
                reason,
                stats: snapshot.stats.clone(),
            }
            .emit(&self.app);
        }
        if !snapshot.running && self.quit.quit_when_idle.load(Ordering::SeqCst) {
            tracing::info!("session finished; closing as asked");
            self.app.exit(0);
        }
    }

    fn session_started(&mut self, start: &SessionStart) -> Result<(), String> {
        let id = self
            .history
            .start_session(start, now_millis())
            .map_err(|e| format!("could not save the session: {e}"))?;
        self.session_id = Some(id);
        Ok(())
    }

    fn session_ended(&mut self, reason: StopReason) {
        self.stopped = Some(reason);
        if let Some(id) = self.session_id
            && let Err(error) = self.history.end_session(id, reason, now_millis())
        {
            tracing::error!(%error, "could not record the end of the session");
        }
    }

    fn master_outcome(&mut self, outcome: &Outcome) {
        if let Some(id) = self.session_id
            && let Err(error) = self.history.record_outcome(id, outcome, now_millis())
        {
            tracing::warn!(%error, "could not record a master result");
        }
    }

    fn record_match(&mut self, record: &MatchRecord) -> Result<(), String> {
        let session_id = self.session_id.ok_or("no session is being recorded")?;
        self.history
            .upsert_match(session_id, record, now_millis())
            .map_err(|e| e.to_string())?;
        let _ = MatchChanged(record.clone()).emit(&self.app);
        Ok(())
    }

    fn known_contracts(&mut self) -> HashSet<String> {
        self.history
            .known_follower_contracts()
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "could not read the follower contracts already tied to matches");
                HashSet::new()
            })
    }
}
