import { useCallback, useEffect, useState } from "react";
import { api } from "../api";
import type { AuditRow } from "../types";

const TABLES = ["", "signals", "risk_decisions", "orders", "fills", "ticks", "events", "advisories", "arm_events"];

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
      setRows(await api.audit(table || undefined, Number(limit) || 50, traceId || undefined));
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
        <div className="row">
          <div className="field">
            <label htmlFor="table">Table</label>
            <select id="table" value={table} onChange={(e) => setTable(e.target.value)}>
              {TABLES.map((name) => (
                <option key={name} value={name}>
                  {name || "all"}
                </option>
              ))}
            </select>
          </div>
          <div className="field">
            <label htmlFor="limit">Limit</label>
            <input id="limit" type="number" value={limit} onChange={(e) => setLimit(e.target.value)} />
          </div>
          <div className="field">
            <label htmlFor="trace">Trace id</label>
            <input id="trace" value={traceId} onChange={(e) => setTraceId(e.target.value)} placeholder="01J…" />
          </div>
          <div className="spacer" />
          <button disabled={busy} onClick={() => void load()}>
            Refresh
          </button>
        </div>
        {error && <div className="error">{error}</div>}
      </section>

      <section className="card">
        <div className="row">
          <h3>Audit rows</h3>
          <span className="spacer" />
          <span className="hint">{rows.length} row(s)</span>
        </div>
        <div className="scroll">
          <table>
            <thead>
              <tr>
                <th>Table</th>
                <th>Row JSON</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((row, index) => (
                <tr key={`${row.table}-${index}`}>
                  <td>{row.table}</td>
                  <td className="mono">{prettify(row.json)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </section>
    </>
  );
}

function prettify(json: string): string {
  try {
    return JSON.stringify(JSON.parse(json));
  } catch {
    return json;
  }
}
