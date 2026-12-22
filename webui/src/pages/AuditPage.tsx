import { useCallback, useEffect, useState } from "react";
import { api } from "../api";
import type { AuditRow } from "../types";

const TABLES = ["", "signals", "risk_decisions", "orders", "fills", "ticks", "events", "advisories", "arm_events"];

function badgeClass(table: string): string {
  switch (table) {
    case "fills":
      return "ok";
    case "risk_decisions":
    case "arm_events":
      return "warn";
    case "orders":
    case "signals":
      return "info";
    default:
      return "";
  }
}

function summarize(json: string): { ts: string; body: string } {
  try {
    const parsed = JSON.parse(json) as Record<string, unknown>;
    const rawTs = parsed.ts;
    let ts = "—";
    if (typeof rawTs === "number" && rawTs > 0) {
      ts = new Date(rawTs).toISOString().replace("T", " ").slice(0, 19);
    }
    return {
      ts,
      body: JSON.stringify(parsed).replace(/,"/g, ', "').replace(/":/g, '": '),
    };
  } catch {
    return { ts: "—", body: json };
  }
}

export function AuditPage() {
  const [table, setTable] = useState("");
  const [limit, setLimit] = useState("50");
  const [traceId, setTraceId] = useState("");
  const [rows, setRows] = useState<AuditRow[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    setBusy(true);
    setError(null);
    try {
      setRows(await api.audit(table || undefined, Number(limit) || 50, traceId.trim() || undefined));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }, [table, limit, traceId]);

  useEffect(() => {
    void load();
  }, [load]);

  return (
    <>
      <section className="card">
        <div className="row" style={{ alignItems: "flex-end" }}>
          <div className="field">
            <label htmlFor="table">Table</label>
            <select id="table" value={table} onChange={(e) => setTable(e.target.value)}>
              {TABLES.map((name) => (
                <option key={name} value={name}>
                  {name || "all tables"}
                </option>
              ))}
            </select>
          </div>
          <div className="field" style={{ minWidth: 100 }}>
            <label htmlFor="limit">Limit</label>
            <input id="limit" type="number" min="1" max="500" value={limit} onChange={(e) => setLimit(e.target.value)} />
          </div>
          <div className="field" style={{ flex: 1, minWidth: 200 }}>
            <label htmlFor="trace">Trace ID</label>
            <input id="trace" value={traceId} onChange={(e) => setTraceId(e.target.value)} placeholder="01J..." />
          </div>
          <button className="primary" disabled={busy} onClick={() => void load()}>
            {busy ? "Loading…" : "Refresh"}
          </button>
        </div>
        {error && (
          <div className="error-banner" style={{ marginTop: 10 }}>
            {error}
          </div>
        )}
      </section>

      <section className="card">
        <div className="card-head">
          <h3>SQLite Audit Trail</h3>
          <span className="badge">{rows.length} row(s)</span>
        </div>
        {rows.length === 0 ? (
          <div className="empty">No audit rows match the current filter.</div>
        ) : (
          <div className="scroll">
            <table>
              <thead>
                <tr>
                  <th style={{ width: 135 }}>Table</th>
                  <th style={{ width: 155 }}>Timestamp (UTC)</th>
                  <th>Payload</th>
                </tr>
              </thead>
              <tbody>
                {rows.map((row, index) => {
                  const summary = summarize(row.json);
                  return (
                    <tr key={`${row.table}-${index}`}>
                      <td>
                        <span className={`badge ${badgeClass(row.table)}`}>{row.table}</span>
                      </td>
                      <td className="mono" style={{ color: "var(--muted)", whiteSpace: "nowrap" }}>
                        {summary.ts}
                      </td>
                      <td className="mono json-cell">{summary.body}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </section>
    </>
  );
}
