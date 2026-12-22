export type Mode = "dry_run" | "replay" | "live";
export type ArmState = "armed" | "disarmed";

export interface PositionView {
  symbol: string;
  side: string;
  volume: number;
  avg_price: number;
  sl?: number | null;
  tp?: number | null;
}

export interface StatusSnapshot {
  mode: Mode;
  arm_state: ArmState;
  paused: boolean;
  locked: boolean;
  equity: number;
  tick_count: number;
  signal_count: number;
  order_count: number;
  fill_count: number;
  veto_count: number;
  backend: string;
  loaded_eas: string[];
  positions: PositionView[];
  uptime_ms: number;
  version: string;
}

export interface PausedSnapshot {
  paused: boolean;
  detail: string;
}

export interface ResumedSnapshot {
  paused: boolean;
  locked: boolean;
  detail: string;
}

export interface FlattenReport {
  closed: number;
  detail: string;
}

export interface RiskConfigPatch {
  min_confidence?: number;
  max_order_lots?: number;
  max_symbol_lots?: number;
  max_total_lots?: number;
  max_drawdown_pct?: number;
  max_daily_loss?: number;
  max_orders_per_window?: number;
}

export interface StrategyValidation {
  valid: boolean;
  errors: string[];
  subscriptions: string[];
}

export interface BacktestReport {
  signals: number;
  orders: number;
  fills: number;
  vetoes: number;
  detail: string;
}

export interface ArmReport {
  arm_state: ArmState;
  ttl_ms: number;
  detail: string;
}

export interface AuditRow {
  table: string;
  json: string;
}

export interface StreamEvent {
  stage: string;
  trace_id: string;
  ts: number;
  payload_json: string;
}

export interface LogLine {
  level: string;
  target: string;
  message: string;
  ts: number;
}

export interface ConfigView {
  mode: Mode;
  arm_state: ArmState;
  bridge: { enabled: boolean; bind: string };
  decision: {
    enabled: boolean;
    models_dir: string;
    llm_enabled: boolean;
    llm_provider: string | null;
    llm_provider_config?: string;
    model_loaded: boolean;
    scoring: { ea_weight: number; model_weight: number; llm_weight: number };
  };
  risk: RiskConfigPatch & {
    min_confidence: number;
    max_order_lots: number;
    max_symbol_lots: number;
    max_total_lots: number;
    max_drawdown_pct: number;
    max_daily_loss: number;
    max_orders_per_window: number;
  };
}
