import { useEffect, useState } from "react";
import { api } from "../api";
import type { ConfigView, RiskConfigPatch } from "../types";

const FIELDS: { key: keyof RiskConfigPatch & string; label: string; step: string; hint: string }[] = [
  { key: "min_confidence", label: "Min confidence", step: "0.05", hint: "0.00 – 1.00" },
  { key: "max_order_lots", label: "Max order lots", step: "0.1", hint: "per order" },
  { key: "max_symbol_lots", label: "Max symbol lots", step: "0.1", hint: "per symbol" },
  { key: "max_total_lots", label: "Max total lots", step: "0.1", hint: "account-wide" },
  { key: "max_drawdown_pct", label: "Max drawdown", step: "0.01", hint: "fraction (0 – 1)" },
  { key: "max_daily_loss", label: "Max daily loss", step: "100", hint: "account currency" },
  { key: "max_orders_per_window", label: "Max orders / window", step: "1", hint: "positive integer" },
];

export function ConfigPage({ config, onUpdated }: { config: ConfigView | null; onUpdated: (config: ConfigView) => void }) {
  const [form, setForm] = useState<Record<string, string>>({});
  const [message, setMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (!config) return;
    const next: Record<string, string> = {};
    for (const field of FIELDS) {
      const value = config.risk[field.key as keyof typeof config.risk];
      next[field.key] = value === undefined || value === null ? "" : String(value);
    }
    setForm(next);
  }, [config]);

  const save = async () => {
    setBusy(true);
    setMessage(null);
    setError(null);
    try {
      const patch: RiskConfigPatch = {};
      for (const field of FIELDS) {
        const raw = form[field.key];
        if (raw === undefined || raw.trim() === "") continue;
        const value = Number(raw);
        if (!Number.isFinite(value)) {
          throw new Error(`${field.label} must be a number`);
        }
        (patch as Record<string, number>)[field.key] = value;
      }
      const updated = await api.patchRisk(patch);
      onUpdated(updated);
      setMessage("Risk configuration updated and audited.");
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  if (!config) {
    return (
      <div className="card">
        <div className="empty">Loading effective configuration…</div>
      </div>
    );
  }

  return (
    <>
      <section className="card">
        <div className="card-head">
          <h3>Effective Runtime Configuration</h3>
          <span className="badge info">{config.mode}</span>
        </div>
        <div className="kv-grid">
          <div className="kv-item">
            <div className="k">Mode</div>
            <div className="v">
              <span className="badge info">{config.mode}</span>
            </div>
          </div>
          <div className="kv-item">
            <div className="k">Arm state</div>
            <div className="v">
              <span className={`badge ${config.arm_state === "armed" ? "warn" : ""}`}>{config.arm_state}</span>
            </div>
          </div>
          <div className="kv-item">
            <div className="k">MT5 Bridge</div>
            <div className="v">
              <span className={`badge ${config.bridge.enabled ? "ok" : ""}`}>
                {config.bridge.enabled ? "enabled" : "disabled"}
              </span>
              <span className="mono" style={{ color: "var(--muted)" }}>
                {config.bridge.bind}
              </span>
            </div>
          </div>
          <div className="kv-item">
            <div className="k">Decision Models (ONNX)</div>
            <div className="v">
              <span className={`badge ${config.decision.enabled && config.decision.model_loaded ? "ok" : ""}`}>
                {config.decision.enabled ? (config.decision.model_loaded ? "loaded" : "not loaded") : "disabled"}
              </span>
              {config.decision.enabled && (
                <span className="mono" style={{ color: "var(--muted)" }}>
                  {config.decision.models_dir}
                </span>
              )}
            </div>
          </div>
          <div className="kv-item">
            <div className="k">LLM Router</div>
            <div className="v">
              <span className={`badge ${config.decision.llm_enabled ? "info" : ""}`}>
                {config.decision.llm_enabled ? config.decision.llm_provider ?? config.decision.llm_provider_config : "disabled"}
              </span>
            </div>
          </div>
          <div className="kv-item">
            <div className="k">Scoring Weights</div>
            <div className="v mono">
              EA {config.decision.scoring.ea_weight} · Model {config.decision.scoring.model_weight} · LLM{" "}
              {config.decision.scoring.llm_weight}
            </div>
          </div>
        </div>
        <p className="hint">
          Mode, bridge, decision models, and LLM settings are loaded from <span className="mono">aegis.toml</span> and{" "}
          <span className="mono">AEGIS__*</span> environment overrides. Risk limits below can be updated live.
        </p>
      </section>

      <section className="card">
        <div className="card-head">
          <h3>Risk Engine Limits</h3>
          <span className="badge ok">vetoes absolute</span>
        </div>
        <div className="risk-grid">
          {FIELDS.map((field) => (
            <div className="field" key={field.key}>
              <label htmlFor={field.key}>{field.label}</label>
              <input
                id={field.key}
                type="number"
                step={field.step}
                value={form[field.key] ?? ""}
                onChange={(e) => setForm((current) => ({ ...current, [field.key]: e.target.value }))}
              />
              <span className="hint" style={{ marginTop: 0 }}>
                {field.hint}
              </span>
            </div>
          ))}
        </div>
        <div className="row" style={{ marginTop: 14 }}>
          <button className="primary" disabled={busy} onClick={() => void save()}>
            {busy ? "Saving…" : "Save risk limits"}
          </button>
          {message && <span className="ok-text">{message}</span>}
          {error && <span className="error">{error}</span>}
        </div>
        <p className="hint">
          Invalid bounds (NaN, negative limits, out-of-range drawdown/confidence, zero order rate) are rejected by the daemon.
        </p>
      </section>
    </>
  );
}
