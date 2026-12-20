import type {
  ArmReport,
  AuditRow,
  BacktestReport,
  ConfigView,
  FlattenReport,
  PausedSnapshot,
  ResumedSnapshot,
  RiskConfigPatch,
  StatusSnapshot,
  StrategyValidation,
} from "./types";

/** The API base URL is the origin serving the UI (same origin, same token). */
function apiBase(): string {
  const configured = localStorage.getItem("aegis.apiBase");
  return (configured && configured.trim()) || "";
}

export function apiUrl(path: string): string {
  return `${apiBase().replace(/\/$/, "")}${path}`;
}

export function wsUrl(path: string): string {
  const base = apiBase();
  const url = base ? new URL(base, window.location.origin) : new URL(window.location.origin);
  const protocol = url.protocol === "https:" ? "wss:" : "ws:";
  return `${protocol}//${url.host}${path}`;
}

export function token(): string {
  return localStorage.getItem("aegis.token") ?? "";
}

export function setToken(value: string): void {
  localStorage.setItem("aegis.token", value.trim());
}

export function setApiBase(value: string): void {
  localStorage.setItem("aegis.apiBase", value.trim());
}

export function getApiBase(): string {
  return apiBase();
}

export class ApiError extends Error {
  status: number;
  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
  const headers: Record<string, string> = {
    Authorization: `Bearer ${token()}`,
  };
  if (body !== undefined) {
    headers["Content-Type"] = "application/json";
  }
  const response = await fetch(apiUrl(path), {
    method,
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await response.text();
  if (!response.ok) {
    let message = text;
    try {
      const parsed = JSON.parse(text) as { error?: string };
      if (parsed.error) message = parsed.error;
    } catch {
      // Keep the raw body.
    }
    throw new ApiError(response.status, message || `HTTP ${response.status}`);
  }
  return (text ? JSON.parse(text) : null) as T;
}

export const api = {
  status: () => request<StatusSnapshot>("GET", "/api/v1/status"),
  pause: () => request<PausedSnapshot>("POST", "/api/v1/pause"),
  resume: () => request<ResumedSnapshot>("POST", "/api/v1/resume"),
  flatten: () => request<FlattenReport>("POST", "/api/v1/flatten"),
  config: async (): Promise<ConfigView> => {
    const response = await request<{ config: string }>("GET", "/api/v1/config");
    return JSON.parse(response.config) as ConfigView;
  },
  patchRisk: async (patch: RiskConfigPatch): Promise<ConfigView> => {
    const response = await request<{ risk_config: string }>("PATCH", "/api/v1/config/risk", patch);
    return JSON.parse(response.risk_config) as ConfigView;
  },
  validate: (strategy_path: string) =>
    request<StrategyValidation>("POST", "/api/v1/validate", { strategy_path }),
  backtest: (strategy_path: string, tick_source: string, seed: number) =>
    request<BacktestReport>("POST", "/api/v1/backtest", { strategy_path, tick_source, seed }),
  armLive: (confirm_token: string) =>
    request<ArmReport>("POST", "/api/v1/arm-live", { confirm_token }),
  disarmLive: () => request<ArmReport>("POST", "/api/v1/disarm-live"),
  audit: async (table?: string, limit = 20, traceId?: string): Promise<AuditRow[]> => {
    const query = new URLSearchParams();
    query.set("limit", String(limit));
    if (table) query.set("table", table);
    if (traceId) query.set("trace_id", traceId);
    const response = await request<{ rows: AuditRow[] }>("GET", `/api/v1/audit?${query.toString()}`);
    return response.rows;
  },
};
