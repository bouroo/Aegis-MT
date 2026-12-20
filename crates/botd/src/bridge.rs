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
//!   an order.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use mt5_gateway::bridge::{
    BridgeConnection, BridgeError, BridgeListener, BridgeMessage, BridgeSignal,
};
use tokio::net::TcpStream;

use crate::config::BridgeConfig;
use crate::service::Daemon;

/// An idle bridge peer receives a `Heartbeat` after this long without traffic.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);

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
                let serve = serve_peer(Arc::clone(&daemon), peer.identity.client_id, connection);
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

/// Serves one authenticated peer until it disconnects or a protocol error occurs.
async fn serve_peer(
    daemon: Arc<Daemon>,
    client_id: String,
    mut connection: BridgeConnection<TcpStream>,
) {
    loop {
        let received = tokio::select! {
            message = connection.recv() => message,
            () = tokio::time::sleep(HEARTBEAT_INTERVAL) => {
                if let Err(e) = connection.send(&BridgeMessage::Heartbeat).await {
                    tracing::warn!(error = %e, "bridge heartbeat failed");
                    return;
                }
                continue;
            }
        };
        let message = match received {
            Ok(message) => message,
            Err(e) => {
                tracing::warn!(client = %client_id, error = %e, "bridge peer disconnected");
                return;
            }
        };
        if let Err(e) = handle_peer_message(&daemon, &client_id, message).await {
            tracing::warn!(client = %client_id, error = %e, "bridge peer message rejected");
            connection
                .close_with_error("protocol", &e.to_string())
                .await;
            return;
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
            tracing::debug!(client = %client_id, "bridge bar has no handler in M2");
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
        BridgeMessage::Hello(_)
        | BridgeMessage::HelloAck(_)
        | BridgeMessage::Challenge(_)
        | BridgeMessage::ChallengeResponse(_)
        | BridgeMessage::Ready
        | BridgeMessage::Reject(_) => Err(BridgeError::Protocol(
            "post-handshake message was a handshake message".into(),
        )),
        BridgeMessage::OrderUpdate(_) | BridgeMessage::Account(_) => {
            tracing::debug!(client = %client_id, "bridge message has no daemon handler in M2");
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
