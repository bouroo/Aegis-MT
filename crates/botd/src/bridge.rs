//! The M2 MT5 bridge runtime.
//!
//! The daemon hosts an authenticated TCP listener and the MQ5 EA dials out
//! (`SocketConnect` is client-only in MQL5). The transport and handshake live in
//! `mt5-gateway`; this module owns the daemon-side policy:
//!
//! - one peer session at a time, served to completion before the next accept;
//! - bridge ticks enter the same pipeline as recorded or replayed ticks, and
//!   are written to the `ticks` table so a later session can replay them;
//! - bridge signals go through the arbiter and risk engine, never directly to
//!   an order;
//! - live orders go out as authenticated `OrderRequest` frames and complete
//!   only when the EA answers with `OrderResult`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use mt5_gateway::backend::BackendError;
use mt5_gateway::bridge::{
    BridgeConnection, BridgeError, BridgeListener, BridgeMessage, BridgeOrderRequest,
    BridgeOrderResult, BridgeSignal,
};
use mt5_gateway::live::{LiveExecutor, LiveExecutorHealth};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};

use crate::config::BridgeConfig;
use crate::service::Daemon;

/// An idle bridge peer receives a `Heartbeat` after this long without traffic.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);

/// A bridge peer that produces no valid inbound frame for this long is dropped
/// so a reconnecting EA is not blocked behind a half-open socket.
pub const PEER_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a live order waits for the EA's terminal `OrderResult`.
pub const ORDER_RESPONSE_TIMEOUT: Duration = Duration::from_secs(15);

/// Shared link between the daemon's live backend and the authenticated peer.
#[derive(Clone, Default)]
pub struct BridgeLiveExecutor {
    inner: Arc<BridgeLiveInner>,
}

#[derive(Default)]
struct BridgeLiveInner {
    active: Mutex<Option<ActivePeer>>,
    next_generation: AtomicU64,
}

type PendingOrders =
    Arc<Mutex<HashMap<String, oneshot::Sender<Result<BridgeOrderResult, BackendError>>>>>;

struct ActivePeer {
    generation: u64,
    client_id: String,
    outbound: mpsc::UnboundedSender<BridgeMessage>,
    pending: PendingOrders,
}

impl BridgeLiveExecutor {
    /// Builds an initially detached live executor.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches the authenticated peer session that can execute live orders.
    pub fn attach(&self, client_id: String, outbound: mpsc::UnboundedSender<BridgeMessage>) -> u64 {
        let generation = self.inner.next_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let previous = {
            let mut active = self.inner.active.lock().expect("bridge active poisoned");
            active.replace(ActivePeer {
                generation,
                client_id,
                outbound,
                pending,
            })
        };
        if let Some(previous) = previous {
            fail_pending(&previous.pending, "MT5 bridge peer replaced");
        }
        generation
    }

    /// Detaches the peer session, failing any orders still waiting for it.
    pub fn detach(&self, generation: u64) {
        let removed = {
            let mut active = self.inner.active.lock().expect("bridge active poisoned");
            if active
                .as_ref()
                .is_some_and(|peer| peer.generation == generation)
            {
                active.take()
            } else {
                None
            }
        };
        if let Some(peer) = removed {
            fail_pending(&peer.pending, "MT5 bridge peer disconnected");
        }
    }

    /// Completes the pending order matching `result.order_id`, if any.
    pub fn complete_order(&self, result: BridgeOrderResult) -> bool {
        let sender = {
            let active = self.inner.active.lock().expect("bridge active poisoned");
            let Some(peer) = active.as_ref() else {
                return false;
            };
            peer.pending
                .lock()
                .expect("bridge pending poisoned")
                .remove(&result.order_id)
        };
        match sender {
            Some(sender) => sender.send(Ok(result)).is_ok(),
            None => false,
        }
    }
}

fn fail_pending(
    pending: &Mutex<HashMap<String, oneshot::Sender<Result<BridgeOrderResult, BackendError>>>>,
    reason: &str,
) {
    let drained: Vec<_> = pending
        .lock()
        .expect("bridge pending poisoned")
        .drain()
        .map(|(_, sender)| sender)
        .collect();
    for sender in drained {
        let _ = sender.send(Err(BackendError::Unavailable(reason.to_string())));
    }
}

#[async_trait]
impl LiveExecutor for BridgeLiveExecutor {
    async fn execute_order(
        &self,
        request: BridgeOrderRequest,
    ) -> Result<BridgeOrderResult, BackendError> {
        let (outbound, pending) = {
            let active = self.inner.active.lock().expect("bridge active poisoned");
            match active.as_ref() {
                Some(peer) => (peer.outbound.clone(), Arc::clone(&peer.pending)),
                None => {
                    return Err(BackendError::Unavailable(
                        "no authenticated MT5 bridge peer".to_string(),
                    ));
                }
            }
        };

        let order_id = request.order_id.clone();
        let (result_tx, result_rx) = oneshot::channel();
        pending
            .lock()
            .expect("bridge pending poisoned")
            .insert(order_id.clone(), result_tx);
        if outbound.send(BridgeMessage::OrderRequest(request)).is_err() {
            pending
                .lock()
                .expect("bridge pending poisoned")
                .remove(&order_id);
            return Err(BackendError::Unavailable(
                "MT5 bridge peer is gone".to_string(),
            ));
        }

        match tokio::time::timeout(ORDER_RESPONSE_TIMEOUT, result_rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(BackendError::Unavailable(
                "MT5 bridge order response channel closed".to_string(),
            )),
            Err(_) => {
                pending
                    .lock()
                    .expect("bridge pending poisoned")
                    .remove(&order_id);
                Err(BackendError::Unavailable(
                    "timed out waiting for the MT5 order result".to_string(),
                ))
            }
        }
    }

    async fn health(&self) -> LiveExecutorHealth {
        let active = self.inner.active.lock().expect("bridge active poisoned");
        match active.as_ref() {
            Some(peer) => LiveExecutorHealth {
                connected: true,
                detail: format!("MT5 bridge peer {}", peer.client_id),
            },
            None => LiveExecutorHealth {
                connected: false,
                detail: "no authenticated MT5 bridge peer".to_string(),
            },
        }
    }
}

/// Builds the listening bridge from configuration.
///
/// # Errors
/// Returns an error when `[bridge].bind` is invalid or the keys are missing.
pub async fn bind_from_config(config: &BridgeConfig) -> anyhow::Result<BridgeListener> {
    let keys = config.keys()?;
    let addr: SocketAddr = config
        .bind
        .parse()
        .map_err(|e| anyhow::anyhow!("invalid bridge.bind {}: {e}", config.bind))?;
    BridgeListener::bind(addr, keys)
        .await
        .map_err(|e| anyhow::anyhow!("cannot bind the bridge listener: {e}"))
}

/// Serves authenticated bridge peers until `shutdown` resolves.
///
/// Handshake failures are logged and the listener keeps accepting; the daemon
/// must not be knocked over by a probe that does not hold the keys.
pub async fn serve_listener(
    listener: BridgeListener,
    daemon: Arc<Daemon>,
    shutdown: impl std::future::Future<Output = ()> + Send,
) {
    let mut shutdown = std::pin::pin!(shutdown);
    loop {
        let accepted = tokio::select! {
            () = &mut shutdown => break,
            result = listener.accept_tcp() => result,
        };
        let stream = match accepted {
            Ok(stream) => stream,
            Err(e) => {
                tracing::warn!(error = %e, "bridge accept failed");
                continue;
            }
        };
        let keys = listener.keys();
        let handshake = tokio::select! {
            () = &mut shutdown => break,
            result = mt5_gateway::bridge::server_handshake(stream, keys) => result,
        };
        match handshake {
            Ok((peer, connection)) => {
                tracing::info!(
                    client = %peer.identity.client_id,
                    ea_version = %peer.identity.ea_version,
                    "bridge peer authenticated"
                );
                let serve = serve_peer(
                    Arc::clone(&daemon),
                    peer.identity.client_id,
                    connection,
                    Arc::clone(&daemon.bridge_live),
                );
                tokio::pin!(serve);
                tokio::select! {
                    () = &mut shutdown => break,
                    () = &mut serve => {}
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "bridge handshake rejected");
            }
        }
    }
    tracing::info!("bridge listener stopped");
}

/// Detaches a bridge peer from the live executor when the peer future is
/// dropped, including cancellation during daemon shutdown.
struct DetachOnDrop {
    live: Arc<BridgeLiveExecutor>,
    generation: u64,
}

impl Drop for DetachOnDrop {
    fn drop(&mut self) {
        self.live.detach(self.generation);
    }
}

/// Serves one authenticated peer until it disconnects or a protocol error occurs.
async fn serve_peer(
    daemon: Arc<Daemon>,
    client_id: String,
    mut connection: BridgeConnection<TcpStream>,
    live: Arc<BridgeLiveExecutor>,
) {
    let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel::<BridgeMessage>();
    let generation = live.attach(client_id.clone(), outbound_tx);
    let _attachment = DetachOnDrop {
        live: Arc::clone(&live),
        generation,
    };

    // Pipeline work (ticks, signals, scoring) may wait for an MT5
    // `OrderResult`. Run it in a single serial worker so the peer loop can
    // continue draining outbound orders and receiving that result. The worker
    // preserves the peer's message order without blocking the socket loop.
    let (inbound_tx, mut inbound_rx) = mpsc::unbounded_channel::<BridgeMessage>();
    let worker_daemon = Arc::clone(&daemon);
    let worker_client = client_id.clone();
    let worker = async move {
        while let Some(message) = inbound_rx.recv().await {
            handle_peer_message(&worker_daemon, &worker_client, message).await?;
        }
        Ok(())
    };
    tokio::pin!(worker);

    enum Event {
        Received(Result<BridgeMessage, BridgeError>),
        Outbound(Option<BridgeMessage>),
        Heartbeat,
        IdleTimeout,
        Worker(Result<(), BridgeError>),
    }

    let mut last_inbound = tokio::time::Instant::now();

    loop {
        let idle_deadline = last_inbound + PEER_IDLE_TIMEOUT;
        let event = tokio::select! {
            received = connection.recv() => Event::Received(received),
            outbound = outbound_rx.recv() => Event::Outbound(outbound),
            () = tokio::time::sleep(HEARTBEAT_INTERVAL) => Event::Heartbeat,
            () = tokio::time::sleep_until(idle_deadline) => Event::IdleTimeout,
            result = &mut worker => Event::Worker(result),
        };

        match event {
            Event::Outbound(Some(message)) => {
                if let Err(e) = connection.send(&message).await {
                    tracing::warn!(client = %client_id, error = %e, "bridge send failed");
                    break;
                }
            }
            Event::Outbound(None) | Event::Worker(Ok(())) => break,
            Event::Heartbeat => {
                if let Err(e) = connection.send(&BridgeMessage::Heartbeat).await {
                    tracing::warn!(client = %client_id, error = %e, "bridge heartbeat failed");
                    break;
                }
            }
            Event::IdleTimeout => {
                tracing::warn!(
                    client = %client_id,
                    timeout_secs = PEER_IDLE_TIMEOUT.as_secs(),
                    "bridge peer idle timeout; disconnecting"
                );
                break;
            }
            Event::Received(Ok(BridgeMessage::OrderResult(result))) => {
                last_inbound = tokio::time::Instant::now();
                if !live.complete_order(result) {
                    tracing::warn!(client = %client_id, "unexpected bridge OrderResult");
                }
            }
            Event::Received(Ok(message)) => {
                last_inbound = tokio::time::Instant::now();
                if inbound_tx.send(message).is_err() {
                    break;
                }
            }
            Event::Received(Err(e)) => {
                tracing::warn!(client = %client_id, error = %e, "bridge peer disconnected");
                break;
            }
            Event::Worker(Err(error)) => {
                tracing::warn!(client = %client_id, error = %error, "bridge peer message rejected");
                connection
                    .close_with_error("protocol", &error.to_string())
                    .await;
                break;
            }
        }
    }
}

/// Routes one message from an authenticated peer.
async fn handle_peer_message(
    daemon: &Daemon,
    client_id: &str,
    message: BridgeMessage,
) -> Result<(), BridgeError> {
    match message {
        BridgeMessage::Tick(tick) => {
            let domain_tick = tick.to_domain();
            if let Err(e) = daemon.ingest_bridge_tick(&domain_tick).await {
                tracing::warn!(error = %e, "bridge tick ingestion failed");
            }
            Ok(())
        }
        BridgeMessage::Signal(signal) => {
            ingest_signal(daemon, client_id, signal).await;
            Ok(())
        }
        BridgeMessage::Heartbeat => Ok(()),
        BridgeMessage::Bar(_) => {
            tracing::debug!(client = %client_id, "bridge bar has no handler");
            Ok(())
        }
        BridgeMessage::Error(error) => {
            tracing::warn!(
                client = %client_id,
                code = %error.code,
                message = %error.message,
                "bridge peer reported an error"
            );
            Ok(())
        }
        BridgeMessage::OrderResult(_) => {
            // Handled in the peer loop so it can complete a pending order.
            tracing::warn!(client = %client_id, "bridge OrderResult reached router");
            Ok(())
        }
        BridgeMessage::Hello(_)
        | BridgeMessage::HelloAck(_)
        | BridgeMessage::Challenge(_)
        | BridgeMessage::ChallengeResponse(_)
        | BridgeMessage::Ready
        | BridgeMessage::Reject(_) => Err(BridgeError::Protocol(
            "post-handshake message was a handshake message".into(),
        )),
        BridgeMessage::OrderRequest(_) => Err(BridgeError::Protocol(
            "OrderRequest is daemon-to-EA only".into(),
        )),
        BridgeMessage::OrderUpdate(_) | BridgeMessage::Account(_) => {
            tracing::debug!(client = %client_id, "bridge message has no daemon handler");
            Ok(())
        }
    }
}

/// Feeds a bridge-emitted signal through the arbiter, risk engine, and dispatch.
///
/// A bridge signal arrives between ticks, so it is evaluated against the last
/// quote recorded for its symbol. The EA never creates an order: only the
/// arbiter and risk engine can turn the candidate into one.
async fn ingest_signal(daemon: &Daemon, client_id: &str, signal: BridgeSignal) {
    let domain_signal = signal.to_domain_signal(client_id);
    let symbol = domain_signal.symbol.clone();
    let Some(tick) = daemon.latest_tick(&symbol) else {
        tracing::warn!(
            client = %client_id,
            symbol = %symbol,
            "bridge signal dropped: no tick recorded for its symbol"
        );
        return;
    };
    let dispatched = daemon
        .orchestrator
        .process_signals(&tick, vec![domain_signal])
        .await;
    tracing::info!(
        client = %client_id,
        symbol = %symbol,
        dispatched = dispatched.len(),
        "bridge signal processed"
    );
}
