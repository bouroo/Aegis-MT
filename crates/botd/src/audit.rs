//! The audit store.
//!
//! SQLite in WAL mode, written by a single writer thread fed by an mpsc
//! channel. Readers use a separate connection so the audit trail is never
//! blocked by a write.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;

use rusqlite::Connection;
use serde::Serialize;
use std::sync::mpsc;

use thiserror::Error;

/// Failure of an audit operation.
#[derive(Debug, Error)]
pub enum AuditError {
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("audit writer stopped")]
    WriterStopped,
    #[error("cannot serialise audit row: {0}")]
    Serialize(#[from] serde_json::Error),
}

/// One audit row.
#[derive(Debug, Clone, Serialize)]
pub struct AuditRow {
    pub table: String,
    pub json: String,
}

/// The audit store.
pub struct AuditStore {
    path: PathBuf,
    /// `None` once the store is dropped, which closes the channel and lets the
    /// writer thread exit.
    writer: Option<mpsc::SyncSender<PendingRow>>,
    handle: Option<JoinHandle<()>>,
    events: tokio::sync::broadcast::Sender<crate::control::DaemonEvent>,
}

/// A queued audit write, or a flush barrier waiting for all prior writes.
struct PendingRow {
    row: Option<AuditRow>,
    ack: Option<mpsc::SyncSender<()>>,
}

impl AuditStore {
    /// Opens (or creates) the database at `path` and starts the writer thread.
    ///
    /// # Errors
    /// Returns [`AuditError`] when the database cannot be opened or migrated.
    pub fn open(path: &Path) -> Result<Arc<Self>, AuditError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Self::migrate(&conn)?;

        let (tx, rx) = mpsc::sync_channel::<PendingRow>(4096);
        let (events, _) = tokio::sync::broadcast::channel(1024);
        let writer_path = path.to_path_buf();
        let handle = std::thread::Builder::new()
            .name("aegis-audit-writer".to_string())
            .spawn(move || {
                let mut conn = match Connection::open(&writer_path) {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::error!(error = %e, "audit writer could not open the database");
                        return;
                    }
                };
                if let Err(e) = conn.busy_timeout(std::time::Duration::from_secs(5)) {
                    tracing::error!(error = %e, "audit writer could not configure busy_timeout");
                }
                if let Err(e) =
                    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")
                {
                    tracing::error!(error = %e, "audit writer could not configure WAL");
                }
                while let Ok(pending) = rx.recv() {
                    if let Some(row) = &pending.row {
                        if let Err(e) = write_row(&mut conn, row) {
                            tracing::error!(
                                error = %e,
                                table = %row.table,
                                "audit write failed"
                            );
                        }
                    }
                    if let Some(ack) = pending.ack {
                        let _ = ack.send(());
                    }
                }
            })?;

        Ok(Arc::new(Self {
            path: path.to_path_buf(),
            writer: Some(tx),
            handle: Some(handle),
            events,
        }))
    }

    /// Creates the schema when it is missing.
    fn migrate(conn: &Connection) -> Result<(), AuditError> {
        conn.execute_batch(
            r"
            CREATE TABLE IF NOT EXISTS arm_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                ts INTEGER NOT NULL,
                action TEXT NOT NULL,
                actor TEXT NOT NULL,
                ttl_ms INTEGER NOT NULL,
                json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS signals (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                trace_id TEXT NOT NULL,
                ts INTEGER NOT NULL,
                ea TEXT NOT NULL,
                symbol TEXT NOT NULL,
                kind TEXT NOT NULL,
                confidence REAL NOT NULL,
                json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS risk_decisions (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                trace_id TEXT NOT NULL,
                ts INTEGER NOT NULL,
                rule TEXT NOT NULL,
                decision TEXT NOT NULL,
                detail TEXT NOT NULL,
                json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS orders (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                trace_id TEXT NOT NULL,
                ts INTEGER NOT NULL,
                order_id TEXT NOT NULL,
                json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS fills (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                trace_id TEXT NOT NULL,
                ts INTEGER NOT NULL,
                order_id TEXT NOT NULL,
                json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS ticks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                ts INTEGER NOT NULL,
                symbol TEXT NOT NULL,
                bid REAL NOT NULL,
                ask REAL NOT NULL,
                volume REAL NOT NULL,
                json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                trace_id TEXT NOT NULL,
                ts INTEGER NOT NULL,
                stage TEXT NOT NULL,
                json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS advisories (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                trace_id TEXT NOT NULL,
                ts INTEGER NOT NULL,
                model TEXT NOT NULL,
                symbol TEXT NOT NULL,
                json TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_signals_trace ON signals(trace_id);
            CREATE INDEX IF NOT EXISTS idx_risk_trace ON risk_decisions(trace_id);
            CREATE INDEX IF NOT EXISTS idx_orders_trace ON orders(trace_id);
            CREATE INDEX IF NOT EXISTS idx_fills_trace ON fills(trace_id);
            CREATE INDEX IF NOT EXISTS idx_events_trace ON events(trace_id);
            CREATE INDEX IF NOT EXISTS idx_ticks_symbol_ts ON ticks(symbol, ts);
            CREATE INDEX IF NOT EXISTS idx_advisories_trace ON advisories(trace_id);
            ",
        )?;
        Ok(())
    }

    /// The database path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Queues a row for writing.
    ///
    /// Returns `false` when the writer thread has stopped.
    pub fn record(&self, row: AuditRow) -> bool {
        self.writer.as_ref().is_some_and(|tx| {
            tx.send(PendingRow {
                row: Some(row),
                ack: None,
            })
            .is_ok()
        })
    }

    /// Queues a row and waits until it is durably written.
    ///
    /// # Errors
    /// Returns [`AuditError`] when the writer thread has stopped.
    pub fn record_sync(&self, row: AuditRow) -> Result<(), AuditError> {
        let (ack_tx, ack_rx) = mpsc::sync_channel(0);
        let Some(tx) = self.writer.as_ref() else {
            return Err(AuditError::WriterStopped);
        };
        tx.send(PendingRow {
            row: Some(row),
            ack: Some(ack_tx),
        })
        .map_err(|_| AuditError::WriterStopped)?;
        ack_rx.recv().map_err(|_| AuditError::WriterStopped)
    }

    /// Waits until every audit row queued before this call has been written.
    ///
    /// # Errors
    /// Returns [`AuditError`] when the writer thread has stopped.
    pub fn flush(&self) -> Result<(), AuditError> {
        let (ack_tx, ack_rx) = mpsc::sync_channel(0);
        let Some(tx) = self.writer.as_ref() else {
            return Err(AuditError::WriterStopped);
        };
        tx.send(PendingRow {
            row: None,
            ack: Some(ack_tx),
        })
        .map_err(|_| AuditError::WriterStopped)?;
        ack_rx.recv().map_err(|_| AuditError::WriterStopped)
    }

    /// Queries rows from a table.
    ///
    /// # Errors
    /// Returns [`AuditError`] when the query fails.
    pub fn query(
        &self,
        table: Option<&str>,
        limit: Option<u64>,
        trace_id: Option<&str>,
    ) -> Result<Vec<AuditRow>, AuditError> {
        // Readers see every row queued before this query.
        self.flush()?;
        let conn = self.open_reader()?;
        let mut rows = Vec::new();
        let tables = match table {
            Some(t) => vec![t.to_string()],
            None => vec![
                "arm_events".into(),
                "signals".into(),
                "risk_decisions".into(),
                "orders".into(),
                "fills".into(),
                "ticks".into(),
                "events".into(),
                "advisories".into(),
            ],
        };
        for t in tables {
            // Only known tables may be read: the name is never interpolated into
            // a query without being checked against this list.
            if !matches!(
                t.as_str(),
                "arm_events"
                    | "signals"
                    | "risk_decisions"
                    | "orders"
                    | "fills"
                    | "ticks"
                    | "events"
                    | "advisories"
            ) {
                continue;
            }
            // Only these tables carry a trace id.
            let has_trace = matches!(
                t.as_str(),
                "signals" | "risk_decisions" | "orders" | "fills" | "events" | "advisories"
            );
            let sql = match (trace_id, has_trace) {
                (Some(_), true) => {
                    format!("SELECT json FROM {t} WHERE trace_id = ?1 ORDER BY id ASC LIMIT ?2")
                }
                _ => format!("SELECT json FROM {t} ORDER BY id ASC LIMIT ?1"),
            };
            let mut stmt = conn.prepare(&sql)?;
            let limit = i64::try_from(limit.unwrap_or(100)).unwrap_or(i64::MAX);
            let mut query = match (trace_id, has_trace) {
                (Some(trace), true) => stmt.query(rusqlite::params![trace, limit])?,
                _ => stmt.query([limit])?,
            };
            while let Some(row) = query.next()? {
                let json: String = row.get(0)?;
                rows.push(AuditRow {
                    table: t.clone(),
                    json,
                });
            }
        }
        Ok(rows)
    }

    /// Reads recent trade memory for a symbol, oldest first.
    ///
    /// Pulls the latest signals, risk decisions, orders, and fills from the
    /// audit trail so an LLM advisory prompt can be grounded in what actually
    /// happened. Rows are filtered in Rust after a bounded read, so no
    /// extension queries are required.
    ///
    /// # Errors
    /// Returns [`AuditError`] when the query fails.
    pub fn recent_trade_memory(
        &self,
        symbol: &str,
        limit: usize,
    ) -> Result<Vec<(i64, String, String)>, AuditError> {
        self.flush()?;
        let conn = self.open_reader()?;
        let mut entries: Vec<(i64, String, String)> = Vec::new();
        let sources: [(&str, &str); 4] = [
            (
                "signals",
                "SELECT json FROM signals ORDER BY id DESC LIMIT ?1",
            ),
            (
                "risk_decisions",
                "SELECT json FROM risk_decisions ORDER BY id DESC LIMIT ?1",
            ),
            (
                "orders",
                "SELECT json FROM orders ORDER BY id DESC LIMIT ?1",
            ),
            ("fills", "SELECT json FROM fills ORDER BY id DESC LIMIT ?1"),
        ];
        let window = i64::try_from(limit.saturating_mul(10).max(50)).unwrap_or(i64::MAX);
        for (table, sql) in sources {
            let mut stmt = conn.prepare(sql)?;
            let mut rows = stmt.query([window])?;
            while let Some(row) = rows.next()? {
                let json: String = row.get(0)?;
                let Ok(value) = serde_json::from_str::<serde_json::Value>(&json) else {
                    continue;
                };
                if value.get("symbol").and_then(serde_json::Value::as_str) != Some(symbol) {
                    continue;
                }
                let ts = value
                    .get("ts")
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(0);
                entries.push((ts, table_for_memory(table).to_string(), json));
            }
        }
        entries.sort_by_key(|(ts, _, _)| *ts);
        if entries.len() > limit {
            let skip = entries.len() - limit;
            entries.drain(..skip);
        }
        Ok(entries)
    }

    /// Reads recorded ticks, oldest first.
    ///
    /// # Errors
    /// Returns [`AuditError`] when the query fails.
    pub fn read_ticks(&self, symbol: Option<&str>) -> Result<Vec<domain::Tick>, AuditError> {
        self.flush()?;
        let conn = self.open_reader()?;
        let mut stmt = match symbol {
            Some(_) => conn.prepare(
                "SELECT ts, symbol, bid, ask, volume FROM ticks WHERE symbol = ?1 ORDER BY ts ASC, id ASC",
            )?,
            None => conn.prepare(
                "SELECT ts, symbol, bid, ask, volume FROM ticks ORDER BY ts ASC, id ASC",
            )?,
        };
        let mut ticks = Vec::new();
        let mut rows = if let Some(symbol) = symbol {
            stmt.query([symbol])?
        } else {
            stmt.query([])?
        };
        while let Some(row) = rows.next()? {
            ticks.push(domain::Tick {
                ts: row.get(0)?,
                symbol: row.get(1)?,
                bid: row.get(2)?,
                ask: row.get(3)?,
                volume: row.get(4)?,
            });
        }
        Ok(ticks)
    }

    fn open_reader(&self) -> Result<Connection, AuditError> {
        let conn = Connection::open(&self.path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(conn)
    }

    /// The event broadcast channel, so the control API can stream audit events.
    #[must_use]
    pub fn events(&self) -> tokio::sync::broadcast::Sender<crate::control::DaemonEvent> {
        self.events.clone()
    }
}

impl Drop for AuditStore {
    fn drop(&mut self) {
        // Dropping the last sender closes the channel, which lets the writer
        // thread drain the queue and exit.
        drop(self.writer.take());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Writes one row into its table.
fn write_row(conn: &mut Connection, row: &AuditRow) -> Result<(), rusqlite::Error> {
    let value: serde_json::Value =
        serde_json::from_str(&row.json).unwrap_or(serde_json::Value::Null);
    let get_str = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
    };
    let get_f64 = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(0.0)
    };
    let get_i64 = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0)
    };

    match row.table.as_str() {
        "arm_events" => {
            conn.execute(
                "INSERT INTO arm_events (ts, action, actor, ttl_ms, json)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    get_i64("ts"),
                    get_str("action"),
                    get_str("actor"),
                    get_i64("ttl_ms"),
                    row.json
                ],
            )?;
        }
        "signals" => {
            conn.execute(
                "INSERT INTO signals (trace_id, ts, ea, symbol, kind, confidence, json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![
                    get_str("trace_id"),
                    get_i64("ts"),
                    get_str("ea"),
                    get_str("symbol"),
                    get_str("kind"),
                    get_f64("confidence"),
                    row.json
                ],
            )?;
        }
        "risk_decisions" => {
            conn.execute(
                "INSERT INTO risk_decisions (trace_id, ts, rule, decision, detail, json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    get_str("trace_id"),
                    get_i64("ts"),
                    get_str("rule"),
                    get_str("decision"),
                    get_str("detail"),
                    row.json
                ],
            )?;
        }
        "orders" => {
            conn.execute(
                "INSERT INTO orders (trace_id, ts, order_id, json) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    get_str("trace_id"),
                    get_i64("ts"),
                    get_str("order_id"),
                    row.json
                ],
            )?;
        }
        "fills" => {
            conn.execute(
                "INSERT INTO fills (trace_id, ts, order_id, json) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    get_str("trace_id"),
                    get_i64("ts"),
                    get_str("order_id"),
                    row.json
                ],
            )?;
        }
        "ticks" => {
            conn.execute(
                "INSERT INTO ticks (ts, symbol, bid, ask, volume, json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    get_i64("ts"),
                    get_str("symbol"),
                    get_f64("bid"),
                    get_f64("ask"),
                    get_f64("volume"),
                    row.json
                ],
            )?;
        }
        "events" => {
            conn.execute(
                "INSERT INTO events (trace_id, ts, stage, json) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    get_str("trace_id"),
                    get_i64("ts"),
                    get_str("stage"),
                    row.json
                ],
            )?;
        }
        "advisories" => {
            conn.execute(
                "INSERT INTO advisories (trace_id, ts, model, symbol, json)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    get_str("trace_id"),
                    get_i64("ts"),
                    get_str("model"),
                    get_str("symbol"),
                    row.json
                ],
            )?;
        }
        other => {
            tracing::warn!(table = other, "audit row targets an unknown table");
        }
    }
    Ok(())
}

fn table_for_memory(table: &str) -> &'static str {
    match table {
        "signals" => "signal",
        "risk_decisions" => "risk_decision",
        "orders" => "order",
        "fills" => "fill",
        _ => "event",
    }
}

#[cfg(test)]
mod tests {
    use super::AuditStore;
    use std::path::PathBuf;

    fn temp_db(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("aegis-audit-{name}.db"));
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn records_and_reads_back_a_signal() {
        let path = temp_db("signal");
        let store = AuditStore::open(&path).unwrap();
        let row = super::AuditRow {
            table: "signals".into(),
            json: serde_json::json!({
                "trace_id": "01ABC",
                "ts": 1000,
                "ea": "ema",
                "symbol": "EURUSD",
                "kind": "enter_long",
                "confidence": 0.8
            })
            .to_string(),
        };
        store.record_sync(row).unwrap();
        store.flush().unwrap();
        let rows = store.query(Some("signals"), Some(10), None).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].json.contains("EURUSD"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn unknown_tables_are_never_read() {
        let path = temp_db("inject");
        let store = AuditStore::open(&path).unwrap();
        let rows = store.query(Some("sqlite_master"), Some(10), None).unwrap();
        assert!(rows.is_empty());
        let _ = std::fs::remove_file(&path);
    }
}
