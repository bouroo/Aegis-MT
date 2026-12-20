//! The GPUI desktop view.
//!
//! The whole UI is one window with a sidebar of views:
//!
//! - **Status** — mode/arm/paused badges, counters, positions, loaded EAs.
//! - **Chart** — a sparkline of the recent tick series (mid price).
//! - **Traces** — decision traces: signal → risk decision → order → fill, all
//!   joined by trace id, with the scoring provenance the orchestrator wrote.
//! - **Controls** — pause, resume, flatten, arm/disarm, and risk configuration.
//!
//! Every action is dispatched through [`AegisClient`], so the same view works
//! both in-process and connected to a remote daemon.

use std::sync::Arc;

use control_api::model::{PositionView, StatusSnapshot as ApiStatus};
use gpui::{
    App, Bounds, Context, FontWeight, SharedString, Window, WindowBounds, WindowOptions, div,
    prelude::*, px, rgb, size,
};
use gpui_platform::application;

use crate::client::{AegisClient, DecisionTrace, build_client, load_decision_traces};

/// Which view is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Status,
    Chart,
    Traces,
    Controls,
}

/// The desktop app state.
pub struct AegisView {
    client: Arc<dyn AegisClient>,
    label: String,
    tab: Tab,
    status: Option<ApiStatus>,
    ticks: Vec<(i64, f64)>,
    traces: Vec<DecisionTrace>,
    config_json: String,
    error: Option<String>,
    busy: bool,
    armed_token: SharedString,
}

impl AegisView {
    /// Builds the view and loads the first snapshot.
    fn new(client: Arc<dyn AegisClient>, cx: &mut Context<Self>) -> Self {
        let label = client.label();
        let view = Self {
            client,
            label,
            tab: Tab::Status,
            status: None,
            ticks: Vec::new(),
            traces: Vec::new(),
            config_json: String::new(),
            error: None,
            busy: false,
            armed_token: SharedString::from(""),
        };
        view.refresh(cx);
        view
    }

    /// Refreshes status, chart, traces, and config from the client.
    fn refresh(&self, cx: &mut Context<Self>) {
        let client = Arc::clone(&self.client);
        cx.spawn(async move |this, cx| {
            let status = client.status().await;
            let config = client.config_json().await;
            let traces = load_decision_traces(client.as_ref(), 200).await;
            let ticks = remote_ticks(client.as_ref()).await;
            let _ = this.update(cx, |view, cx| {
                match status {
                    Ok(status) => {
                        view.status = Some(status);
                        view.error = None;
                    }
                    Err(error) => view.error = Some(error),
                }
                if let Ok(config) = config {
                    view.config_json = config;
                }
                if let Ok(traces) = traces {
                    view.traces = traces;
                }
                if let Ok(ticks) = ticks {
                    view.ticks = ticks;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_action(
        &self,
        label: &'static str,
        cx: &mut Context<Self>,
        action: impl FnOnce(
            Arc<dyn AegisClient>,
        )
            -> futures_util::future::LocalBoxFuture<'static, Result<String, String>>
        + 'static,
    ) {
        if self.busy {
            return;
        }
        let client = Arc::clone(&self.client);
        let _ = label;
        cx.spawn(async move |this, cx| {
            let _ = this.update(cx, |view, cx| {
                view.busy = true;
                cx.notify();
            });
            let result = action(client).await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                match result {
                    Ok(detail) => {
                        view.error = None;
                        let _ = detail;
                    }
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

async fn remote_ticks(client: &dyn AegisClient) -> Result<Vec<(i64, f64)>, String> {
    let rows = client.audit(Some("ticks"), 300).await?;
    let mut ticks: Vec<(i64, f64)> = rows
        .into_iter()
        .filter_map(|row| {
            let value: serde_json::Value = serde_json::from_str(&row.json).ok()?;
            let ts = value.get("ts")?.as_i64()?;
            let bid = value.get("bid")?.as_f64()?;
            let ask = value.get("ask")?.as_f64()?;
            Some((ts, f64::midpoint(bid, ask)))
        })
        .collect();
    ticks.sort_by_key(|(ts, _)| *ts);
    Ok(ticks)
}

fn badge(text: impl Into<String>, color: u32) -> gpui::Div {
    div()
        .px_2()
        .py_0p5()
        .rounded_sm()
        .bg(rgb(color))
        .text_xs()
        .text_color(rgb(0xff_ff_ff))
        .child(text.into())
}

fn button(id: &'static str, label: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(rgb(0xd0_d7_df))
        .bg(rgb(0xff_ff_ff))
        .child(label)
}

impl Render for AegisView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.status.clone();
        let tab = self.tab;
        let error = self.error.clone();
        let busy = self.busy;

        let nav = div()
            .flex()
            .flex_col()
            .gap_1()
            .w(px(180.))
            .p_3()
            .bg(rgb(0x1c_23_30))
            .text_color(rgb(0xf4_f5_f7))
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::BOLD)
                    .child("AEGIS-MT"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x9a_a7_b8))
                    .child(self.label.clone()),
            )
            .children(
                [
                    (Tab::Status, "Status"),
                    (Tab::Chart, "Chart"),
                    (Tab::Traces, "Decision traces"),
                    (Tab::Controls, "Controls"),
                ]
                .into_iter()
                .map(|(kind, name)| {
                    let selected = tab == kind;
                    div()
                        .id(SharedString::from(format!("tab-{name}")))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .when(selected, |d| d.bg(rgb(0x2f_3a_4c)))
                        .child(name)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.tab = kind;
                            view.refresh(cx);
                            cx.notify();
                        }))
                }),
            );

        let header = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::BOLD)
                    .child(match tab {
                        Tab::Status => "Status",
                        Tab::Chart => "Price chart",
                        Tab::Traces => "Decision traces",
                        Tab::Controls => "Controls",
                    }),
            )
            .when_some(status.as_ref(), |d, status| {
                d.child(badge(status.mode.to_string(), 0x3b_82_f6))
                    .child(badge(
                        status.arm_state.to_string(),
                        if status.arm_state == control_api::model::ArmStateSnapshot::Armed {
                            0x9a_67_00
                        } else {
                            0x64_70_84
                        },
                    ))
                    .child(badge(
                        if status.paused { "paused" } else { "running" },
                        if status.paused {
                            0x9a_67_00
                        } else {
                            0x1a_7f_37
                        },
                    ))
                    .child(badge(format!("v{}", status.version), 0x64_70_84))
            });

        let content = match tab {
            Tab::Status => Self::render_status(status.as_ref()),
            Tab::Chart => self.render_chart(),
            Tab::Traces => self.render_traces(),
            Tab::Controls => self.render_controls(status.as_ref(), cx),
        };

        let error_bar = div()
            .when_some(error, |d, error| {
                d.child(
                    div()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(rgb(0xfd_e8_ea))
                        .text_color(rgb(0xcf_22_2e))
                        .child(error),
                )
            })
            .when(busy, |d| {
                d.child(
                    div()
                        .text_sm()
                        .text_color(rgb(0x64_70_84))
                        .child("Working…"),
                )
            });

        div()
            .flex()
            .size_full()
            .bg(rgb(0xf4_f5_f7))
            .text_color(rgb(0x1c_23_30))
            .child(nav)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .gap_3()
                    .p_5()
                    .child(header)
                    .child(error_bar)
                    .child(content),
            )
    }
}

impl AegisView {
    fn render_status(status: Option<&ApiStatus>) -> gpui::Div {
        let Some(status) = status else {
            return div().child("Connecting…");
        };
        let metrics = div().flex().flex_wrap().gap_3().children(
            [
                ("Equity", format!("{:.2}", status.equity)),
                ("Ticks", status.tick_count.to_string()),
                ("Signals", status.signal_count.to_string()),
                ("Orders", status.order_count.to_string()),
                ("Fills", status.fill_count.to_string()),
                ("Vetoes", status.veto_count.to_string()),
                ("Backend", status.backend.clone()),
                ("Uptime", format!("{}s", status.uptime_ms / 1000)),
            ]
            .into_iter()
            .map(|(label, value)| metric_card(label, value)),
        );

        let positions = if status.positions.is_empty() {
            div()
                .text_color(rgb(0x64_70_84))
                .child("No open positions.")
        } else {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .children(status.positions.iter().map(position_row))
        };

        let eas = if status.loaded_eas.is_empty() {
            div()
                .text_color(rgb(0x64_70_84))
                .child("No strategies loaded.")
        } else {
            div().flex().gap_2().children(
                status
                    .loaded_eas
                    .iter()
                    .map(|name| badge(name.clone(), 0x64_70_84)),
            )
        };

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(metrics)
            .child(section("Open positions", positions))
            .child(section("Loaded strategies", eas))
    }

    fn render_chart(&self) -> gpui::Div {
        let width = 720.0_f32;
        let height = 240.0_f32;
        let points = &self.ticks;
        let chart_children: Vec<gpui::Div> = if points.is_empty() {
            vec![
                div()
                    .text_color(rgb(0x64_70_84))
                    .child("No ticks recorded yet. Bridge ticks or replay ticks appear here."),
            ]
        } else {
            let min = points.iter().map(|(_, p)| *p).fold(f64::INFINITY, f64::min);
            let max = points
                .iter()
                .map(|(_, p)| *p)
                .fold(f64::NEG_INFINITY, f64::max);
            let span = (max - min).max(1e-9);
            let min_ts = points.first().map_or(0, |(ts, _)| *ts);
            let max_ts = points.last().map_or(1, |(ts, _)| *ts);
            let span_ts = (max_ts - min_ts).max(1);
            let step = (width / points.len().max(1) as f32).max(2.0);
            points
                .iter()
                .map(|(ts, price)| {
                    let x = ((*ts - min_ts) as f64 / span_ts as f64 * f64::from(width)) as f32;
                    let y = (f64::from(height)
                        - ((*price - min) / span) * f64::from(height - 20.0)
                        - 10.0) as f32;
                    div()
                        .absolute()
                        .left(px(x - step / 2.0))
                        .top(px(y - 2.0))
                        .w(px(step))
                        .h(px(4.0))
                        .bg(rgb(0x1f_6f_eb))
                })
                .collect::<Vec<_>>()
        };

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .relative()
                    .w(px(width))
                    .h(px(height))
                    .bg(rgb(0xff_ff_ff))
                    .border_1()
                    .border_color(rgb(0xd9_dd_e3))
                    .rounded_md()
                    .children(chart_children),
            )
            .child(div().text_sm().text_color(rgb(0x64_70_84)).child(format!(
                    "{} tick points · latest mid {}",
                    points.len(),
                    points
                        .last()
                        .map_or_else(|| "—".to_string(), |(_, p)| format!("{p:.5}"))
                )))
    }

    fn render_traces(&self) -> gpui::Div {
        if self.traces.is_empty() {
            return div()
                .text_color(rgb(0x64_70_84))
                .child("No decision traces yet. Signals recorded by the daemon appear here with their risk verdict and fills.");
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .children(self.traces.iter().take(20).map(|trace| {
                let signal = trace.signal.as_ref();
                let symbol = signal
                    .and_then(|s| s.get("symbol"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("—");
                let kind = signal
                    .and_then(|s| s.get("kind"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("—");
                let confidence = signal
                    .and_then(|s| s.get("effective_confidence"))
                    .and_then(serde_json::Value::as_f64)
                    .or_else(|| {
                        signal
                            .and_then(|s| s.get("confidence"))
                            .and_then(serde_json::Value::as_f64)
                    })
                    .unwrap_or(0.0);
                let provenance = signal.and_then(|s| s.get("provenance"));
                let components = provenance
                    .and_then(|p| p.get("components"))
                    .and_then(|v| v.as_array())
                    .map_or_else(
                        || "ea".to_string(),
                        |values| {
                            values
                                .iter()
                                .filter_map(|v| v.as_str())
                                .collect::<Vec<_>>()
                                .join("+")
                        },
                    );
                let model = provenance
                    .and_then(|p| p.get("model"))
                    .and_then(|m| m.get("regime_label"))
                    .and_then(|v| v.as_str());
                let llm = provenance
                    .and_then(|p| p.get("llm"))
                    .and_then(|l| l.get("side"))
                    .and_then(|v| v.as_str());
                let risk = trace
                    .risk
                    .as_ref()
                    .and_then(|r| r.get("decision"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("—");
                let rule = trace
                    .risk
                    .as_ref()
                    .and_then(|r| r.get("rule"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("—");
                let order_count = trace.orders.len();
                let fill_count = trace.fills.len();
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(0xff_ff_ff))
                    .border_1()
                    .border_color(rgb(0xd9_dd_e3))
                    .child(badge(symbol.to_string(), 0x1f_6f_eb))
                    .child(div().font_weight(FontWeight::BOLD).child(kind.to_string()))
                    .child(format!("conf {confidence:.2}"))
                    .child(badge(format!("score {components}"), 0x64_70_84))
                    .when_some(model, |d, model| {
                        d.child(badge(format!("regime {model}"), 0x1a_7f_37))
                    })
                    .when_some(llm, |d, llm| {
                        d.child(badge(format!("llm {llm}"), 0x9a_67_00))
                    })
                    .child(badge(format!("risk {risk} {rule}"), 0x64_70_84))
                    .child(format!("{order_count} order(s) · {fill_count} fill(s)"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x9a_a7_b8))
                            .child(trace.trace_id.clone()),
                    )
            }))
    }

    fn render_controls(&self, status: Option<&ApiStatus>, cx: &mut Context<Self>) -> gpui::Div {
        let _ = status;
        let pause = button("pause", "Pause").on_click(cx.listener(|view, _, _, cx| {
            view.run_action("pause", cx, |client| {
                Box::pin(async move { client.pause().await.map(|result| result.detail) })
            });
        }));
        let resume = button("resume", "Resume").on_click(cx.listener(|view, _, _, cx| {
            view.run_action("resume", cx, |client| {
                Box::pin(async move { client.resume().await.map(|result| result.detail) })
            });
        }));
        let flatten = button("flatten", "Flatten all").on_click(cx.listener(|view, _, _, cx| {
            view.run_action("flatten", cx, |client| {
                Box::pin(async move { client.flatten().await.map(|result| result.detail) })
            });
        }));
        let arm = button("arm", "Arm live").on_click(cx.listener(|view, _, _, cx| {
            let token = view.armed_token.to_string();
            view.run_action("arm", cx, move |client| {
                let token = token.clone();
                Box::pin(async move { client.arm_live(&token).await.map(|r| r.detail) })
            });
        }));
        let disarm = button("disarm", "Disarm").on_click(cx.listener(|view, _, _, cx| {
            view.run_action("disarm", cx, |client| {
                Box::pin(async move { client.disarm_live().await.map(|r| r.detail) })
            });
        }));

        let risk_section = section(
            "Risk configuration",
            div().text_sm().child(if self.config_json.is_empty() {
                "Loading configuration…".to_string()
            } else {
                self.config_json.clone()
            }),
        );

        section(
            "Daemon controls",
            div()
                .flex()
                .gap_2()
                .child(pause)
                .child(resume)
                .child(flatten)
                .child(div().w(px(12.)).child(""))
                .child(arm)
                .child(disarm)
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(0x64_70_84))
                        .child("Live arming uses the confirmation token; without it the daemon stays disarmed."),
                ),
        )
        .child(risk_section)
    }
}

fn metric_card(label: &str, value: String) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .p_3()
        .min_w(px(140.))
        .rounded_md()
        .bg(rgb(0xff_ff_ff))
        .border_1()
        .border_color(rgb(0xd9_dd_e3))
        .child(
            div()
                .text_xs()
                .text_color(rgb(0x64_70_84))
                .child(label.to_uppercase()),
        )
        .child(div().text_lg().font_weight(FontWeight::BOLD).child(value))
}

fn section(title: &str, child: impl IntoElement) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded_md()
        .bg(rgb(0xff_ff_ff))
        .border_1()
        .border_color(rgb(0xd9_dd_e3))
        .child(div().font_weight(FontWeight::BOLD).child(title.to_string()))
        .child(child)
}

fn position_row(position: &PositionView) -> gpui::Div {
    div()
        .flex()
        .gap_3()
        .text_sm()
        .child(badge(position.symbol.clone(), 0x1f_6f_eb))
        .child(format!(
            "{} {:.2} @ {:.5}",
            position.side, position.volume, position.avg_price
        ))
        .when_some(position.sl, |d, sl| d.child(format!("SL {sl}")))
        .when_some(position.tp, |d, tp| d.child(format!("TP {tp}")))
}

/// Runs the desktop app in-process or connected to a daemon.
///
/// # Errors
/// Returns an error when the client cannot be built or the window cannot open.
pub fn run(config_path: &std::path::Path, connect: Option<&str>) -> anyhow::Result<()> {
    let client = build_client(config_path, connect)?;
    let outcome: std::rc::Rc<std::cell::RefCell<Option<anyhow::Result<()>>>> =
        std::rc::Rc::new(std::cell::RefCell::new(None));
    let outcome_for_run = outcome.clone();
    application().run(move |cx: &mut App| {
        let client = Arc::clone(&client);
        let bounds = Bounds::centered(None, size(px(1080.), px(740.)), cx);
        let outcome_for_window = outcome_for_run.clone();
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("Aegis-MT".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |_window, cx| cx.new(|cx| AegisView::new(Arc::clone(&client), cx)),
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
