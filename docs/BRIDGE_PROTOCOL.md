# Bridge protocol (M2 contract, version 2)

This document specifies the wire protocol between `botd` and the MetaTrader 5
Expert Advisor. The framing and authentication primitives live in
`crates/mt5-gateway/src/codec.rs` and `auth.rs`; the authenticated listener and
bridge runtime live in `crates/mt5-gateway/src/bridge/` and
`crates/botd/src/bridge.rs`, and the outbound client is
`mq5/AegisBridge.mq5`.

Protocol version `2` appends live execution messages to the v1 wire format.
Existing variants `0..=12` keep their indices and payload layouts; the new
variants are `OrderRequest` (`13`) and `OrderResult` (`14`).

## Topology

MQL5 supports **client sockets only** — `SocketConnect` dials out, and there is
no listen/accept. The topology follows from that:

```
                    ┌──────────────────────────┐
   MT5 terminal/EA ─│  botd  bridge listener   │──▶ arbiter/risk/audit
   (dials out)      └──────────────────────────┘
          ▲                                         │
          └──────── approved OrderRequest ──────────┘
                    and terminal OrderResult
```

The EA connects *outbound* to the daemon. That works from a VPS, from Wine,
and from behind NAT, without inbound firewall rules on the trading machine.

## Framing

A frame is a 4-byte big-endian length prefix followed by a postcard-encoded
envelope:

```
+--------+--------+--------+--------+----------------------------+
|            length (u32, BE)     |   postcard envelope        |
+--------+--------+--------+--------+----------------------------+
         \_____ length bytes _____/  \_____ envelope bytes _____/
```

The length prefix covers the encoded envelope only, never itself.

The envelope is:

| Field | Type | Meaning |
| --- | --- | --- |
| `seq` | `u64` | Monotonic per-connection sequence number |
| `ts` | `i64` | Sender timestamp, milliseconds since the Unix epoch |
| `payload` | `bytes` | The message body, encoded by the message layer |

The maximum accepted envelope is 1 MiB (`MAX_FRAME_BYTES`). A larger length
prefix is a protocol error and closes the connection — a peer must not be able
to make the daemon allocate an arbitrary buffer.

### Worked example

The empty envelope (`seq = 0`, `ts = 0`, no payload) encodes to three bytes
under postcard — a varint `seq`, a varint `ts`, and a varint length for the
empty payload:

```
00 00 00 03 00 00 00
└─ length ─┘ └─ envelope ─┘
```

`crates/mt5-gateway/src/tests.rs` pins this as a golden vector, so the MQ5
client can be written against a byte-exact expectation.

## Authentication

MQL5's `SocketConnect` is **raw TCP without TLS**. The bridge therefore
authenticates with HMAC-SHA256:

### Handshake

```
botd  → EA    hello        (protocol version, capabilities)
EA    → botd  hello_ack    (client id, EA version)
botd  → EA    challenge    (16-byte random nonce)
EA    → botd  response     (HMAC-SHA256(session_key, nonce))
botd  → EA    ready        (or "reject")
```

`session_key` and `frame_key` are 32-byte keys, provisioned out of band and
never written to disk in the clear. `botd` reads them from
`AEGIS_BRIDGE_SESSION_KEY` and `AEGIS_BRIDGE_FRAME_KEY` (64 hex chars each);
the EA receives them as chart inputs and does not persist them itself.

`Ready` is authenticated with the frame MAC. The client verifies it before
trusting the connection, so both sides prove possession of the frame key.

### Per-frame MAC

Every frame after the handshake is on the wire as:

```
+--------+--------------------------+------------------+
| length |    postcard envelope     |  MAC (32 bytes)  |
| u32 BE | seq, ts, payload: Vec<u8>|  HMAC-SHA256     |
+--------+--------------------------+------------------+
```

```
mac = HMAC-SHA256(frame_key, seq_be64 || ts_be64 || wire_frame)
```

where `wire_frame` is the 4-byte length prefix followed by the envelope bytes
(not including the MAC). The MAC therefore covers the length prefix as well as
the envelope, so any length or content change is detected.

Message payloads are postcard-encoded `BridgeMessage` values. Postcard uses
unsigned LEB128 varints, zigzag for signed integers (including `ts`), raw
little-endian IEEE-754 for `f64`, and length-prefixed UTF-8 for strings.
Variant indices are pinned and covered by golden vectors in
`crates/mt5-gateway/src/bridge/tests.rs`:

| Index | Variant | Direction |
| --- | --- | --- |
| 0 | `Hello` | botd → EA: `protocol_version: u16`, `capabilities: u32` |
| 1 | `HelloAck` | EA → botd: `client_id`, `ea_version` |
| 2 | `Challenge` | botd → EA: `nonce: [u8; 16]` |
| 3 | `ChallengeResponse` | EA → botd: `mac: [u8; 32]` |
| 4 | `Ready` | botd → EA (unit) |
| 5 | `Reject` | botd → EA: `reason` |
| 6 | `Tick` | both: `ts: i64`, `symbol`, `bid`, `ask`, `volume` |
| 7 | `Bar` | botd → EA: OHLC + `volume` |
| 8 | `OrderUpdate` | botd → EA: order id, symbol, side, volume, price, state |
| 9 | `Account` | botd → EA: balance, equity, margin, free margin |
| 10 | `Signal` | EA → botd: symbol, kind, confidence, optional SL/TP/rationale |
| 11 | `Heartbeat` | both (unit) |
| 12 | `Error` | both: `code`, `message` |
| 13 | `OrderRequest` | botd → EA: approved live order (id, symbol, side, volume, type, price, SL/TP, strategy, rationale) |
| 14 | `OrderResult` | EA → botd: terminal execution result (id, status, fill price/volume, error, timestamp) |

`DEFAULT_CAPABILITIES` is now `0x71`: ticks, candidate signals, heartbeats, and
live order execution (`CAP_LIVE_ORDERS = 1 << 6`). Bars, order updates, and
account snapshots still have wire types but no daemon handler. An EA that does
not implement protocol `2` is rejected during the handshake before any live
order can be sent.

Verification is constant-time. `crates/mt5-gateway/src/auth.rs` provides
`verify_frame_mac` and `verify_challenge_response`, both of which compare in
constant time and are covered by tests that mutate each field in turn.

### What this does and does not give you

| Property | Provided |
| --- | --- |
| Authentication | yes — only a holder of the key can complete the handshake |
| Integrity | yes — a modified frame fails its MAC |
| Replay protection | partial — `seq` is checked for monotonicity per connection |
| Confidentiality | **no** — the payload is readable on the wire |

**Confidentiality requires a tunnel.** Run the bridge over WireGuard or
stunnel, or accept that an on-path observer can read the payload. This is a
known limitation, not an oversight; M2's validation checklist includes
confirming the broker's `SocketConnect` allowlist behaviour and documenting
the recommended tunnel.

## Message types and daemon behaviour

The daemon handles, from an authenticated peer:

- `Tick` — published to the active backend for pricing, run through loaded EAs,
  and recorded into the `ticks` table (the replay source) in arrival order.
- `Signal` — priced against the last recorded quote for its symbol and passed
  through the arbiter, risk engine, and dispatch. Attributed to the
  authenticated `client_id`. Dropped, not dispatched, if no quote is known.
- `Heartbeat` — accepted; liveness is the MAC-verified frame itself. The
  daemon sends its own `Heartbeat` after 5 seconds of idle and drops peers that
  produce no valid inbound frame for 30 seconds (the EA likewise reconnects if
  silent for 3× its heartbeat interval).
- `Error` — logged.
- `OrderResult` — correlated by order id with a pending live order; a filled
  result becomes a `Fill`, while a rejection is surfaced to the orchestrator.

In live mode, after the arbiter and risk engine approve an order **and** the
operator has armed the daemon, the daemon sends an `OrderRequest` to the EA and
waits up to 15 seconds for the matching `OrderResult`. Approved opening orders
and risk-reducing close orders (`Exit`/flatten) use the same frame; a close uses
the opposing side and the tracked position volume. If no authenticated peer is
attached, or the bridge link drops while an order is pending, the order is
unavailable and no fill is recorded. The EA executes only the instruction it
receives; it never creates an order from a `Signal`.

Handshake failures and frame/MAC/sequence violations close only that peer; the
listener keeps accepting. One peer is served at a time; the next authenticates
after the previous disconnects.

## M2 validation checklist

Covered by automated tests in this repository:

- [x] MQ5 client encoders match the golden message/frame/MAC vectors byte for
  byte (`golden_mq5_*` tests in `crates/mt5-gateway/src/bridge/tests.rs`).
- [x] Replay recording writes the `ticks` table in arrival order
  (`bridge_tick_is_recorded_and_a_later_replay_uses_it` in
  `crates/botd/tests/bridge_e2e.rs`).
- [x] Handshake, MAC, replay-sequence, oversized-frame, and unauthenticated
  peer rejection (`crates/mt5-gateway/src/bridge/tests.rs`,
  `crates/botd/tests/bridge_e2e.rs`).
- [x] The MQ5 client's encoder order matches the golden bytes by inspection;
  `mq5/AegisBridge.mq5` cannot be compiled in CI (no MetaTrader 5 terminal).
- [x] Live order round-trip: an armed daemon sends `OrderRequest` over an
  authenticated TCP peer, the peer replies `OrderResult(Filled)`, and the
  daemon records the order, fill, and position
  (`live_bridge_order_round_trips_through_the_ea` in
  `crates/botd/tests/bridge_e2e.rs`).
- [x] A disarmed live daemon sends no `OrderRequest` and audits
  `live_not_armed` (`live_bridge_refuses_orders_while_disarmed`).
- [x] Live backend fail-closed and fill-validation unit tests
  (`crates/mt5-gateway/src/live.rs`).

Requires a live MT5 demo terminal (not available in CI):

- [ ] Confirm the broker's `SocketConnect` allowlist behaviour on a demo account.
- [ ] Confirm the tunnel (WireGuard or stunnel) survives a reconnect.
- [ ] Measure the round-trip latency added by the tunnel.
- [ ] Run `mq5/AegisBridge.mq5` against `botd` on a demo account and confirm
  `botctl status` and the audit tables show the bridge's ticks, signals, live
  order requests, and fills.
- [ ] Confirm the EA's broker-specific `OrderSend` filling mode and symbol
  suffix behavior. The EA currently implements market orders only and rejects
  other order types with an `OrderResult(Rejected)`.
