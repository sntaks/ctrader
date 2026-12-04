//! Session history in SQLite: sessions, the master results each one saw, and every copied trade.
//! A match is written (and synced to disk) before its buy is sent.

use std::collections::HashSet;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use specta::Type;

use crate::engine::outcomes::Outcome;
use crate::engine::runner::{MatchRecord, MatchStatus, SessionStart};
use crate::engine::session::StopReason;

/// What a session that never recorded its end is closed with on the next launch.
pub const APP_CLOSED: &str = "appClosed";

const MIGRATIONS: &[&str] = &[
    // v1
    "CREATE TABLE sessions (
        id INTEGER PRIMARY KEY,
        started_at INTEGER NOT NULL,
        ended_at INTEGER,
        stop_reason TEXT,
        pattern TEXT NOT NULL,
        master_account TEXT NOT NULL,
        follower_account TEXT NOT NULL,
        currency TEXT NOT NULL,
        settings_json TEXT NOT NULL
    );
    CREATE TABLE master_outcomes (
        id INTEGER PRIMARY KEY,
        session_id INTEGER NOT NULL REFERENCES sessions(id),
        contract_id TEXT NOT NULL,
        win INTEGER NOT NULL,
        recorded_at INTEGER NOT NULL,
        UNIQUE (session_id, contract_id)
    );
    CREATE TABLE match_events (
        id INTEGER PRIMARY KEY,
        match_id TEXT NOT NULL UNIQUE,
        session_id INTEGER NOT NULL REFERENCES sessions(id),
        matched_at INTEGER NOT NULL,
        master_contract_id TEXT NOT NULL,
        follower_contract_id TEXT UNIQUE,
        symbol TEXT NOT NULL,
        contract_type TEXT NOT NULL,
        log_snapshot TEXT NOT NULL,
        pattern TEXT NOT NULL,
        stake REAL NOT NULL,
        status TEXT NOT NULL,
        profit REAL,
        message TEXT,
        updated_at INTEGER NOT NULL
    );
    CREATE INDEX match_events_matched_at ON match_events(matched_at);",
    // v2
    "ALTER TABLE match_events ADD COLUMN payout REAL;
    ALTER TABLE match_events ADD COLUMN duration INTEGER;
    ALTER TABLE match_events ADD COLUMN duration_unit TEXT;
    ALTER TABLE match_events ADD COLUMN barrier TEXT;
    ALTER TABLE match_events ADD COLUMN longcode TEXT;",
];

/// Read from `match_events m`.
const MATCH_COLUMNS: &str = "m.match_id, m.matched_at, m.master_contract_id, m.symbol, m.contract_type, \
     m.log_snapshot, m.pattern, m.stake, m.status, m.follower_contract_id, m.profit, m.message, \
     m.payout, m.duration, m.duration_unit, m.barrier, m.longcode";

/// Unfinished statuses: the trade may still be open on Deriv.
const UNSETTLED: &str = "('buySent', 'buyUnknown', 'open')";

const DAY_MS: i64 = 86_400_000;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PeriodStats {
    pub trades: u32,
    pub wins: u32,
    pub losses: u32,
    pub profit: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SessionRow {
    /// A number, not `i64`: specta refuses BigInt types.
    pub id: f64,
    pub started_at: f64,
    pub ended_at: Option<f64>,
    pub stop_reason: Option<String>,
    pub trades: u32,
    pub profit: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DashboardSummary {
    /// The currency of the account's latest session; `None` before its first session.
    pub currency: Option<String>,
    pub today: PeriodStats,
    pub all_time: PeriodStats,
    pub recent_sessions: Vec<SessionRow>,
}

#[derive(Clone)]
pub struct History(Arc<Mutex<Connection>>);

impl History {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let conn = Connection::open(path)?;
        // FULL: the row written before a buy must survive a power cut.
        conn.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;",
        )?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> rusqlite::Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        Self::init(conn)
    }

    fn init(mut conn: Connection) -> rusqlite::Result<Self> {
        migrate(&mut conn)?;
        Ok(Self(Arc::new(Mutex::new(conn))))
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Sessions left open by a crash or a forced close. Call once at launch, before any session starts.
    pub fn close_unfinished_sessions(&self, now_ms: i64) -> rusqlite::Result<usize> {
        self.conn().execute(
            "UPDATE sessions SET ended_at = ?1, stop_reason = ?2 WHERE ended_at IS NULL",
            params![now_ms, APP_CLOSED],
        )
    }

    pub fn start_session(&self, start: &SessionStart, now_ms: i64) -> rusqlite::Result<i64> {
        let settings = serde_json::to_string(&start.settings).unwrap_or_default();
        let conn = self.conn();
        conn.execute(
            "INSERT INTO sessions (started_at, pattern, master_account, follower_account, currency, settings_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                now_ms,
                start.settings.pattern,
                start.master_account,
                start.follower_account,
                start.currency,
                settings
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn end_session(
        &self,
        session_id: i64,
        reason: StopReason,
        now_ms: i64,
    ) -> rusqlite::Result<()> {
        self.conn().execute(
            "UPDATE sessions SET ended_at = ?1, stop_reason = ?2 WHERE id = ?3",
            params![now_ms, enum_text(&reason), session_id],
        )?;
        Ok(())
    }

    /// One follower account's won and lost copies, so demo and real money never mix. "Today" is
    /// the GMT day containing `now_ms`.
    pub fn summary(
        &self,
        follower_account: &str,
        now_ms: i64,
        recent: usize,
    ) -> rusqlite::Result<DashboardSummary> {
        let conn = self.conn();
        let day_start = now_ms.div_euclid(DAY_MS) * DAY_MS;
        let period = |since: i64| -> rusqlite::Result<PeriodStats> {
            conn.query_row(
                "SELECT COUNT(*), COALESCE(SUM(m.status = 'won'), 0), COALESCE(SUM(m.status = 'lost'), 0),
                        COALESCE(SUM(m.profit), 0.0)
                 FROM match_events m JOIN sessions s ON s.id = m.session_id
                 WHERE s.follower_account = ?2 AND m.status IN ('won', 'lost') AND m.matched_at >= ?1",
                params![since, follower_account],
                |row| {
                    Ok(PeriodStats {
                        trades: row.get(0)?,
                        wins: row.get(1)?,
                        losses: row.get(2)?,
                        profit: row.get(3)?,
                    })
                },
            )
        };
        let mut statement = conn.prepare(
            "SELECT s.id, s.started_at, s.ended_at, s.stop_reason,
                    COUNT(m.id), COALESCE(SUM(m.profit), 0.0)
             FROM sessions s
             LEFT JOIN match_events m ON m.session_id = s.id AND m.status IN ('won', 'lost')
             WHERE s.follower_account = ?2
             GROUP BY s.id ORDER BY s.started_at DESC, s.id DESC LIMIT ?1",
        )?;
        let recent_sessions = statement
            .query_map(params![recent as i64, follower_account], |row| {
                Ok(SessionRow {
                    id: row.get::<_, i64>(0)? as f64,
                    started_at: row.get::<_, i64>(1)? as f64,
                    ended_at: row.get::<_, Option<i64>>(2)?.map(|v| v as f64),
                    stop_reason: row.get(3)?,
                    trades: row.get(4)?,
                    profit: row.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let currency = conn
            .query_row(
                "SELECT currency FROM sessions WHERE follower_account = ?1
                 ORDER BY started_at DESC, id DESC LIMIT 1",
                [follower_account],
                |row| row.get(0),
            )
            .optional()?;
        Ok(DashboardSummary {
            currency,
            today: period(day_start)?,
            all_time: period(i64::MIN)?,
            recent_sessions,
        })
    }

    pub fn record_outcome(
        &self,
        session_id: i64,
        outcome: &Outcome,
        now_ms: i64,
    ) -> rusqlite::Result<()> {
        self.conn().execute(
            "INSERT OR IGNORE INTO master_outcomes (session_id, contract_id, win, recorded_at) VALUES (?1, ?2, ?3, ?4)",
            params![session_id, outcome.contract_id, outcome.win, now_ms],
        )?;
        Ok(())
    }

    /// Insert a new match or update the one with the same `match_id`. The session is kept from the insert.
    pub fn upsert_match(
        &self,
        session_id: i64,
        record: &MatchRecord,
        now_ms: i64,
    ) -> rusqlite::Result<()> {
        self.conn().execute(
            "INSERT INTO match_events (match_id, session_id, matched_at, master_contract_id, symbol, contract_type,
                 log_snapshot, pattern, stake, status, follower_contract_id, profit, message, updated_at,
                 payout, duration, duration_unit, barrier, longcode)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
             ON CONFLICT (match_id) DO UPDATE SET
                 status = excluded.status,
                 follower_contract_id = excluded.follower_contract_id,
                 profit = excluded.profit,
                 message = excluded.message,
                 updated_at = excluded.updated_at,
                 payout = excluded.payout,
                 duration = excluded.duration,
                 duration_unit = excluded.duration_unit,
                 barrier = excluded.barrier,
                 longcode = excluded.longcode",
            params![
                record.match_id,
                session_id,
                record.matched_at as i64,
                record.master_contract_id,
                record.symbol,
                record.contract_type,
                record.log_snapshot,
                record.pattern,
                record.stake,
                enum_text(&record.status),
                record.follower_contract_id,
                record.profit,
                record.message,
                now_ms,
                record.payout,
                record.duration,
                record.duration_unit,
                record.barrier,
                record.longcode
            ],
        )?;
        Ok(())
    }

    /// Update a match found again after a restart. Never inserts.
    pub fn update_match(&self, record: &MatchRecord, now_ms: i64) -> rusqlite::Result<()> {
        self.conn().execute(
            "UPDATE match_events SET status = ?1, follower_contract_id = ?2, profit = ?3, message = ?4, updated_at = ?5,
                 payout = ?7, duration = ?8, duration_unit = ?9, barrier = ?10, longcode = ?11
             WHERE match_id = ?6",
            params![
                enum_text(&record.status),
                record.follower_contract_id,
                record.profit,
                record.message,
                now_ms,
                record.match_id,
                record.payout,
                record.duration,
                record.duration_unit,
                record.barrier,
                record.longcode
            ],
        )?;
        Ok(())
    }

    /// Newest first.
    pub fn recent_matches(&self, limit: u32) -> rusqlite::Result<Vec<MatchRecord>> {
        let conn = self.conn();
        let mut statement = conn.prepare(&format!(
            "SELECT {MATCH_COLUMNS} FROM match_events m ORDER BY m.matched_at DESC, m.id DESC LIMIT ?1"
        ))?;
        statement.query_map([limit], match_record)?.collect()
    }

    pub fn find_match(&self, match_id: &str) -> rusqlite::Result<Option<MatchRecord>> {
        let conn = self.conn();
        conn.query_row(
            &format!("SELECT {MATCH_COLUMNS} FROM match_events m WHERE m.match_id = ?1"),
            [match_id],
            match_record,
        )
        .optional()
    }

    /// Matches of finished sessions on this follower account that may still be open on Deriv, oldest first.
    pub fn unsettled_matches(&self, follower_account: &str) -> rusqlite::Result<Vec<MatchRecord>> {
        let conn = self.conn();
        let mut statement = conn.prepare(&format!(
            "SELECT {MATCH_COLUMNS} FROM match_events m JOIN sessions s ON s.id = m.session_id
             WHERE s.follower_account = ?1 AND s.ended_at IS NOT NULL AND m.status IN {UNSETTLED}
             ORDER BY m.matched_at, m.id"
        ))?;
        statement
            .query_map([follower_account], match_record)?
            .collect()
    }

    /// Follower contracts already tied to a match: a search must not hand one out twice.
    pub fn known_follower_contracts(&self) -> rusqlite::Result<HashSet<String>> {
        let conn = self.conn();
        let mut statement = conn.prepare(
            "SELECT follower_contract_id FROM match_events WHERE follower_contract_id IS NOT NULL",
        )?;
        statement.query_map([], |row| row.get(0))?.collect()
    }

    /// Every match, oldest first, as CSV. Returns the number of rows written. The rows are read
    /// first, so a slow destination never holds up the engine's writes.
    pub fn export_csv(&self, out: &mut impl Write) -> Result<usize, String> {
        let rows = self.export_rows().map_err(|e| e.to_string())?;
        let header = [
            "matched_at_utc",
            "session",
            "follower_account",
            "symbol",
            "contract_type",
            "pattern",
            "master_log",
            "stake",
            "status",
            "profit",
            "follower_contract_id",
            "master_contract_id",
            "message",
        ];
        writeln!(out, "{}", header.join(",")).map_err(|e| e.to_string())?;
        for row in &rows {
            writeln!(out, "{}", row.join(",")).map_err(|e| e.to_string())?;
        }
        Ok(rows.len())
    }

    /// CSV fields per match: numbers (session, stake, profit) as they are, text quoted and defused.
    fn export_rows(&self) -> rusqlite::Result<Vec<Vec<String>>> {
        let conn = self.conn();
        let mut statement = conn.prepare(
            "SELECT strftime('%Y-%m-%dT%H:%M:%SZ', m.matched_at / 1000, 'unixepoch'), m.session_id,
                 s.follower_account, m.symbol, m.contract_type, m.pattern, m.log_snapshot, m.stake,
                 m.status, m.profit, m.follower_contract_id, m.master_contract_id, m.message
             FROM match_events m JOIN sessions s ON s.id = m.session_id
             ORDER BY m.matched_at, m.id",
        )?;
        statement
            .query_map([], |row| {
                let text = |i: usize| -> rusqlite::Result<String> {
                    Ok(csv_text(
                        &row.get::<_, Option<String>>(i)?.unwrap_or_default(),
                    ))
                };
                Ok(vec![
                    text(0)?,
                    row.get::<_, i64>(1)?.to_string(),
                    text(2)?,
                    text(3)?,
                    text(4)?,
                    text(5)?,
                    text(6)?,
                    format!("{:.2}", row.get::<_, f64>(7)?),
                    text(8)?,
                    row.get::<_, Option<f64>>(9)?
                        .map(|v| format!("{v:.2}"))
                        .unwrap_or_default(),
                    text(10)?,
                    text(11)?,
                    text(12)?,
                ])
            })?
            .collect()
    }
}

fn migrate(conn: &mut Connection) -> rusqlite::Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", index as i64 + 1)?;
        tx.commit()?;
    }
    Ok(())
}

fn match_record(row: &Row) -> rusqlite::Result<MatchRecord> {
    let status: String = row.get(8)?;
    Ok(MatchRecord {
        match_id: row.get(0)?,
        matched_at: row.get::<_, i64>(1)? as f64,
        master_contract_id: row.get(2)?,
        symbol: row.get(3)?,
        contract_type: row.get(4)?,
        log_snapshot: row.get(5)?,
        pattern: row.get(6)?,
        stake: row.get(7)?,
        status: serde_json::from_value(serde_json::Value::String(status))
            .unwrap_or(MatchStatus::BuyUnknown),
        follower_contract_id: row.get(9)?,
        profit: row.get(10)?,
        message: row.get(11)?,
        payout: row.get(12)?,
        duration: row.get(13)?,
        duration_unit: row.get(14)?,
        barrier: row.get(15)?,
        longcode: row.get(16)?,
    })
}

/// A unit enum's serde name (`buySent`, `stopLoss`, …).
fn enum_text(value: &impl serde::Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(text)) => text,
        _ => String::new(),
    }
}

/// Quote a CSV text field, and stop spreadsheets from reading it as a formula.
fn csv_text(field: &str) -> String {
    let field = if field.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{field}")
    } else {
        field.to_string()
    };
    if field.contains([',', '"', '\n', '\r']) || field != field.trim() {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::session::SessionSettings;

    fn start(follower: &str) -> SessionStart {
        SessionStart {
            settings: SessionSettings {
                pattern: "10".into(),
                ..SessionSettings::default()
            },
            master_account: "DOT1".into(),
            follower_account: follower.into(),
            currency: "USD".into(),
        }
    }

    fn record(match_id: &str, status: MatchStatus) -> MatchRecord {
        MatchRecord {
            match_id: match_id.into(),
            matched_at: 1_000.0,
            master_contract_id: "1".into(),
            symbol: "R_100".into(),
            contract_type: "CALL".into(),
            log_snapshot: "10".into(),
            pattern: "10".into(),
            stake: 1.0,
            status,
            follower_contract_id: None,
            profit: None,
            message: None,
            payout: None,
            duration: None,
            duration_unit: None,
            barrier: None,
            longcode: None,
        }
    }

    #[test]
    fn summary_counts_today_in_gmt() {
        let history = History::open_in_memory().unwrap();
        let id = history.start_session(&start("F1"), 0).unwrap();
        let now = 3 * DAY_MS + 12 * 3_600_000;
        let mut yesterday = record("yesterday", MatchStatus::Won);
        yesterday.matched_at = (3 * DAY_MS - 60_000) as f64;
        yesterday.profit = Some(0.9);
        let mut today = record("today", MatchStatus::Lost);
        today.matched_at = (3 * DAY_MS + 60_000) as f64;
        today.profit = Some(-1.0);
        let mut open = record("open", MatchStatus::Open);
        open.matched_at = (3 * DAY_MS + 120_000) as f64;
        for r in [&yesterday, &today, &open] {
            history.upsert_match(id, r, now).unwrap();
        }

        let summary = history.summary("F1", now, 10).unwrap();
        assert_eq!(summary.today.trades, 1);
        assert_eq!(summary.today.losses, 1);
        assert_eq!(summary.all_time.trades, 2);
        assert_eq!(summary.all_time.wins, 1);
        assert!((summary.all_time.profit - -0.1).abs() < 1e-9);
        assert_eq!(summary.recent_sessions.len(), 1);
        assert_eq!(summary.recent_sessions[0].trades, 2);
    }

    #[test]
    fn summary_covers_only_the_chosen_follower_account() {
        let history = History::open_in_memory().unwrap();
        let first = history.start_session(&start("F1"), 1_000).unwrap();
        let idle = history.start_session(&start("F1"), 2_000).unwrap();
        let latest = history.start_session(&start("F1"), 3_000).unwrap();
        let mut demo = start("F2");
        demo.currency = "EUR".into();
        let other = history.start_session(&demo, 4_000).unwrap();
        let settled = |id: &str, status, profit| {
            let mut r = record(id, status);
            r.profit = Some(profit);
            r
        };
        history
            .upsert_match(first, &settled("a", MatchStatus::Won, 0.9), 1)
            .unwrap();
        history
            .upsert_match(latest, &settled("b", MatchStatus::Lost, -1.0), 1)
            .unwrap();
        history
            .upsert_match(other, &settled("demo", MatchStatus::Won, 50.0), 1)
            .unwrap();

        let summary = history.summary("F1", 0, 2).unwrap();
        assert_eq!(summary.currency.as_deref(), Some("USD"));
        assert_eq!(
            (summary.all_time.trades, summary.all_time.wins, summary.all_time.losses),
            (2, 1, 1)
        );
        assert!((summary.all_time.profit - -0.1).abs() < 1e-9);
        assert_eq!(summary.today, summary.all_time, "all matched on day 0");
        let recent: Vec<(f64, u32)> = summary
            .recent_sessions
            .iter()
            .map(|s| (s.id, s.trades))
            .collect();
        assert_eq!(
            recent,
            [(latest as f64, 1), (idle as f64, 0)],
            "newest first, zero-trade sessions kept, limited"
        );

        let other_account = history.summary("F2", 0, 10).unwrap();
        assert_eq!(other_account.currency.as_deref(), Some("EUR"));
        assert_eq!(other_account.all_time.profit, 50.0);
        assert_eq!(other_account.recent_sessions.len(), 1);

        let unknown = history.summary("NONE", 0, 10).unwrap();
        assert_eq!(unknown.currency, None);
        assert_eq!(unknown.all_time, PeriodStats::default());
        assert!(unknown.recent_sessions.is_empty());
    }

    #[test]
    fn migrates_v1_rows() {
        let dir = std::env::temp_dir().join(format!("dct-db-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history.sqlite3");

        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        conn.execute(
            "INSERT INTO sessions (id, started_at, pattern, master_account, follower_account, currency, settings_json)
             VALUES (1, 1, '10', 'M', 'F1', 'USD', '{}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO match_events (match_id, session_id, matched_at, master_contract_id, symbol, contract_type,
                 log_snapshot, pattern, stake, status, updated_at)
             VALUES ('old', 1, 1000, '1', 'R_100', 'CALL', '10', '10', 1.0, 'won', 1)",
            [],
        )
        .unwrap();
        drop(conn);

        let history = History::open(&path).unwrap();
        let version: i64 = history
            .conn()
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, 2);
        let old = history.find_match("old").unwrap().unwrap();
        assert_eq!(old.payout, None);
        assert_eq!(old.longcode, None);
        drop(history);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn round_trips_trade_details() {
        let history = History::open_in_memory().unwrap();
        let session = history.start_session(&start("F1"), 1).unwrap();
        let mut full = record("a", MatchStatus::Open);
        full.payout = Some(1.95);
        full.duration = Some(5);
        full.duration_unit = Some("t".into());
        full.barrier = Some("+0.10".into());
        full.longcode = Some("Win payout if ...".into());
        history.upsert_match(session, &full, 1).unwrap();
        assert_eq!(history.find_match("a").unwrap().unwrap(), full);
    }

    #[test]
    fn reopening_keeps_the_schema_and_data() {
        let dir = std::env::temp_dir().join(format!("dct-db-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history.sqlite3");

        let history = History::open(&path).unwrap();
        let session = history.start_session(&start("F1"), 1).unwrap();
        history
            .upsert_match(session, &record("a", MatchStatus::BuySent), 1)
            .unwrap();
        drop(history);

        let history = History::open(&path).unwrap();
        assert_eq!(history.recent_matches(10).unwrap().len(), 1);
        drop(history); // Windows refuses to delete an open database
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn updates_a_match_in_place_and_keeps_its_session() {
        let history = History::open_in_memory().unwrap();
        let first = history.start_session(&start("F1"), 1).unwrap();
        let second = history.start_session(&start("F1"), 2).unwrap();

        history
            .upsert_match(first, &record("a", MatchStatus::BuySent), 1)
            .unwrap();
        let mut settled = record("a", MatchStatus::Won);
        settled.follower_contract_id = Some("77".into());
        settled.profit = Some(0.95);
        history.upsert_match(second, &settled, 2).unwrap();

        assert_eq!(history.recent_matches(10).unwrap(), vec![settled]);
        let session: i64 = history
            .conn()
            .query_row("SELECT session_id FROM match_events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(session, first);
    }

    #[test]
    fn a_follower_contract_belongs_to_one_match() {
        let history = History::open_in_memory().unwrap();
        let session = history.start_session(&start("F1"), 1).unwrap();
        let mut a = record("a", MatchStatus::Open);
        a.follower_contract_id = Some("77".into());
        let mut b = record("b", MatchStatus::Open);
        b.follower_contract_id = Some("77".into());

        history.upsert_match(session, &a, 1).unwrap();
        assert!(history.upsert_match(session, &b, 1).is_err());
    }

    #[test]
    fn unsettled_matches_come_from_finished_sessions_on_the_same_follower() {
        let history = History::open_in_memory().unwrap();
        let old = history.start_session(&start("F1"), 1).unwrap();
        let other = history.start_session(&start("F2"), 1).unwrap();
        history
            .upsert_match(old, &record("open", MatchStatus::Open), 1)
            .unwrap();
        history
            .upsert_match(old, &record("sent", MatchStatus::BuySent), 1)
            .unwrap();
        history
            .upsert_match(old, &record("won", MatchStatus::Won), 1)
            .unwrap();
        history
            .upsert_match(other, &record("elsewhere", MatchStatus::Open), 1)
            .unwrap();
        assert_eq!(history.close_unfinished_sessions(5).unwrap(), 2);

        let running = history.start_session(&start("F1"), 6).unwrap();
        history
            .upsert_match(running, &record("live", MatchStatus::Open), 6)
            .unwrap();

        let ids: Vec<String> = history
            .unsettled_matches("F1")
            .unwrap()
            .into_iter()
            .map(|r| r.match_id)
            .collect();
        assert_eq!(ids, ["open", "sent"]);
    }

    #[test]
    fn a_master_result_is_kept_once_per_session() {
        let history = History::open_in_memory().unwrap();
        let session = history.start_session(&start("F1"), 1).unwrap();
        let outcome = Outcome {
            contract_id: "9".into(),
            win: true,
        };
        history.record_outcome(session, &outcome, 1).unwrap();
        history.record_outcome(session, &outcome, 2).unwrap();
        let count: i64 = history
            .conn()
            .query_row("SELECT COUNT(*) FROM master_outcomes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn csv_quotes_text_and_defuses_formulas() {
        let history = History::open_in_memory().unwrap();
        let session = history.start_session(&start("F1"), 1).unwrap();
        let mut lost = record("a", MatchStatus::Lost);
        lost.profit = Some(-1.0);
        lost.message = Some("=cmd, \"quoted\"".into());
        history.upsert_match(session, &lost, 1).unwrap();

        let mut out = Vec::new();
        assert_eq!(history.export_csv(&mut out).unwrap(), 1);
        let csv = String::from_utf8(out).unwrap();
        let row = csv.lines().nth(1).unwrap();
        assert!(row.starts_with("1970-01-01T00:00:01Z,1,F1,R_100,CALL,10,10,1.00,lost,-1.00,,1,"));
        assert!(row.ends_with(r#""'=cmd, ""quoted""""#));
    }
}
