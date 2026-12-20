# Bridge protocol (M2 contract)

This document specifies the wire protocol between `botd` and the MetaTrader 5
Expert Advisor. The framing and authentication primitives are implemented and
tested in M1 (`crates/mt5-gateway/src/codec.rs` and `auth.rs`); the listener
and the EA client land in M2.

## Topology

MQL5 supports **client sockets only** — `SocketConnect` dials out, and there is
no listen/accept. The topology follows from that:

```
                    ┌──────────────────────────┐
   MT5 EA  ────────▶│  botd  bridge listener   │────▶ execution venue
   (dials out)      └──────────────────────────┘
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
never written to disk in the clear.

### Per-frame MAC

Every frame after the handshake carries a MAC:

```
mac = HMAC-SHA256(frame_key, seq || ts || payload)
```

with `seq` as 8 big-endian bytes, `ts` as 8 big-endian bytes, and `payload`
as the raw envelope bytes. The MAC covers the length prefix too, so a length
change is detected as well.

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

## Message types

M2 will define these payloads. The framing and authentication around them are
already fixed.

| Direction | Message | Payload |
| --- | --- | --- |
| botd → EA | `tick` | symbol, bid, ask, volume, server time |
| botd → EA | `bar` | symbol, OHLC, volume, period, server time |
| botd → EA | `order_update` | order id, symbol, side, volume, price, state |
| botd → EA | `account` | balance, equity, margin, free margin |
| EA → botd | `signal` | symbol, kind, confidence, optional SL/TP, rationale |
| EA → botd | `heartbeat` | EA liveness |
| both | `error` | code, message |

The EA's outbound messages are the *candidate* direction. The EA never sees
order objects, account credentials, or raw backend handles — it emits signals,
and the daemon's arbiter and risk engine decide what becomes an order. That
rule is enforced in M1 by the type system (`Signal` has no order fields) and
by the sandbox, which exposes no backend handle.

## M2 validation checklist

- Confirm the broker's `SocketConnect` allowlist behaviour on a demo account.
- Confirm the tunnel (WireGuard or stunnel) survives a reconnect.
- Measure the round-trip latency added by the tunnel.
- Confirm the MQ5 client matches the golden frame vectors byte for byte.
- Confirm replay recording writes the `ticks` table in the expected order.
