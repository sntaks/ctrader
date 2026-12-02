//! Engine output to the UI. Matches are also kept in memory until M6 stores them in SQLite.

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

pub struct TauriSink {
    pub app: AppHandle,
    pub history: MatchHistory,
}

impl EngineSink for TauriSink {
    fn snapshot(&mut self, snapshot: &EngineSnapshot) {
        let _ = EngineChanged(snapshot.clone()).emit(&self.app);
    }

    fn record_match(&mut self, record: &MatchRecord) -> Result<(), String> {
        self.history.upsert(record);
        let _ = MatchChanged(record.clone()).emit(&self.app);
        Ok(())
    }
}
