//! The GPUI desktop view.
//!
//! One cross-platform native window with a dark trading-workstation aesthetic
//! and four views:
//!
//! - **Status** — KPIs, live vector area chart, open positions, loaded EAs,
//!   and arbiter scoring breakdown.
//! - **Chart** — full-width mid-price vector area chart with price gridlines,
//!   high/mid/low scale, spread readout, and symbol selector.
//! - **Decision traces** — signal → scoring provenance → risk verdict → order
//!   → fill joined by trace id.
//! - **Controls** — pause, resume, flatten, interactive masked live-arm token
//!   input, arm/disarm, effective runtime configuration, and live risk limit
//!   steppers.
//!
//! All [`AegisClient`] calls execute on a dedicated Tokio runtime owned by the
//! view so `reqwest` and WebSocket futures never panic on GPUI's executor.

use std::sync::Arc;
use std::time::Duration;

use control_api::model::{
    ArmStateSnapshot, PositionView, RiskConfigPatch, StatusSnapshot as ApiStatus,
};
use gpui::{
    App, Bounds, Context, FocusHandle, FontWeight, KeyDownEvent, PathBuilder, SharedString, Window,
    WindowBounds, WindowOptions, canvas, div, linear_color_stop, linear_gradient, point,
    prelude::*, px, rgb, rgba, size,
};
use gpui_platform::application;
use serde_json::Value;

use crate::client::{AegisClient, DecisionTrace, build_client, load_decision_traces};

// Dark trading-workstation palette (matching webui/src/styles.css).
const BG: u32 = 0x0b_0f_14;
const SIDEBAR: u32 = 0x0f_15_20;
const SURFACE: u32 = 0x12_18_21;
const SURFACE_2: u32 = 0x18_20_2c;
const SURFACE_HOVER: u32 = 0x1e_28_36;
const BORDER: u32 = 0x23_2e_3f;
const BORDER_STRONG: u32 = 0x33_41_55;
const TEXT: u32 = 0xe6_ed_f3;
const TEXT_SOFT: u32 = 0xb6_c2_cf;
const MUTED: u32 = 0x7d_8d_a1;
const ACCENT: u32 = 0x3b_82_f6;
const ACCENT_HOVER: u32 = 0x25_63_eb;
const ACCENT_TEXT: u32 = 0x93_c5_fd;
const OK: u32 = 0x22_c5_5e;
const OK_TEXT: u32 = 0x4a_de_80;
const WARN: u32 = 0xf5_9e_0b;
const WARN_TEXT: u32 = 0xfb_bf_24;
const BAD: u32 = 0xef_44_44;
const BAD_TEXT: u32 = 0xfc_a5_a5;
const PURPLE: u32 = 0xa8_55_f7;

/// Which view is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Status,
    Chart,
    Traces,
    Controls,
}

/// One tick point retained for the desktop chart.
#[derive(Debug, Clone)]
struct TickPoint {
    ts: i64,
    symbol: String,
    bid: f64,
    ask: f64,
}

impl TickPoint {
    fn mid(&self) -> f64 {
        f64::midpoint(self.bid, self.ask)
    }

    fn spread(&self) -> f64 {
        (self.ask - self.bid).abs()
    }
}

/// Parsed subset of `config_json` for structured cards and risk steppers.
#[derive(Debug, Clone, Default)]
struct ParsedConfig {
    mode: String,
    arm_state: String,
    bridge_enabled: bool,
    bridge_bind: String,
    decision_enabled: bool,
    model_loaded: bool,
    models_dir: String,
    llm_enabled: bool,
    llm_provider: String,
    ea_weight: f64,
    model_weight: f64,
    llm_weight: f64,
    min_confidence: f64,
    max_order_lots: f64,
    max_symbol_lots: f64,
    max_total_lots: f64,
    max_drawdown_pct: f64,
    max_daily_loss: f64,
    max_orders_per_window: u32,
}

impl ParsedConfig {
    fn from_json(text: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(text).ok()?;
        let risk = value.get("risk")?;
        let decision = value.get("decision");
        let scoring = decision.and_then(|d| d.get("scoring"));
        let bridge = value.get("bridge");
        Some(Self {
            mode: str_field(&value, "mode", "dry_run"),
            arm_state: str_field(&value, "arm_state", "disarmed"),
            bridge_enabled: bridge
                .and_then(|b| b.get("enabled"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            bridge_bind: bridge.map_or_else(String::new, |b| str_field(b, "bind", "")),
            decision_enabled: decision
                .and_then(|d| d.get("enabled"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            model_loaded: decision
                .and_then(|d| d.get("model_loaded"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            models_dir: decision.map_or_else(String::new, |d| str_field(d, "models_dir", "")),
            llm_enabled: decision
                .and_then(|d| d.get("llm_enabled"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            llm_provider: decision
                .and_then(|d| {
                    d.get("llm_provider")
                        .and_then(Value::as_str)
                        .or_else(|| d.get("llm_provider_config").and_then(Value::as_str))
                })
                .unwrap_or("off")
                .to_string(),
            ea_weight: scoring
                .and_then(|s| s.get("ea_weight"))
                .and_then(Value::as_f64)
                .unwrap_or(0.6),
            model_weight: scoring
                .and_then(|s| s.get("model_weight"))
                .and_then(Value::as_f64)
                .unwrap_or(0.3),
            llm_weight: scoring
                .and_then(|s| s.get("llm_weight"))
                .and_then(Value::as_f64)
                .unwrap_or(0.1),
            min_confidence: num_field(risk, "min_confidence", 0.5),
            max_order_lots: num_field(risk, "max_order_lots", 1.0),
            max_symbol_lots: num_field(risk, "max_symbol_lots", 5.0),
            max_total_lots: num_field(risk, "max_total_lots", 10.0),
            max_drawdown_pct: num_field(risk, "max_drawdown_pct", 0.2),
            max_daily_loss: num_field(risk, "max_daily_loss", 5000.0),
            max_orders_per_window: u32::try_from(
                risk.get("max_orders_per_window")
                    .and_then(Value::as_u64)
                    .unwrap_or(20),
            )
            .unwrap_or(20),
        })
    }
}

fn str_field(obj: &Value, key: &str, default: &str) -> String {
    obj.get(key)
        .and_then(Value::as_str)
        .unwrap_or(default)
        .to_string()
}

fn num_field(obj: &Value, key: &str, default: f64) -> f64 {
    obj.get(key).and_then(Value::as_f64).unwrap_or(default)
}

/// Snapshot returned by a background refresh cycle.
struct RefreshPayload {
    status: Result<ApiStatus, String>,
    config: Result<String, String>,
    traces: Result<Vec<DecisionTrace>, String>,
    ticks: Result<Vec<TickPoint>, String>,
}

/// The desktop app state.
pub struct AegisView {
    rt: Arc<tokio::runtime::Runtime>,
    client: Arc<dyn AegisClient>,
    label: String,
    tab: Tab,
    status: Option<ApiStatus>,
    connected: bool,
    ticks: Vec<TickPoint>,
    selected_symbol: String,
    traces: Vec<DecisionTrace>,
    config_json: String,
    parsed_config: Option<ParsedConfig>,
    notice: Option<String>,
    error: Option<String>,
    busy: bool,
    refreshing: bool,
    armed_token: String,
    token_focus: FocusHandle,
}

impl AegisView {
    /// Builds the view, starts auto-refresh, and loads the first snapshot.
    fn new(
        rt: Arc<tokio::runtime::Runtime>,
        client: Arc<dyn AegisClient>,
        cx: &mut Context<Self>,
    ) -> Self {
        let label = client.label();
        let token_focus = cx.focus_handle();
        let view = Self {
            rt,
            client,
            label,
            tab: Tab::Status,
            status: None,
            connected: false,
            ticks: Vec::new(),
            selected_symbol: String::new(),
            traces: Vec::new(),
            config_json: String::new(),
            parsed_config: None,
            notice: None,
            error: None,
            busy: false,
            refreshing: false,
            armed_token: String::new(),
            token_focus,
        };
        view.refresh(cx);
        Self::start_polling(cx);
        view
    }

    /// Runs an async future on the dedicated Tokio runtime and delivers the
    /// result without requiring a Tokio reactor on GPUI's executor.
    fn spawn_tokio<T: Send + 'static>(
        &self,
        future: impl std::future::Future<Output = T> + Send + 'static,
    ) -> tokio::sync::oneshot::Receiver<T> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.rt.spawn(async move {
            let value = future.await;
            let _ = tx.send(value);
        });
        rx
    }

    /// Polls the daemon every 2 seconds while the window remains open.
    fn start_polling(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let alive = this
                    .update(cx, |view, cx| {
                        if !view.refreshing && !view.busy {
                            view.refresh(cx);
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    /// Refreshes status, config, traces, and recorded ticks on Tokio.
    fn refresh(&self, cx: &mut Context<Self>) {
        if self.refreshing {
            return;
        }
        let client = Arc::clone(&self.client);
        let rx = self.spawn_tokio(async move {
            let (status, config, traces, ticks) = tokio::join!(
                client.status(),
                client.config_json(),
                load_decision_traces(client.as_ref(), 200),
                remote_ticks(client.as_ref()),
            );
            RefreshPayload {
                status,
                config,
                traces,
                ticks,
            }
        });
        cx.spawn(async move |this, cx| {
            let _ = this.update(cx, |view, _| view.refreshing = true);
            if let Ok(payload) = rx.await {
                let _ = this.update(cx, |view, cx| {
                    view.refreshing = false;
                    match payload.status {
                        Ok(status) => {
                            view.status = Some(status);
                            view.connected = true;
                            view.error = None;
                        }
                        Err(error) => {
                            view.connected = false;
                            view.error = Some(error);
                        }
                    }
                    if let Ok(config) = payload.config {
                        view.parsed_config = ParsedConfig::from_json(&config);
                        view.config_json = config;
                    }
                    if let Ok(traces) = payload.traces {
                        view.traces = traces;
                    }
                    if let Ok(ticks) = payload.ticks {
                        view.ticks = ticks;
                    }
                    cx.notify();
                });
            } else {
                let _ = this.update(cx, |view, cx| {
                    view.refreshing = false;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Runs a control mutation on Tokio, updates feedback, and refreshes state.
    fn run_action(
        &self,
        clear_arm_token: bool,
        cx: &mut Context<Self>,
        action: impl FnOnce(
            Arc<dyn AegisClient>,
        ) -> futures_util::future::BoxFuture<'static, Result<String, String>>
        + Send
        + 'static,
    ) {
        if self.busy {
            return;
        }
        let client = Arc::clone(&self.client);
        let rx = self.spawn_tokio(async move { action(client).await });
        cx.spawn(async move |this, cx| {
            let _ = this.update(cx, |view, cx| {
                view.busy = true;
                view.error = None;
                view.notice = None;
                cx.notify();
            });
            let result = rx
                .await
                .unwrap_or_else(|_| Err("control task terminated unexpectedly".to_string()));
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                match result {
                    Ok(detail) => {
                        view.error = None;
                        view.notice = Some(detail);
                        if clear_arm_token {
                            view.armed_token.clear();
                        }
                        view.refresh(cx);
                    }
                    Err(error) => {
                        view.notice = None;
                        view.error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn patch_risk(&self, patch: RiskConfigPatch, label: &'static str, cx: &mut Context<Self>) {
        self.run_action(false, cx, move |client| {
            Box::pin(async move {
                client
                    .patch_risk(patch)
                    .await
                    .map(|_| format!("{label} updated and audited."))
            })
        });
    }

    fn handle_arm_key(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        if (ks.modifiers.control || ks.modifiers.platform) && ks.key.eq_ignore_ascii_case("v") {
            if let Some(item) = cx.read_from_clipboard()
                && let Some(text) = item.text()
            {
                self.armed_token.push_str(text.trim());
                cx.notify();
            }
            return;
        }
        match ks.key.as_str() {
            "backspace" => {
                self.armed_token.pop();
                cx.notify();
            }
            "escape" => {
                self.armed_token.clear();
                cx.notify();
            }
            "enter" => {
                if !self.armed_token.is_empty() {
                    let token = self.armed_token.clone();
                    self.run_action(true, cx, move |client| {
                        let token = token.clone();
                        Box::pin(async move { client.arm_live(&token).await.map(|r| r.detail) })
                    });
                }
            }
            _ => {
                if !ks.modifiers.control
                    && !ks.modifiers.platform
                    && !ks.modifiers.alt
                    && let Some(ch) = &ks.key_char
                    && !ch.is_empty()
                    && ch.chars().all(|c| !c.is_control())
                {
                    self.armed_token.push_str(ch);
                    cx.notify();
                }
            }
        }
    }

    fn symbols(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for t in &self.ticks {
            if !out.contains(&t.symbol) {
                out.push(t.symbol.clone());
            }
        }
        out.sort();
        out
    }

    fn active_symbol(&self, symbols: &[String]) -> String {
        if !self.selected_symbol.is_empty() && symbols.contains(&self.selected_symbol) {
            self.selected_symbol.clone()
        } else {
            symbols.first().cloned().unwrap_or_default()
        }
    }

    fn visible_ticks<'a>(&'a self, active_symbol: &str) -> Vec<&'a TickPoint> {
        if active_symbol.is_empty() {
            self.ticks.iter().collect()
        } else {
            self.ticks
                .iter()
                .filter(|t| t.symbol == active_symbol)
                .collect()
        }
    }
}

async fn remote_ticks(client: &dyn AegisClient) -> Result<Vec<TickPoint>, String> {
    let rows = client.audit(Some("ticks"), 300).await?;
    let mut ticks: Vec<TickPoint> = rows
        .into_iter()
        .filter_map(|row| {
            let value: Value = serde_json::from_str(&row.json).ok()?;
            let ts = value.get("ts")?.as_i64()?;
            let bid = value.get("bid")?.as_f64()?;
            let ask = value.get("ask")?.as_f64()?;
            let symbol = value
                .get("symbol")
                .and_then(Value::as_str)
                .unwrap_or("—")
                .to_string();
            if !(bid.is_finite() && ask.is_finite()) {
                return None;
            }
            Some(TickPoint {
                ts,
                symbol,
                bid,
                ask,
            })
        })
        .collect();
    ticks.sort_by_key(|t| t.ts);
    Ok(ticks)
}

fn format_uptime(ms: i64) -> String {
    let total_sec = (ms / 1000).max(0);
    if total_sec < 60 {
        return format!("{total_sec}s");
    }
    let min = total_sec / 60;
    let sec = total_sec % 60;
    if min < 60 {
        return format!("{min}m {sec}s");
    }
    let hr = min / 60;
    format!("{hr}h {}m", min % 60)
}

fn format_money(value: f64) -> String {
    let sign = if value < 0.0 { "-" } else { "" };
    let abs = value.abs();
    let formatted = format!("{abs:.2}");
    let (whole, frac) = formatted.split_once('.').unwrap_or((&formatted, "00"));
    let mut with_commas = String::with_capacity(whole.len() + whole.len() / 3);
    for (idx, ch) in whole.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            with_commas.push(',');
        }
        with_commas.push(ch);
    }
    let whole_commas: String = with_commas.chars().rev().collect();
    format!("{sign}${whole_commas}.{frac}")
}

fn badge(text: impl Into<String>, bg: u32, fg: u32, border: u32) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap_1()
        .px_2p5()
        .py_0p5()
        .rounded_full()
        .bg(rgba((bg << 8) | 0x26))
        .border_1()
        .border_color(rgba((border << 8) | 0x66))
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(fg))
        .child(text.into().to_uppercase())
}

fn dot(color: u32) -> gpui::Div {
    div().w(px(7.)).h(px(7.)).rounded_full().bg(rgb(color))
}

fn status_badge(text: impl Into<String>, color: u32, fg: u32) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap_1p5()
        .px_2p5()
        .py_0p5()
        .rounded_full()
        .bg(rgba((color << 8) | 0x24))
        .border_1()
        .border_color(rgba((color << 8) | 0x60))
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(fg))
        .child(dot(color))
        .child(text.into().to_uppercase())
}

fn button(id: impl Into<SharedString>, label: impl Into<String>) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .px_3()
        .py_1p5()
        .rounded_md()
        .border_1()
        .border_color(rgb(BORDER_STRONG))
        .bg(rgb(SURFACE_2))
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(TEXT))
        .hover(|s| s.bg(rgb(SURFACE_HOVER)).border_color(rgb(ACCENT)))
        .child(label.into())
}

fn primary_button(
    id: impl Into<SharedString>,
    label: impl Into<String>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .px_3()
        .py_1p5()
        .rounded_md()
        .border_1()
        .border_color(rgb(ACCENT))
        .bg(rgb(ACCENT))
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(0xff_ff_ff))
        .hover(|s| s.bg(rgb(ACCENT_HOVER)).border_color(rgb(ACCENT_HOVER)))
        .child(label.into())
}

fn danger_button(
    id: impl Into<SharedString>,
    label: impl Into<String>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .px_3()
        .py_1p5()
        .rounded_md()
        .border_1()
        .border_color(rgba((BAD << 8) | 0x70))
        .bg(rgba((BAD << 8) | 0x24))
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(BAD_TEXT))
        .hover(|s| {
            s.bg(rgb(BAD))
                .border_color(rgb(BAD))
                .text_color(rgb(0xff_ff_ff))
        })
        .child(label.into())
}

fn section(title: &str, right: Option<gpui::Div>, child: impl IntoElement) -> gpui::Div {
    let head = div()
        .flex()
        .w_full()
        .min_w_0()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(TEXT))
                .child(title.to_string()),
        )
        .when_some(right, gpui::ParentElement::child);
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap_2p5()
        .p_4()
        .rounded_lg()
        .bg(rgb(SURFACE))
        .border_1()
        .border_color(rgb(BORDER))
        .child(head)
        .child(child)
}

fn metric_card(
    label: &str,
    value: String,
    sub: String,
    tint: Option<u32>,
    accent: bool,
) -> gpui::Div {
    let value_color = tint.unwrap_or(TEXT);
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(170.))
        .gap_1()
        .p_3p5()
        .rounded_lg()
        .bg(if accent {
            rgb(0x13_1f_33)
        } else {
            rgb(SURFACE)
        })
        .border_1()
        .border_color(if accent {
            rgba((ACCENT << 8) | 0x66)
        } else {
            rgb(BORDER)
        })
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(MUTED))
                .child(label.to_uppercase()),
        )
        .child(
            div()
                .text_xl()
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(value_color))
                .child(value),
        )
        .child(div().text_xs().text_color(rgb(MUTED)).child(sub))
}

fn render_price_canvas(points: &[&TickPoint], chart_height: f32) -> gpui::Div {
    if points.is_empty() {
        return div()
            .flex()
            .items_center()
            .justify_center()
            .w_full()
            .h(px(chart_height))
            .rounded_md()
            .bg(rgb(BG))
            .border_1()
            .border_color(rgb(BORDER))
            .text_sm()
            .text_color(rgb(MUTED))
            .child("Waiting for ticks from the MT5 bridge or audit store…");
    }

    let min_price = points.iter().map(|p| p.mid()).fold(f64::INFINITY, f64::min);
    let max_price = points
        .iter()
        .map(|p| p.mid())
        .fold(f64::NEG_INFINITY, f64::max);
    let pad = ((max_price - min_price) * 0.12).max(0.000_05);
    let lo = min_price - pad;
    let hi = max_price + pad;
    let span = (hi - lo).max(1e-9);
    let mid_label = f64::midpoint(hi, lo);

    let data: Vec<(i64, f64)> = points.iter().map(|p| (p.ts, p.mid())).collect();
    let plot = canvas(
        move |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            let w = f32::from(bounds.size.width).max(1.0);
            let h = f32::from(bounds.size.height).max(1.0);
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);

            // Subtle horizontal & vertical grid lines.
            for i in 1..4 {
                let frac = i as f32 / 4.0;
                let gy = oy + h * frac;
                let mut grid = PathBuilder::stroke(px(1.0));
                grid.move_to(point(px(ox), px(gy)));
                grid.line_to(point(px(ox + w), px(gy)));
                if let Ok(path) = grid.build() {
                    window.paint_path(path, rgba(0x23_2e_3f_b0));
                }
            }
            for i in 1..6 {
                let frac = i as f32 / 6.0;
                let gx = ox + w * frac;
                let mut grid = PathBuilder::stroke(px(1.0));
                grid.move_to(point(px(gx), px(oy)));
                grid.line_to(point(px(gx), px(oy + h)));
                if let Ok(path) = grid.build() {
                    window.paint_path(path, rgba(0x23_2e_3f_70));
                }
            }

            let min_ts = data.first().map_or(0, |(ts, _)| *ts);
            let max_ts = data.last().map_or(1, |(ts, _)| *ts);
            let span_ts = (max_ts - min_ts).max(1) as f64;
            let count = data.len();

            let mut coords = Vec::with_capacity(count);
            for (idx, (ts, price)) in data.iter().enumerate() {
                let x_norm = if count == 1 {
                    0.5
                } else if span_ts > 1.0 {
                    (*ts - min_ts) as f64 / span_ts
                } else {
                    idx as f64 / (count - 1).max(1) as f64
                };
                let y_norm = (price - lo) / span;
                let x = ox + (x_norm as f32).clamp(0.0, 1.0) * w;
                let y = oy + (1.0 - (y_norm as f32).clamp(0.0, 1.0)) * (h - 8.0) + 4.0;
                coords.push(point(px(x), px(y)));
            }

            if coords.len() >= 2 {
                // Translucent vertical area fill beneath curve.
                let mut fill = PathBuilder::fill();
                fill.move_to(point(coords[0].x, px(oy + h)));
                for p in &coords {
                    fill.line_to(*p);
                }
                if let Some(last) = coords.last() {
                    fill.line_to(point(last.x, px(oy + h)));
                }
                if let Ok(path) = fill.build() {
                    window.paint_path(
                        path,
                        linear_gradient(
                            180.0,
                            linear_color_stop(rgba(0x3b_82_f6_4a), 0.0),
                            linear_color_stop(rgba(0x3b_82_f6_04), 1.0),
                        ),
                    );
                }

                // Crisp price line.
                let mut stroke = PathBuilder::stroke(px(2.2));
                stroke.move_to(coords[0]);
                for p in &coords[1..] {
                    stroke.line_to(*p);
                }
                if let Ok(path) = stroke.build() {
                    window.paint_path(path, rgb(ACCENT));
                }

                // Reference line at latest price.
                if let Some(last) = coords.last() {
                    let mut ref_line = PathBuilder::stroke(px(1.0));
                    ref_line.move_to(point(px(ox), last.y));
                    ref_line.line_to(point(px(ox + w), last.y));
                    if let Ok(path) = ref_line.build() {
                        window.paint_path(path, rgba(0x3b_82_f6_55));
                    }
                }
            }
        },
    )
    .size_full();

    let scale = div()
        .flex()
        .flex_col()
        .justify_between()
        .h_full()
        .w(px(74.))
        .pl_2()
        .py_1()
        .border_l_1()
        .border_color(rgb(BORDER))
        .text_xs()
        .text_color(rgb(MUTED))
        .child(format!("{hi:.5}"))
        .child(format!("{mid_label:.5}"))
        .child(format!("{lo:.5}"));

    div()
        .flex()
        .w_full()
        .h(px(chart_height))
        .rounded_md()
        .bg(rgb(0x0e_14_1c))
        .border_1()
        .border_color(rgb(BORDER))
        .overflow_hidden()
        .child(div().flex_1().h_full().child(plot))
        .child(scale)
}

impl Render for AegisView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.status.clone();
        let tab = self.tab;
        let error = self.error.clone();
        let notice = self.notice.clone();
        let busy = self.busy;
        let connected = self.connected;
        let version = status.as_ref().map_or_else(
            || env!("CARGO_PKG_VERSION").to_string(),
            |s| s.version.clone(),
        );

        let nav = div()
            .flex()
            .flex_col()
            .gap_1()
            .w(px(216.))
            .h_full()
            .p_3()
            .bg(rgb(SIDEBAR))
            .border_r_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .pb_3()
                    .mb_2()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(32.))
                            .h(px(32.))
                            .rounded_md()
                            .bg(rgba((ACCENT << 8) | 0x33))
                            .border_1()
                            .border_color(rgba((ACCENT << 8) | 0x66))
                            .text_sm()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(ACCENT_TEXT))
                            .child("A"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(TEXT))
                                    .child("AEGIS-MT"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(MUTED))
                                    .child(format!("v{version}")),
                            ),
                    ),
            )
            .child(
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(MUTED))
                    .child("WORKSPACE"),
            )
            .children(
                [
                    (Tab::Status, "Status"),
                    (Tab::Chart, "Price chart"),
                    (Tab::Traces, "Decision traces"),
                    (Tab::Controls, "Controls"),
                ]
                .into_iter()
                .map(|(kind, name)| {
                    let selected = tab == kind;
                    div()
                        .id(SharedString::from(format!("tab-{name}")))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .border_1()
                        .border_color(if selected {
                            rgba((ACCENT << 8) | 0x45)
                        } else {
                            rgba(0x00_00_00_00)
                        })
                        .bg(if selected {
                            rgba((ACCENT << 8) | 0x24)
                        } else {
                            rgba(0x00_00_00_00)
                        })
                        .text_sm()
                        .font_weight(if selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if selected {
                            rgb(ACCENT_TEXT)
                        } else {
                            rgb(TEXT_SOFT)
                        })
                        .hover(|s| {
                            if selected {
                                s
                            } else {
                                s.bg(rgb(SURFACE_2)).text_color(rgb(TEXT))
                            }
                        })
                        .child(name)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.tab = kind;
                            view.refresh(cx);
                            cx.notify();
                        }))
                }),
            )
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .pt_3()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_1()
                            .child(dot(if connected { OK } else { BAD }))
                            .child(div().text_xs().text_color(rgb(MUTED)).child(if connected {
                                "Connected"
                            } else {
                                "Offline"
                            })),
                    )
                    .child(
                        div()
                            .px_1()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .overflow_hidden()
                            .child(self.label.clone()),
                    )
                    .child(
                        button("sidebar-refresh", "Refresh now").on_click(cx.listener(
                            |view, _, _, cx| {
                                view.refresh(cx);
                            },
                        )),
                    ),
            );

        let (title, subtitle) = match tab {
            Tab::Status => (
                "Status",
                "Live execution telemetry, price action, positions, and scoring",
            ),
            Tab::Chart => (
                "Price chart",
                "Recorded and streamed mid-price series from the audit store",
            ),
            Tab::Traces => (
                "Decision traces",
                "Signal, scoring provenance, risk verdict, orders, and fills joined by trace id",
            ),
            Tab::Controls => (
                "Controls",
                "Pipeline halt/flatten actions, live arming gate, and risk engine limits",
            ),
        };

        let header = div()
            .flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(TEXT))
                            .child(title),
                    )
                    .child(div().text_xs().text_color(rgb(MUTED)).child(subtitle)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .gap_2()
                    .when_some(status.as_ref(), |d, status| {
                        let armed = status.arm_state == ArmStateSnapshot::Armed;
                        d.child(status_badge(
                            if status.paused { "paused" } else { "running" },
                            if status.paused { WARN } else { OK },
                            if status.paused { WARN_TEXT } else { OK_TEXT },
                        ))
                        .child(badge(
                            status.arm_state.to_string(),
                            if armed { WARN } else { MUTED },
                            if armed { WARN_TEXT } else { TEXT_SOFT },
                            if armed { WARN } else { BORDER_STRONG },
                        ))
                        .child(badge(
                            status.mode.to_string(),
                            ACCENT,
                            ACCENT_TEXT,
                            ACCENT,
                        ))
                    })
                    .child(status_badge(
                        if connected { "connected" } else { "offline" },
                        if connected { OK } else { BAD },
                        if connected { OK_TEXT } else { BAD_TEXT },
                    )),
            );

        let content = match tab {
            Tab::Status => self.render_status(status.as_ref()),
            Tab::Chart => self.render_chart(cx),
            Tab::Traces => self.render_traces(),
            Tab::Controls => self.render_controls(status.as_ref(), cx),
        };

        let feedback = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap_2()
            .when_some(error, |d, error| {
                d.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(rgba((BAD << 8) | 0x24))
                        .border_1()
                        .border_color(rgba((BAD << 8) | 0x66))
                        .text_sm()
                        .text_color(rgb(BAD_TEXT))
                        .child(error),
                )
            })
            .when_some(notice, |d, msg| {
                d.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(rgba((OK << 8) | 0x1f))
                        .border_1()
                        .border_color(rgba((OK << 8) | 0x55))
                        .text_sm()
                        .text_color(rgb(OK_TEXT))
                        .child(msg),
                )
            })
            .when(busy, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(rgb(ACCENT_TEXT))
                        .child("Executing command…"),
                )
            });

        div()
            .flex()
            .size_full()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .child(nav)
            .child(
                div()
                    .id("main-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .gap_4()
                    .p_5()
                    .child(header)
                    .child(feedback)
                    .child(content),
            )
    }
}

impl AegisView {
    fn render_status(&self, status: Option<&ApiStatus>) -> gpui::Div {
        let Some(status) = status else {
            return div()
                .p_4()
                .rounded_lg()
                .bg(rgb(SURFACE))
                .border_1()
                .border_color(rgb(BORDER))
                .text_sm()
                .text_color(rgb(MUTED))
                .child("Connecting to Aegis-MT daemon…");
        };

        let metrics = div()
            .flex()
            .flex_wrap()
            .gap_3()
            .child(metric_card(
                "Equity",
                format_money(status.equity),
                format!(
                    "{} · up {}",
                    status.backend,
                    format_uptime(status.uptime_ms)
                ),
                None,
                true,
            ))
            .child(metric_card(
                "Ticks / Signals",
                format!("{} / {}", status.tick_count, status.signal_count),
                "pipeline throughput".to_string(),
                None,
                false,
            ))
            .child(metric_card(
                "Orders / Fills",
                format!("{} / {}", status.order_count, status.fill_count),
                format!("{} open position(s)", status.positions.len()),
                Some(OK_TEXT),
                false,
            ))
            .child(metric_card(
                "Risk Vetoes",
                status.veto_count.to_string(),
                if status.locked {
                    "kill-switch active".to_string()
                } else {
                    "guard active".to_string()
                },
                Some(WARN_TEXT),
                false,
            ));

        let symbols = self.symbols();
        let active_symbol = self.active_symbol(&symbols);
        let visible = self.visible_ticks(&active_symbol);
        let latest = visible.last().copied();
        let chart_right = latest.map(|t| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .when(!active_symbol.is_empty(), |d| {
                    d.child(badge(active_symbol.clone(), ACCENT, ACCENT_TEXT, ACCENT))
                })
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(TEXT))
                        .child(format!("{:.5}", t.mid())),
                )
                .child(div().text_xs().text_color(rgb(MUTED)).child(format!(
                    "bid {:.5} · ask {:.5} · spread {:.5}",
                    t.bid,
                    t.ask,
                    t.spread()
                )))
        });
        let mini_chart = section(
            "Price Action",
            chart_right,
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(render_price_canvas(&visible, 210.0))
                .child(div().text_xs().text_color(rgb(MUTED)).child(format!(
                    "Showing {} recorded ticks across {} symbol(s).",
                    visible.len(),
                    symbols.len()
                ))),
        );

        let positions = if status.positions.is_empty() {
            div()
                .p_3()
                .rounded_md()
                .bg(rgb(BG))
                .border_1()
                .border_color(rgb(BORDER))
                .text_sm()
                .text_color(rgb(MUTED))
                .child("No open positions tracked.")
        } else {
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .children(status.positions.iter().map(position_row))
        };

        let strategies_and_scoring = {
            let ea_list = if status.loaded_eas.is_empty() {
                div()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child("No strategies loaded.")
            } else {
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1p5()
                    .children(status.loaded_eas.iter().map(|name| {
                        div()
                            .px_2p5()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(BG))
                            .border_1()
                            .border_color(rgb(BORDER))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(ACCENT_TEXT))
                            .child(name.clone())
                    }))
            };

            let (ea_w, mod_w, llm_w, min_c, llm_enabled, llm_prov, model_ok, bridge_ok) =
                if let Some(cfg) = &self.parsed_config {
                    (
                        cfg.ea_weight,
                        cfg.model_weight,
                        cfg.llm_weight,
                        cfg.min_confidence,
                        cfg.llm_enabled,
                        cfg.llm_provider.clone(),
                        cfg.decision_enabled && cfg.model_loaded,
                        cfg.bridge_enabled,
                    )
                } else {
                    (0.6, 0.3, 0.1, 0.5, false, "off".to_string(), false, false)
                };
            let total = (ea_w + mod_w + llm_w).max(0.0001);

            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(ea_list)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .flex_wrap()
                        .child(status_badge(
                            if bridge_ok { "bridge on" } else { "bridge off" },
                            if bridge_ok { OK } else { MUTED },
                            if bridge_ok { OK_TEXT } else { TEXT_SOFT },
                        ))
                        .child(status_badge(
                            if model_ok { "onnx loaded" } else { "onnx off" },
                            if model_ok { OK } else { MUTED },
                            if model_ok { OK_TEXT } else { TEXT_SOFT },
                        ))
                        .child(if llm_enabled {
                            badge(format!("llm {llm_prov}"), PURPLE, TEXT_SOFT, BORDER_STRONG)
                        } else {
                            status_badge("llm off", MUTED, TEXT_SOFT)
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child("CONFIDENCE WEIGHTS")
                                .child(format!("min {min_c:.2}")),
                        )
                        .child(
                            div()
                                .flex()
                                .w_full()
                                .h(px(8.))
                                .rounded_full()
                                .overflow_hidden()
                                .bg(rgb(BG))
                                .border_1()
                                .border_color(rgb(BORDER))
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui::relative((ea_w / total) as f32))
                                        .bg(rgb(ACCENT)),
                                )
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui::relative((mod_w / total) as f32))
                                        .bg(rgb(OK)),
                                )
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui::relative((llm_w / total) as f32))
                                        .bg(rgb(PURPLE)),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_3()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child(format!("EA {ea_w:.1}"))
                                .child(format!("Model {mod_w:.1}"))
                                .child(format!("LLM {llm_w:.1}")),
                        ),
                )
        };

        let bottom = div()
            .flex()
            .gap_3()
            .child(div().flex_1().min_w(px(320.)).child(section(
                "Open Positions",
                Some(badge(
                    status.positions.len().to_string(),
                    MUTED,
                    TEXT_SOFT,
                    BORDER_STRONG,
                )),
                positions,
            )))
            .child(div().flex_1().min_w(px(280.)).child(section(
                "Strategies & Scoring",
                None,
                strategies_and_scoring,
            )));

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(metrics)
            .child(mini_chart)
            .child(bottom)
    }

    fn render_chart(&self, cx: &mut Context<Self>) -> gpui::Div {
        let symbols = self.symbols();
        let active_symbol = self.active_symbol(&symbols);
        let visible = self.visible_ticks(&active_symbol);
        let latest = visible.last().copied();

        let selector =
            div()
                .flex()
                .items_center()
                .gap_2()
                .flex_wrap()
                .children(symbols.into_iter().map(|sym| {
                    let is_active = sym == active_symbol;
                    let sym_click = sym.clone();
                    div()
                        .id(SharedString::from(format!("sym-{sym}")))
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(if is_active {
                            rgb(ACCENT)
                        } else {
                            rgb(BORDER_STRONG)
                        })
                        .bg(if is_active {
                            rgba((ACCENT << 8) | 0x26)
                        } else {
                            rgb(SURFACE_2)
                        })
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if is_active {
                            rgb(ACCENT_TEXT)
                        } else {
                            rgb(TEXT_SOFT)
                        })
                        .child(sym)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.selected_symbol.clone_from(&sym_click);
                            cx.notify();
                        }))
                }));

        let right = latest.map(|t| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(TEXT))
                        .child(format!("{:.5}", t.mid())),
                )
                .child(div().text_xs().text_color(rgb(MUTED)).child(format!(
                    "bid {:.5} · ask {:.5} · spread {:.5}",
                    t.bid,
                    t.ask,
                    t.spread()
                )))
        });

        section(
            if active_symbol.is_empty() {
                "Mid-Price Chart"
            } else {
                "Live Mid-Price Chart"
            },
            right,
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(selector)
                .child(render_price_canvas(&visible, 360.0))
                .child(div().text_xs().text_color(rgb(MUTED)).child(format!(
                    "{} tick points loaded (auto-refreshes every 2s).",
                    visible.len()
                ))),
        )
    }

    fn render_traces(&self) -> gpui::Div {
        if self.traces.is_empty() {
            return section(
                "Recent Decision Traces",
                Some(badge("0", MUTED, TEXT_SOFT, BORDER_STRONG)),
                div()
                    .p_4()
                    .rounded_md()
                    .bg(rgb(BG))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child("No decision traces yet. Signals recorded by the daemon appear here with risk verdicts and fills."),
            );
        }

        let rows = div()
            .flex()
            .flex_col()
            .gap_2()
            .children(self.traces.iter().take(25).map(|trace| {
                let signal = trace.signal.as_ref();
                let symbol = signal
                    .and_then(|s| s.get("symbol"))
                    .and_then(Value::as_str)
                    .unwrap_or("—");
                let kind = signal
                    .and_then(|s| s.get("kind"))
                    .and_then(Value::as_str)
                    .unwrap_or("—");
                let confidence = signal
                    .and_then(|s| s.get("effective_confidence"))
                    .and_then(Value::as_f64)
                    .or_else(|| {
                        signal
                            .and_then(|s| s.get("confidence"))
                            .and_then(Value::as_f64)
                    })
                    .unwrap_or(0.0);
                let provenance = signal.and_then(|s| s.get("provenance"));
                let components = provenance
                    .and_then(|p| p.get("components"))
                    .and_then(Value::as_array)
                    .map_or_else(
                        || "ea".to_string(),
                        |values| {
                            values
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join("+")
                        },
                    );
                let model = provenance
                    .and_then(|p| p.get("model"))
                    .and_then(|m| m.get("regime_label"))
                    .and_then(Value::as_str);
                let llm = provenance
                    .and_then(|p| p.get("llm"))
                    .and_then(|l| l.get("side"))
                    .and_then(Value::as_str);
                let risk = trace
                    .risk
                    .as_ref()
                    .and_then(|r| r.get("decision"))
                    .and_then(Value::as_str)
                    .unwrap_or("—");
                let rule = trace
                    .risk
                    .as_ref()
                    .and_then(|r| r.get("rule"))
                    .and_then(Value::as_str)
                    .unwrap_or("—");
                let (risk_bg, risk_fg) = match risk {
                    "allow" => (OK, OK_TEXT),
                    "reduce_to" => (WARN, WARN_TEXT),
                    "veto" => (BAD, BAD_TEXT),
                    _ => (MUTED, TEXT_SOFT),
                };

                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(BG))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .child(badge(symbol.to_string(), ACCENT, ACCENT_TEXT, ACCENT))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT))
                            .child(kind.to_string()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_SOFT))
                            .child(format!("conf {confidence:.2}")),
                    )
                    .child(badge(
                        format!("score {components}"),
                        MUTED,
                        TEXT_SOFT,
                        BORDER_STRONG,
                    ))
                    .when_some(model, |d, model| {
                        d.child(badge(format!("regime {model}"), OK, OK_TEXT, OK))
                    })
                    .when_some(llm, |d, llm| {
                        d.child(badge(format!("llm {llm}"), WARN, WARN_TEXT, WARN))
                    })
                    .child(badge(
                        if rule.eq_ignore_ascii_case(risk) || rule.is_empty() {
                            format!("risk {risk}")
                        } else {
                            format!("risk {risk} ({rule})")
                        },
                        risk_bg,
                        risk_fg,
                        risk_bg,
                    ))
                    .child(div().text_xs().text_color(rgb(TEXT_SOFT)).child(format!(
                        "{} order(s) · {} fill(s)",
                        trace.orders.len(),
                        trace.fills.len()
                    )))
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(trace.trace_id.clone()),
                    )
            }));

        section(
            "Recent Decision Traces",
            Some(badge(
                format!("{} trace(s)", self.traces.len()),
                MUTED,
                TEXT_SOFT,
                BORDER_STRONG,
            )),
            rows,
        )
    }

    fn render_controls(&self, _status: Option<&ApiStatus>, cx: &mut Context<Self>) -> gpui::Div {
        let pause = button("pause", "Pause").on_click(cx.listener(|view, _, _, cx| {
            view.run_action(false, cx, |client| {
                Box::pin(async move { client.pause().await.map(|result| result.detail) })
            });
        }));
        let resume = primary_button("resume", "Resume").on_click(cx.listener(|view, _, _, cx| {
            view.run_action(false, cx, |client| {
                Box::pin(async move { client.resume().await.map(|result| result.detail) })
            });
        }));
        let flatten =
            danger_button("flatten", "Flatten all").on_click(cx.listener(|view, _, _, cx| {
                view.run_action(false, cx, |client| {
                    Box::pin(async move { client.flatten().await.map(|result| result.detail) })
                });
            }));

        let masked = if self.armed_token.is_empty() {
            "Click here and type arm token (Ctrl+V to paste)".to_string()
        } else {
            "•".repeat(self.armed_token.chars().count().min(32))
        };
        let token_input = div()
            .id("arm-token-input")
            .track_focus(&self.token_focus)
            .on_key_down(cx.listener(Self::handle_arm_key))
            .on_click(cx.listener(|view, _, window, cx| {
                view.token_focus.focus(window, cx);
                cx.notify();
            }))
            .flex_1()
            .min_w_0()
            .px_3()
            .py_1p5()
            .rounded_md()
            .bg(rgb(BG))
            .border_1()
            .border_color(if self.armed_token.is_empty() {
                rgb(BORDER_STRONG)
            } else {
                rgb(ACCENT)
            })
            .text_sm()
            .text_color(if self.armed_token.is_empty() {
                rgb(MUTED)
            } else {
                rgb(TEXT)
            })
            .child(masked);

        let arm = button("arm", "Arm live").on_click(cx.listener(|view, _, _, cx| {
            let token = view.armed_token.clone();
            if token.is_empty() {
                view.error = Some(
                    "Enter the arm confirmation token before arming live trading.".to_string(),
                );
                cx.notify();
                return;
            }
            view.run_action(true, cx, move |client| {
                let token = token.clone();
                Box::pin(async move { client.arm_live(&token).await.map(|r| r.detail) })
            });
        }));
        let clear_token = button("clear-token", "Clear").on_click(cx.listener(|view, _, _, cx| {
            view.armed_token.clear();
            cx.notify();
        }));
        let disarm = button("disarm", "Disarm").on_click(cx.listener(|view, _, _, cx| {
            view.run_action(false, cx, |client| {
                Box::pin(async move { client.disarm_live().await.map(|r| r.detail) })
            });
        }));

        let pipeline_card = section(
            "Pipeline & Live-Arm Controls",
            None,
            div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .flex_wrap()
                        .child(pause)
                        .child(resume)
                        .child(flatten)
                        .child(div().flex_1())
                        .child(disarm),
                )
                .child(
                    div()
                        .flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(token_input)
                        .child(clear_token)
                        .child(arm),
                )
                .child(
                    div().w_full().min_w_0().text_xs().text_color(rgb(MUTED)).child(
                        "Pause stops new entries. Flatten closes every tracked position and pauses. \
                         Live arming requires mode = \"live\", an authenticated MT5 bridge peer, and the arm token.",
                    ),
                ),
        );

        let risk_card = if let Some(cfg) = &self.parsed_config {
            let steppers = div()
                .flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .gap_2p5()
                .child(Self::risk_stepper(
                    "min_confidence",
                    "Min Confidence",
                    format!("{:.2}", cfg.min_confidence),
                    (cfg.min_confidence - 0.05).max(0.0),
                    (cfg.min_confidence + 0.05).min(1.0),
                    |v| RiskConfigPatch {
                        min_confidence: Some(round2(v)),
                        ..Default::default()
                    },
                    cx,
                ))
                .child(Self::risk_stepper(
                    "max_order_lots",
                    "Max Order Lots",
                    format!("{:.2}", cfg.max_order_lots),
                    (cfg.max_order_lots - 0.25).max(0.1),
                    cfg.max_order_lots + 0.25,
                    |v| RiskConfigPatch {
                        max_order_lots: Some(round2(v)),
                        ..Default::default()
                    },
                    cx,
                ))
                .child(Self::risk_stepper(
                    "max_symbol_lots",
                    "Max Symbol Lots",
                    format!("{:.1}", cfg.max_symbol_lots),
                    (cfg.max_symbol_lots - 0.5).max(0.5),
                    cfg.max_symbol_lots + 0.5,
                    |v| RiskConfigPatch {
                        max_symbol_lots: Some(round2(v)),
                        ..Default::default()
                    },
                    cx,
                ))
                .child(Self::risk_stepper(
                    "max_total_lots",
                    "Max Total Lots",
                    format!("{:.1}", cfg.max_total_lots),
                    (cfg.max_total_lots - 1.0).max(1.0),
                    cfg.max_total_lots + 1.0,
                    |v| RiskConfigPatch {
                        max_total_lots: Some(round2(v)),
                        ..Default::default()
                    },
                    cx,
                ))
                .child(Self::risk_stepper(
                    "max_drawdown_pct",
                    "Max Drawdown",
                    format!("{:.2}", cfg.max_drawdown_pct),
                    (cfg.max_drawdown_pct - 0.02).max(0.01),
                    (cfg.max_drawdown_pct + 0.02).min(1.0),
                    |v| RiskConfigPatch {
                        max_drawdown_pct: Some(round2(v)),
                        ..Default::default()
                    },
                    cx,
                ))
                .child(Self::risk_stepper(
                    "max_daily_loss",
                    "Max Daily Loss",
                    format!("{:.0}", cfg.max_daily_loss),
                    (cfg.max_daily_loss - 500.0).max(100.0),
                    cfg.max_daily_loss + 500.0,
                    |v| RiskConfigPatch {
                        max_daily_loss: Some(v.round()),
                        ..Default::default()
                    },
                    cx,
                ))
                .child(Self::risk_int_stepper(
                    "max_orders_per_window",
                    "Max Orders / Window",
                    cfg.max_orders_per_window,
                    5,
                    cx,
                ));

            section(
                "Risk Engine Limits",
                Some(badge("vetoes absolute", OK, OK_TEXT, OK)),
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(steppers)
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child("Adjustments are validated server-side, applied immediately, and recorded in arm_events."),
                    ),
            )
        } else {
            section(
                "Risk Engine Limits",
                None,
                div()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child(if self.config_json.is_empty() {
                        "Loading configuration…".to_string()
                    } else {
                        self.config_json.clone()
                    }),
            )
        };

        let runtime_card = self.parsed_config.as_ref().map(|cfg| {
            let mode_badge = badge(
                format!("{} · {}", cfg.mode, cfg.arm_state),
                if cfg.arm_state == "armed" { BAD } else { WARN },
                if cfg.arm_state == "armed" {
                    BAD_TEXT
                } else {
                    WARN_TEXT
                },
                if cfg.arm_state == "armed" { BAD } else { WARN },
            );
            let kv = |label: &'static str, value: String, sub: String| {
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(195.))
                    .gap_1()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(BG))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(MUTED))
                            .child(label.to_uppercase()),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(TEXT))
                            .child(value),
                    )
                    .child(div().text_xs().text_color(rgb(TEXT_SOFT)).child(sub))
            };
            section(
                "Effective Runtime Configuration",
                Some(mode_badge),
                div()
                    .flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .gap_2p5()
                    .child(kv(
                        "MT5 Bridge",
                        if cfg.bridge_enabled {
                            "Enabled".to_string()
                        } else {
                            "Disabled".to_string()
                        },
                        format!("bind {}", cfg.bridge_bind),
                    ))
                    .child(kv(
                        "Decision / ONNX",
                        if cfg.decision_enabled {
                            if cfg.model_loaded {
                                "Model loaded".to_string()
                            } else {
                                "Heuristic fallback".to_string()
                            }
                        } else {
                            "Disabled".to_string()
                        },
                        format!("dir {}", cfg.models_dir),
                    ))
                    .child(kv(
                        "LLM Sidecar",
                        if cfg.llm_enabled {
                            cfg.llm_provider.clone()
                        } else {
                            "Disabled".to_string()
                        },
                        format!("provider {}", cfg.llm_provider),
                    )),
            )
        });

        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap_4()
            .child(pipeline_card)
            .child(risk_card)
            .when_some(runtime_card, gpui::ParentElement::child)
    }

    #[allow(clippy::too_many_arguments)]
    fn risk_stepper(
        id: &'static str,
        label: &'static str,
        display: String,
        dec_val: f64,
        inc_val: f64,
        build: impl Fn(f64) -> RiskConfigPatch + Copy + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let dec = button(format!("{id}-dec"), "−").on_click(cx.listener(move |view, _, _, cx| {
            view.patch_risk(build(dec_val), label, cx);
        }));
        let inc = button(format!("{id}-inc"), "+").on_click(cx.listener(move |view, _, _, cx| {
            view.patch_risk(build(inc_val), label, cx);
        }));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .min_w(px(185.))
            .p_3()
            .rounded_md()
            .bg(rgb(BG))
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(MUTED))
                    .child(label.to_uppercase()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(dec)
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(TEXT))
                            .child(display),
                    )
                    .child(inc),
            )
    }

    fn risk_int_stepper(
        id: &'static str,
        label: &'static str,
        current: u32,
        step: u32,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let dec_val = current.saturating_sub(step).max(1);
        let inc_val = current.saturating_add(step);
        let dec = button(format!("{id}-dec"), "−").on_click(cx.listener(move |view, _, _, cx| {
            view.patch_risk(
                RiskConfigPatch {
                    max_orders_per_window: Some(dec_val),
                    ..Default::default()
                },
                label,
                cx,
            );
        }));
        let inc = button(format!("{id}-inc"), "+").on_click(cx.listener(move |view, _, _, cx| {
            view.patch_risk(
                RiskConfigPatch {
                    max_orders_per_window: Some(inc_val),
                    ..Default::default()
                },
                label,
                cx,
            );
        }));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .min_w(px(185.))
            .p_3()
            .rounded_md()
            .bg(rgb(BG))
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(MUTED))
                    .child(label.to_uppercase()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(dec)
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(TEXT))
                            .child(current.to_string()),
                    )
                    .child(inc),
            )
    }
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn position_row(position: &PositionView) -> gpui::Div {
    let is_buy = position.side == "buy";
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .px_3()
        .py_2()
        .rounded_md()
        .bg(rgb(BG))
        .border_1()
        .border_color(rgb(BORDER))
        .text_sm()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(TEXT))
                        .child(position.symbol.clone()),
                )
                .child(badge(
                    position.side.clone(),
                    if is_buy { OK } else { BAD },
                    if is_buy { OK_TEXT } else { BAD_TEXT },
                    if is_buy { OK } else { BAD },
                )),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .text_xs()
                .text_color(rgb(TEXT_SOFT))
                .child(format!(
                    "{:.2} lots @ {:.5}",
                    position.volume, position.avg_price
                ))
                .when_some(position.sl, |d, sl| d.child(format!("SL {sl:.5}")))
                .when_some(position.tp, |d, tp| d.child(format!("TP {tp:.5}"))),
        )
}

/// Runs the desktop app in-process or connected to a daemon.
///
/// # Errors
/// Returns an error when the Tokio runtime or client cannot be built, or the
/// window cannot open.
pub fn run(config_path: &std::path::Path, connect: Option<&str>) -> anyhow::Result<()> {
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?,
    );
    let client = build_client(config_path, connect)?;
    let outcome: std::rc::Rc<std::cell::RefCell<Option<anyhow::Result<()>>>> =
        std::rc::Rc::new(std::cell::RefCell::new(None));
    let outcome_for_run = outcome.clone();
    application().run(move |cx: &mut App| {
        let rt = Arc::clone(&rt);
        let client = Arc::clone(&client);
        let bounds = Bounds::centered(None, size(px(1180.), px(780.)), cx);
        let outcome_for_window = outcome_for_run.clone();
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(860.), px(600.))),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("Aegis-MT Desktop".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |_window, cx| {
                cx.new(|cx| AegisView::new(Arc::clone(&rt), Arc::clone(&client), cx))
            },
        );
        cx.spawn(async move |cx| match opening.await {
            Ok(_) => {
                cx.update(|cx| cx.activate(true));
                *outcome_for_window.borrow_mut() = Some(Ok(()));
            }
            Err(error) => {
                *outcome_for_window.borrow_mut() = Some(Err(error));
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
    match outcome.borrow_mut().take() {
        Some(result) => result,
        None => anyhow::bail!("the desktop window was closed before it opened"),
    }
}
