import { useCallback, useEffect, useState } from "react";
import { ApiError, api, getApiBase, setApiBase, setToken, token } from "./api";
import type { ConfigView, StatusSnapshot } from "./types";
import { AuditPage } from "./pages/AuditPage";
import { BacktestPage } from "./pages/BacktestPage";
import { ConfigPage } from "./pages/ConfigPage";
import { DashboardPage } from "./pages/DashboardPage";
import { LogsPage } from "./pages/LogsPage";

type Page = "dashboard" | "config" | "backtest" | "audit" | "logs";

export function App() {
  const [hasToken, setHasToken] = useState(() => token().length > 0);
  const [tokenDraft, setTokenDraft] = useState(token());
  const [baseDraft, setBaseDraft] = useState(getApiBase());
  const [page, setPage] = useState<Page>("dashboard");
  const [status, setStatus] = useState<StatusSnapshot | null>(null);
  const [config, setConfig] = useState<ConfigView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [connected, setConnected] = useState(false);

  const refresh = useCallback(async () => {
    try {
      const [nextStatus, nextConfig] = await Promise.all([api.status(), api.config()]);
      setStatus(nextStatus);
      setConfig(nextConfig);
      setError(null);
      setConnected(true);
    } catch (e) {
      setConnected(false);
      if (e instanceof ApiError && e.status === 401) {
        setError("Authentication required: enter the API bearer token.");
      } else {
        setError(e instanceof Error ? e.message : String(e));
      }
    }
  }, []);

  useEffect(() => {
    if (page !== "dashboard") return;
    void refresh();
    const timer = window.setInterval(() => void refresh(), 2000);
    return () => window.clearInterval(timer);
  }, [page, refresh]);

  if (!hasToken) {
    return (
      <div className="login">
        <div className="card">
          <h2>Aegis-MT</h2>
          <p className="hint">
            Enter the API bearer token (<span className="mono">AEGIS_API_TOKEN</span>) to connect to the daemon.
          </p>
          <div className="field">
            <label htmlFor="token">API token</label>
            <input
              id="token"
              type="password"
              value={tokenDraft}
              onChange={(e) => setTokenDraft(e.target.value)}
              placeholder="AEGIS_API_TOKEN"
            />
          </div>
          <div className="field">
            <label htmlFor="base">API base URL (optional)</label>
            <input
              id="base"
              value={baseDraft}
              onChange={(e) => setBaseDraft(e.target.value)}
              placeholder="http://127.0.0.1:8080"
            />
          </div>
          <div className="row">
            <button
              className="primary"
              disabled={tokenDraft.trim().length === 0}
              onClick={() => {
                setToken(tokenDraft);
                setApiBase(baseDraft);
                setHasToken(true);
              }}
            >
              Connect
            </button>
          </div>
          {error && <div className="error">{error}</div>}
        </div>
      </div>
    );
  }

  return (
    <div className="app">
      <aside className="sidebar">
        <h1>AEGIS-MT</h1>
        <small>{status?.version ? `v${status.version}` : "daemon control"}</small>
        {(
          [
            ["dashboard", "Dashboard"],
            ["config", "Configuration"],
            ["backtest", "Backtest"],
            ["audit", "Audit trail"],
            ["logs", "Logs & events"],
          ] as [Page, string][]
        ).map(([id, label]) => (
          <button key={id} className={page === id ? "active" : ""} onClick={() => setPage(id)}>
            {label}
          </button>
        ))}
        <div className="spacer" />
        <button
          onClick={() => {
            localStorage.removeItem("aegis.token");
            setTokenDraft("");
            setHasToken(false);
          }}
        >
          Disconnect
        </button>
      </aside>
      <main className="main">
        <div className="header">
          <h2>{page === "dashboard" ? "Dashboard" : page === "config" ? "Configuration" : page === "backtest" ? "Backtest" : page === "audit" ? "Audit trail" : "Logs & events"}</h2>
          <div className="row">
            {status && (
              <>
                <span className={`badge ${status.paused ? "warn" : "ok"}`}>{status.paused ? "paused" : "running"}</span>
                <span className={`badge ${status.arm_state === "armed" ? "warn" : ""}`}>{status.arm_state}</span>
                <span className="badge">{status.mode}</span>
              </>
            )}
            <span className={`badge ${connected ? "ok" : "bad"}`}>{connected ? "connected" : "offline"}</span>
          </div>
        </div>
        {error && <div className="error">{error}</div>}
        {page === "dashboard" && (
          <DashboardPage
            status={status}
            config={config}
            onRefresh={refresh}
            onError={setError}
          />
        )}
        {page === "config" && <ConfigPage config={config} onUpdated={setConfig} />}
        {page === "backtest" && <BacktestPage />}
        {page === "audit" && <AuditPage />}
        {page === "logs" && <LogsPage />}
      </main>
    </div>
  );
}
