//! Engine output to the UI. Matches are also kept in memory until M6 stores them in SQLite.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tauri::AppHandle;
use tauri_specta::Event;

use crate::engine::runner::{EngineSink, EngineSnapshot, MatchRecord};
use crate::events::{EngineChanged, MatchChanged};

#[derive(Clone, Default)]
pub struct MatchHistory(Arc<Mutex<Vec<MatchRecord>>>);

impl MatchHistory {
    /// Newest first.
    pub fn list(&self) -> Vec<MatchRecord> {
        self.0.lock().unwrap().iter().rev().cloned().collect()
    }

    fn upsert(&self, record: &MatchRecord) {
        let mut records = self.0.lock().unwrap();
        match records.iter_mut().find(|r| r.match_id == record.match_id) {
            Some(existing) => *existing = record.clone(),
            None => records.push(record.clone()),
        }
    }
}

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
    pub history: MatchHistory,
    pub quit: Arc<QuitFlags>,
}

impl EngineSink for TauriSink {
    fn snapshot(&mut self, snapshot: &EngineSnapshot) {
        let _ = EngineChanged(snapshot.clone()).emit(&self.app);
        if !snapshot.running && self.quit.quit_when_idle.load(Ordering::SeqCst) {
            tracing::info!("session finished; closing as asked");
            self.app.exit(0);
        }
    }

    fn record_match(&mut self, record: &MatchRecord) -> Result<(), String> {
        self.history.upsert(record);
        let _ = MatchChanged(record.clone()).emit(&self.app);
        Ok(())
    }
}
