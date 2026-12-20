import { useEffect, useState } from "react";
import { api } from "../api";
import type { ConfigView, RiskConfigPatch } from "../types";

const FIELDS: { key: keyof RiskConfigPatch & string; label: string; step: string }[] = [
  { key: "min_confidence", label: "Min confidence", step: "0.05" },
  { key: "max_order_lots", label: "Max order lots", step: "0.1" },
  { key: "max_symbol_lots", label: "Max symbol lots", step: "0.1" },
  { key: "max_total_lots", label: "Max total lots", step: "0.1" },
  { key: "max_drawdown_pct", label: "Max drawdown (fraction)", step: "0.01" },
  { key: "max_daily_loss", label: "Max daily loss", step: "100" },
  { key: "max_orders_per_window", label: "Max orders / window", step: "1" },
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
      setMessage("Risk configuration updated.");
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  if (!config) {
    return (
      <div className="card">
        <div className="hint">Loading configuration…</div>
      </div>
    );
  }

  return (
    <>
      <section className="card">
        <h3>Effective configuration</h3>
        <table>
          <tbody>
            <tr>
              <th>Mode</th>
              <td>{config.mode}</td>
            </tr>
            <tr>
              <th>Arm state</th>
              <td>{config.arm_state}</td>
            </tr>
            <tr>
              <th>Bridge</th>
              <td>
                {config.bridge.enabled ? "enabled" : "disabled"} on <span className="mono">{config.bridge.bind}</span>
              </td>
            </tr>
            <tr>
              <th>Decision models</th>
              <td>
                {config.decision.enabled ? `enabled (${config.decision.models_dir})` : "disabled"}
                {config.decision.enabled && !config.decision.model_loaded && " — not loaded"}
              </td>
            </tr>
            <tr>
              <th>LLM router</th>
              <td>
                {config.decision.llm_enabled
                  ? `${config.decision.llm_provider ?? "configured"}`
                  : "disabled"}
              </td>
            </tr>
            <tr>
              <th>Scoring weights</th>
              <td>
                EA {config.decision.scoring.ea_weight} · model {config.decision.scoring.model_weight} · LLM{" "}
                {config.decision.scoring.llm_weight}
              </td>
            </tr>
          </tbody>
        </table>
        <p className="hint">
          Mode, bridge, decision models, and LLM settings come from <span className="mono">aegis.toml</span> and
          environment overrides. Risk limits are editable live below.
        </p>
      </section>

      <section className="card">
        <h3>Risk limits</h3>
        <div className="grid">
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
            </div>
          ))}
        </div>
        <div className="row" style={{ marginTop: 12 }}>
          <button className="primary" disabled={busy} onClick={() => void save()}>
            Save risk limits
          </button>
          {message && <span className="ok">{message}</span>}
          {error && <span className="error">{error}</span>}
        </div>
        <p className="hint">
          Vetoes are absolute: no client, config, model, or LLM can override a risk veto.
        </p>
      </section>
    </>
  );
}
