import { type FormEvent, type ReactNode, useCallback, useEffect, useState } from "react";
import { ApiError, api, getApiBase, setApiBase, setToken, token } from "./api";
import type { ConfigView, StatusSnapshot } from "./types";
import { AuditPage } from "./pages/AuditPage";
import { BacktestPage } from "./pages/BacktestPage";
import { ConfigPage } from "./pages/ConfigPage";
import { DashboardPage } from "./pages/DashboardPage";
import { LogsPage } from "./pages/LogsPage";

type Page = "dashboard" | "config" | "backtest" | "audit" | "logs";

const NAV_ITEMS: { id: Page; label: string; subtitle: string; icon: ReactNode }[] = [
  {
    id: "dashboard",
    label: "Dashboard",
    subtitle: "Live execution telemetry, positions, chart, and kill-switch controls",
    icon: (
      <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
        <rect x="3" y="3" width="7" height="9" rx="1" />
        <rect x="14" y="3" width="7" height="5" rx="1" />
        <rect x="14" y="12" width="7" height="9" rx="1" />
        <rect x="3" y="16" width="7" height="5" rx="1" />
      </svg>
    ),
  },
  {
    id: "config",
    label: "Configuration",
    subtitle: "Effective runtime mode, bridge/model status, and live risk limits",
    icon: (
      <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
        <line x1="4" y1="21" x2="4" y2="14" />
        <line x1="4" y1="10" x2="4" y2="3" />
        <line x1="12" y1="21" x2="12" y2="12" />
        <line x1="12" y1="8" x2="12" y2="3" />
        <line x1="20" y1="21" x2="20" y2="16" />
        <line x1="20" y1="12" x2="20" y2="3" />
        <line x1="1" y1="14" x2="7" y2="14" />
        <line x1="9" y1="8" x2="15" y2="8" />
        <line x1="17" y1="16" x2="23" y2="16" />
      </svg>
    ),
  },
  {
    id: "backtest",
    label: "Backtest",
    subtitle: "Validate strategies and run isolated deterministic replays",
    icon: (
      <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
        <polyline points="22 12 18 12 15 21 9 3 6 12 2 12" />
      </svg>
    ),
  },
  {
    id: "audit",
    label: "Audit trail",
    subtitle: "Inspect SQLite decision traces, risk verdicts, orders, and fills",
    icon: (
      <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
        <path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z" />
        <polyline points="14 2 14 8 20 8" />
        <line x1="16" y1="13" x2="8" y2="13" />
        <line x1="16" y1="17" x2="8" y2="17" />
      </svg>
    ),
  },
  {
    id: "logs",
    label: "Logs & events",
    subtitle: "Real-time daemon logs and WebSocket pipeline events",
    icon: (
      <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
        <polyline points="4 17 10 11 4 5" />
        <line x1="12" y1="19" x2="20" y2="19" />
      </svg>
    ),
  },
];

function ShieldMark() {
  return (
    <div className="brand-mark" aria-hidden="true">
      <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round">
        <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />
        <path d="m9 12 2 2 4-4" />
      </svg>
    </div>
  );
}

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
      if (e instanceof ApiError && (e.status === 401 || e.status === 403)) {
        setError("Authentication rejected: verify your API bearer token.");
      } else {
        setError(e instanceof Error ? e.message : String(e));
      }
    }
  }, []);

  useEffect(() => {
    if (!hasToken) return;
    void refresh();
    const intervalMs = page === "dashboard" ? 2000 : 5000;
    const timer = window.setInterval(() => void refresh(), intervalMs);
    return () => window.clearInterval(timer);
  }, [hasToken, page, refresh]);

  const handleConnect = (event: FormEvent) => {
    event.preventDefault();
    if (tokenDraft.trim().length === 0) return;
    setToken(tokenDraft);
    setApiBase(baseDraft);
    setError(null);
    setHasToken(true);
  };

  if (!hasToken) {
    return (
      <div className="login-wrap">
        <div className="login">
          <form className="card" onSubmit={handleConnect}>
            <div className="login-brand">
              <ShieldMark />
              <div>
                <h2>AEGIS-MT</h2>
                <small>Algorithmic Trading Control Plane</small>
              </div>
            </div>
            <p className="hint" style={{ margin: 0 }}>
              Enter the bearer token (<span className="mono">AEGIS_API_TOKEN</span>) to connect to the daemon control API.
            </p>
            <div className="field">
              <label htmlFor="token">API token</label>
              <input
                id="token"
                type="password"
                autoFocus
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
                placeholder="Same origin (e.g. http://127.0.0.1:8080)"
              />
            </div>
            <div className="row" style={{ marginTop: 4 }}>
              <button type="submit" className="primary" style={{ width: "100%" }} disabled={tokenDraft.trim().length === 0}>
                Connect to daemon
              </button>
            </div>
            {error && <div className="error-banner">{error}</div>}
          </form>
        </div>
      </div>
    );
  }

  const activeNav = NAV_ITEMS.find((item) => item.id === page) ?? NAV_ITEMS[0];

  return (
    <div className="app">
      <aside className="sidebar">
        <div className="brand">
          <ShieldMark />
          <div className="brand-text">
            <h1>AEGIS-MT</h1>
            <small>{status?.version ? `v${status.version}` : "daemon control"}</small>
          </div>
        </div>
        <div className="nav-label">Workspace</div>
        {NAV_ITEMS.map((item) => (
          <button
            key={item.id}
            className={`nav-btn ${page === item.id ? "active" : ""}`}
            onClick={() => setPage(item.id)}
          >
            {item.icon}
            <span>{item.label}</span>
          </button>
        ))}
        <div className="spacer" />
        <div className="sidebar-footer">
          <div className="conn-status">
            <span className={`dot ${connected ? "ok" : "bad"}`} />
            <span>{connected ? "API Connected" : "API Offline"}</span>
          </div>
          <button
            className="subtle"
            style={{ width: "100%", justifyContent: "flex-start" }}
            onClick={() => {
              localStorage.removeItem("aegis.token");
              setTokenDraft("");
              setStatus(null);
              setConfig(null);
              setConnected(false);
              setError(null);
              setHasToken(false);
            }}
          >
            Disconnect
          </button>
        </div>
      </aside>
      <main className="main">
        <div className="header">
          <div className="header-title">
            <h2>{activeNav.label}</h2>
            <p>{activeNav.subtitle}</p>
          </div>
          <div className="row">
            {status && (
              <>
                <span className={`badge ${status.paused ? "warn" : "ok"}`}>
                  <span className={`dot ${status.paused ? "warn" : "ok"}`} />
                  {status.paused ? "paused" : "running"}
                </span>
                <span className={`badge ${status.arm_state === "armed" ? "warn" : ""}`}>
                  {status.arm_state}
                </span>
                <span className="badge info">{status.mode}</span>
              </>
            )}
            <span className={`badge ${connected ? "ok" : "bad"}`}>
              <span className={`dot ${connected ? "ok" : "bad"}`} />
              {connected ? "connected" : "offline"}
            </span>
          </div>
        </div>
        {error && <div className="error-banner">{error}</div>}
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
