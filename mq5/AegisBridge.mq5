//+------------------------------------------------------------------+
//|                                                  AegisBridge.mq5 |
//|  MT5 bridge client (M2): dials out to botd, authenticates with    |
//|  HMAC-SHA256, streams ticks, and emits candidate signals.        |
//|                                                                  |
//|  Wire contract: docs/BRIDGE_PROTOCOL.md                          |
//|                                                                  |
//|  Security note: SocketConnect is raw TCP without TLS. Run the    |
//|  bridge over WireGuard or stunnel for confidentiality. The two   |
//|  pre-shared keys below are never written to disk by this EA; set |
//|  them in the chart inputs and keep templates out of VCS.         |
//+------------------------------------------------------------------+
#property copyright "Aegis-MT"
#property link      "https://example.invalid/aegis-mt"
#property version   "1.00"
#property description "Aegis-MT MT5 bridge client (M2)"

// ---- Inputs -------------------------------------------------------------
input string InpHost            = "127.0.0.1";          // botd bridge address
input uint   InpPort            = 8090;                 // botd bridge port
input string InpSessionKeyHex   = "";                   // 64 hex chars: session key
input string InpFrameKeyHex     = "";                   // 64 hex chars: frame key
input string InpClientId        = "AegisBridgeEA";      // client id for HelloAck
input string InpEaVersion       = "1.00";               // EA version for HelloAck
input string InpSymbol           = "EURUSD";            // symbol to stream
input bool   InpEmitSignals     = true;                 // run the sample EMA crossover
input int    InpFastPeriod      = 5;                    // fast EMA period
input int    InpSlowPeriod      = 20;                   // slow EMA period
input double InpConfidence      = 0.8;                  // signal confidence
input int    InpHeartbeatMs     = 5000;                 // heartbeat interval
input bool   InpVerbose         = true;                 // log protocol activity

// ---- Protocol constants -------------------------------------------------
#define BRIDGE_PROTOCOL_VERSION 1
#define BRIDGE_MAX_FRAME_BYTES  1048576
#define MAC_BYTES               32
#define CONNECT_TIMEOUT_MS      3000
#define HANDSHAKE_TIMEOUT_MS    5000
#define RECONNECT_MIN_MS        1000
#define RECONNECT_MAX_MS        30000

// ---- Message variant indices (must match mt5-gateway/src/bridge/message.rs) --
#define MSG_HELLO               0
#define MSG_HELLO_ACK           1
#define MSG_CHALLENGE           2
#define MSG_CHALLENGE_RESPONSE  3
#define MSG_READY               4
#define MSG_REJECT              5
#define MSG_TICK                6
#define MSG_BAR                 7
#define MSG_ORDER_UPDATE        8
#define MSG_ACCOUNT             9
#define MSG_SIGNAL              10
#define MSG_HEARTBEAT           11
#define MSG_ERROR               12

#define SIGNAL_ENTER_LONG       0
#define SIGNAL_ENTER_SHORT      1
#define SIGNAL_EXIT             2

// ---- State --------------------------------------------------------------
int      g_socket = INVALID_HANDLE;
bool     g_ready = false;
ulong    g_send_seq = 1;
ulong    g_last_peer_seq = 0;
ulong    g_next_attempt_ms = 0;
ulong    g_backoff_ms = RECONNECT_MIN_MS;
ulong    g_last_sent_heartbeat_ms = 0;

uchar    g_session_key[32];
uchar    g_frame_key[32];
uchar    g_rxbuf[];

// Sample EMA crossover state.
bool     g_ema_init = false;
double   g_fast_ema = 0.0;
double   g_slow_ema = 0.0;
int      g_obs_count = 0;
double   g_fast_sum = 0.0;
double   g_slow_sum = 0.0;
bool     g_in_position = false;
double   g_fast_prev = 0.0;
double   g_slow_prev = 0.0;

// ---- Utility ------------------------------------------------------------
void log_line(const string text)
  {
   if(InpVerbose)
      Print("[AegisBridge] ", text);
  }

ulong now_ms()
  {
   // TimeGMT is seconds since the Unix epoch; GetTickCount64 adds a monotonic
   // offset for intra-second progress. Only the frame MAC binds the exact value.
   return (ulong)TimeGMT() * 1000 + (GetTickCount64() % 1000);
  }

void buf_push(uchar &buf[], const uchar b)
  {
   int n = ArraySize(buf);
   ArrayResize(buf, n + 1);
   buf[n] = b;
  }

void buf_append(uchar &buf[], const uchar &src[], int count = -1)
  {
   int n = ArraySize(buf);
   int m = (count < 0) ? ArraySize(src) : count;
   if(m <= 0)
      return;
   ArrayResize(buf, n + m);
   ArrayCopy(buf, src, n, 0, m);
  }

void buf_append_u32_be(uchar &buf[], uint v)
  {
   buf_push(buf, (uchar)((v >> 24) & 0xFF));
   buf_push(buf, (uchar)((v >> 16) & 0xFF));
   buf_push(buf, (uchar)((v >> 8) & 0xFF));
   buf_push(buf, (uchar)(v & 0xFF));
  }

void buf_append_u64_be(uchar &buf[], ulong v)
  {
   for(int i = 7; i >= 0; --i)
      buf_push(buf, (uchar)((v >> (i * 8)) & 0xFF));
  }

void buf_append_uvarint(uchar &buf[], ulong v)
  {
   while(v >= 0x80)
     {
      buf_push(buf, (uchar)((v & 0x7F) | 0x80));
      v >>= 7;
     }
   buf_push(buf, (uchar)v);
  }

void buf_append_i64(uchar &buf[], long v)
  {
   ulong u = (ulong)v;
   ulong zz;
   if(v < 0)
      zz = (u << 1) ^ ~((ulong)0);
   else
      zz = u << 1;
   buf_append_uvarint(buf, zz);
  }

struct DoubleBytes
  {
   double v;
  };

void buf_append_f64(uchar &buf[], double v)
  {
   DoubleBytes db;
   db.v = v;
   uchar raw[];
   if(!StructToCharArray(db, raw) || ArraySize(raw) < 8)
      return;
   int n = ArraySize(buf);
   ArrayResize(buf, n + 8);
   for(int i = 0; i < 8; ++i)
      buf[n + i] = raw[i];
  }

void string_to_utf8(const string s, uchar &out[])
  {
   ArrayResize(out, 0);
   if(StringLen(s) == 0)
      return;
   int n = StringToCharArray(s, out, 0, WHOLE_ARRAY, CP_UTF8);
   if(n > 0 && ArraySize(out) >= n && out[n - 1] == 0)
      n--;
   if(n < 0)
      n = 0;
   ArrayResize(out, n);
  }

void buf_append_string(uchar &buf[], const string s)
  {
   uchar bytes[];
   string_to_utf8(s, bytes);
   buf_append_uvarint(buf, (ulong)ArraySize(bytes));
   buf_append(buf, bytes);
  }

void buf_append_bytes(uchar &buf[], const uchar &src[], int count = -1)
  {
   int m = (count < 0) ? ArraySize(src) : count;
   buf_append_uvarint(buf, (ulong)m);
   if(m > 0)
      buf_append(buf, src, m);
  }

void buf_append_opt_f64(uchar &buf[], const bool has, const double v)
  {
   buf_push(buf, has ? 1 : 0);
   if(has)
      buf_append_f64(buf, v);
  }

void buf_append_opt_string(uchar &buf[], const bool has, const string s)
  {
   buf_push(buf, has ? 1 : 0);
   if(has)
      buf_append_string(buf, s);
  }

// ---- Hashing / MAC ------------------------------------------------------
void sha256_bytes(const uchar &data[], uchar &out[])
  {
   uchar key[];
   uchar result[];
   if(!CryptEncode(CRYPT_HASH_SHA256, data, key, result))
     {
      log_line(StringFormat("CryptEncode SHA256 failed: %d", GetLastError()));
      ArrayResize(out, 0);
      return;
     }
   ArrayResize(out, ArraySize(result));
   ArrayCopy(out, result, 0, 0, WHOLE_ARRAY);
  }

void hmac_sha256(const uchar &key[], const uchar &data[], uchar &out[])
  {
   uchar kblock[64];
   ArrayInitialize(kblock, 0);
   int klen = ArraySize(key);
   if(klen > 64)
      klen = 64;
   for(int i = 0; i < klen; ++i)
      kblock[i] = key[i];

   uchar inner[];
   for(int i = 0; i < 64; ++i)
      buf_push(inner, (uchar)(kblock[i] ^ 0x36));
   buf_append(inner, data);

   uchar inner_hash[];
   sha256_bytes(inner, inner_hash);

   uchar outer[];
   for(int i = 0; i < 64; ++i)
      buf_push(outer, (uchar)(kblock[i] ^ 0x5C));
   buf_append(outer, inner_hash);

   sha256_bytes(outer, out);
  }

bool mac_equal(const uchar &a[], const uchar &b[])
  {
   if(ArraySize(a) != ArraySize(b))
      return false;
   uchar diff = 0;
   for(int i = 0; i < ArraySize(a); ++i)
      diff |= (uchar)(a[i] ^ b[i]);
   return diff == 0;
  }

void frame_mac(const uchar &key[], const ulong seq, const long ts, const uchar &wire[], uchar &mac[])
  {
   uchar data[];
   buf_append_u64_be(data, seq);
   buf_append_u64_be(data, (ulong)ts);
   buf_append(data, wire);
   hmac_sha256(key, data, mac);
  }

// ---- Envelope / framing -------------------------------------------------
// Envelope { seq: u64 varint, ts: i64 zigzag varint, payload: Vec<u8> }.
void build_envelope(const ulong seq, const long ts, const uchar &payload[], uchar &envelope[])
  {
   ArrayResize(envelope, 0);
   buf_append_uvarint(envelope, seq);
   buf_append_i64(envelope, ts);
   buf_append_bytes(envelope, payload);
  }

bool read_uvarint(const uchar &data[], int &pos, ulong &out)
  {
   ulong value = 0;
   int shift = 0;
   while(true)
     {
      if(pos >= ArraySize(data) || shift > 63)
         return false;
      uchar b = data[pos++];
      value |= ((ulong)(b & 0x7F)) << shift;
      if((b & 0x80) == 0)
        {
         out = value;
         return true;
        }
      shift += 7;
     }
  }

long zigzag_decode(const ulong zz)
  {
   long v = (long)(zz >> 1);
   if((zz & 1) != 0)
      v = -v - 1;
   return v;
  }

bool read_f64_le(const uchar &data[], int &pos, double &out)
  {
   if(pos + 8 > ArraySize(data))
      return false;
   uchar raw[8];
   for(int i = 0; i < 8; ++i)
      raw[i] = data[pos + i];
   DoubleBytes db;
   if(!CharArrayToStruct(db, raw))
      return false;
   out = db.v;
   pos += 8;
   return true;
  }

bool read_string(const uchar &data[], int &pos, string &out)
  {
   ulong len = 0;
   if(!read_uvarint(data, pos, len))
      return false;
   if(len > (ulong)(ArraySize(data) - pos))
      return false;
   int n = (int)len;
   out = "";
   if(n > 0)
     {
      uchar slice[];
      ArrayResize(slice, n);
      ArrayCopy(slice, data, 0, pos, n);
      out = CharArrayToString(slice, 0, n, CP_UTF8);
      pos += n;
     }
   return true;
  }

bool read_bytes(const uchar &data[], int &pos, uchar &out[])
  {
   ulong len = 0;
   if(!read_uvarint(data, pos, len))
      return false;
   if(len > (ulong)(ArraySize(data) - pos))
      return false;
   int n = (int)len;
   ArrayResize(out, n);
   if(n > 0)
      ArrayCopy(out, data, 0, pos, n);
   pos += n;
   return true;
  }

bool read_opt_f64(const uchar &data[], int &pos, bool &has, double &out)
  {
   if(pos >= ArraySize(data))
      return false;
   uchar tag = data[pos++];
   has = (tag != 0);
   if(!has)
     {
      out = 0.0;
      return true;
     }
   return read_f64_le(data, pos, out);
  }

bool read_opt_string(const uchar &data[], int &pos, bool &has, string &out)
  {
   if(pos >= ArraySize(data))
      return false;
   uchar tag = data[pos++];
   has = (tag != 0);
   if(!has)
     {
      out = "";
      return true;
     }
   return read_string(data, pos, out);
  }

// Decodes the envelope; returns the payload and the parsed sequence/timestamp.
bool decode_envelope(const uchar &envelope[], ulong &seq, long &ts, uchar &payload[])
  {
   int pos = 0;
   if(!read_uvarint(envelope, pos, seq))
      return false;
   ulong zz = 0;
   if(!read_uvarint(envelope, pos, zz))
      return false;
   ts = zigzag_decode(zz);
   if(!read_bytes(envelope, pos, payload))
      return false;
   return pos == ArraySize(envelope);
  }

// ---- Socket I/O ---------------------------------------------------------
bool send_all(const int sock, const uchar &data[])
  {
   int total = ArraySize(data);
   int sent = 0;
   while(sent < total)
     {
      uchar slice[];
      int chunk = total - sent;
      ArrayResize(slice, chunk);
      ArrayCopy(slice, data, 0, sent, chunk);
      int n = SocketSend(sock, slice, chunk);
      if(n <= 0)
         return false;
      sent += n;
     }
   return true;
  }

// Reads exactly n bytes from the socket, waiting up to timeout_ms.
bool read_exact_bytes(const int sock, const int n, uchar &out[], const uint timeout_ms)
  {
   ArrayResize(out, n);
   int got_total = 0;
   ulong deadline = GetTickCount64() + timeout_ms;
   while(got_total < n)
     {
      ulong now = GetTickCount64();
      if(now >= deadline)
         return false;
      int want = n - got_total;
      uint remaining = (uint)(deadline - now);
      uchar chunk[];
      int got = SocketRead(sock, chunk, want, remaining);
      if(got <= 0)
         return false;
      ArrayCopy(out, chunk, got_total, 0, got);
      got_total += got;
      if(!SocketIsConnected(sock))
         return false;
     }
   return true;
  }

// Reads one unauthenticated frame (handshake only) and returns its payload.
bool recv_plain_payload(const int sock, uchar &payload[], const uint timeout_ms)
  {
   uchar prefix[4];
   if(!read_exact_bytes(sock, 4, prefix, timeout_ms))
      return false;
   uint len = ((uint)prefix[0] << 24) | ((uint)prefix[1] << 16) |
              ((uint)prefix[2] << 8) | (uint)prefix[3];
   if(len > BRIDGE_MAX_FRAME_BYTES)
      return false;
   uchar body[];
   if(len > 0 && !read_exact_bytes(sock, (int)len, body, timeout_ms))
      return false;
   ulong seq;
   long ts;
   return decode_envelope(body, seq, ts, payload);
  }

bool send_plain_payload(const int sock, const uchar &payload[])
  {
   uchar envelope[];
   build_envelope(0, (long)now_ms(), payload, envelope);
   uchar wire[];
   buf_append_u32_be(wire, (uint)ArraySize(envelope));
   buf_append(wire, envelope);
   return send_all(sock, wire);
  }

// Reads one authenticated frame from the socket, verifies its MAC and
// sequence number, and returns the message payload.
bool recv_auth_payload(const int sock, uchar &payload[], const uint timeout_ms)
  {
   uchar prefix[4];
   if(!read_exact_bytes(sock, 4, prefix, timeout_ms))
      return false;
   uint len = ((uint)prefix[0] << 24) | ((uint)prefix[1] << 16) |
              ((uint)prefix[2] << 8) | (uint)prefix[3];
   if(len > BRIDGE_MAX_FRAME_BYTES)
      return false;
   uchar body[];
   if(len > 0 && !read_exact_bytes(sock, (int)len, body, timeout_ms))
      return false;
   uchar mac[32];
   if(!read_exact_bytes(sock, 32, mac, timeout_ms))
      return false;

   uchar wire[];
   buf_append(wire, prefix, 4);
   buf_append(wire, body);

   ulong seq;
   long ts;
   if(!decode_envelope(body, seq, ts, payload))
      return false;

   uchar expected[];
   frame_mac(g_frame_key, seq, ts, wire, expected);
   if(!mac_equal(expected, mac))
     {
      log_line("incoming frame failed its MAC");
      return false;
     }
   if(seq <= g_last_peer_seq)
     {
      log_line(StringFormat("incoming sequence %I64u did not advance", seq));
      return false;
     }
   g_last_peer_seq = seq;
   return true;
  }

// Sends one authenticated message payload.
bool send_auth_payload(const int sock, const uchar &payload[])
  {
   ulong seq = g_send_seq;
   long ts = (long)now_ms();
   uchar envelope[];
   build_envelope(seq, ts, payload, envelope);

   uchar wire[];
   buf_append_u32_be(wire, (uint)ArraySize(envelope));
   buf_append(wire, envelope);

   uchar mac[];
   frame_mac(g_frame_key, seq, ts, wire, mac);
   buf_append(wire, mac);
   if(!send_all(sock, wire))
      return false;
   g_send_seq = seq + 1;
   return true;
  }

// ---- Message encoders ---------------------------------------------------
void encode_hello_ack(uchar &payload[])
  {
   ArrayResize(payload, 0);
   buf_append_uvarint(payload, MSG_HELLO_ACK);
   buf_append_string(payload, InpClientId);
   buf_append_string(payload, InpEaVersion);
  }

void encode_challenge_response(uchar &payload[], const uchar &mac[])
  {
   ArrayResize(payload, 0);
   buf_append_uvarint(payload, MSG_CHALLENGE_RESPONSE);
   for(int i = 0; i < 32; ++i)
      buf_push(payload, i < ArraySize(mac) ? mac[i] : 0);
  }

void encode_tick(uchar &payload[], const long ts, const string symbol,
                 const double bid, const double ask, const double volume)
  {
   ArrayResize(payload, 0);
   buf_append_uvarint(payload, MSG_TICK);
   buf_append_i64(payload, ts);
   buf_append_string(payload, symbol);
   buf_append_f64(payload, bid);
   buf_append_f64(payload, ask);
   buf_append_f64(payload, volume);
  }

void encode_signal(uchar &payload[], const string symbol, const int kind,
                   const double confidence, const bool has_sl, const double sl,
                   const bool has_tp, const double tp, const bool has_rationale,
                   const string rationale)
  {
   ArrayResize(payload, 0);
   buf_append_uvarint(payload, MSG_SIGNAL);
   buf_append_string(payload, symbol);
   buf_append_uvarint(payload, (ulong)kind);
   buf_append_f64(payload, confidence);
   buf_append_opt_f64(payload, has_sl, sl);
   buf_append_opt_f64(payload, has_tp, tp);
   buf_append_opt_string(payload, has_rationale, rationale);
  }

void encode_heartbeat(uchar &payload[])
  {
   ArrayResize(payload, 0);
   buf_append_uvarint(payload, MSG_HEARTBEAT);
  }

// ---- Handshake ----------------------------------------------------------
bool hex_nibble(const ushort c, uchar &out)
  {
   if(c >= '0' && c <= '9')
     {
      out = (uchar)(c - '0');
      return true;
     }
   if(c >= 'a' && c <= 'f')
     {
      out = (uchar)(c - 'a' + 10);
      return true;
     }
   if(c >= 'A' && c <= 'F')
     {
      out = (uchar)(c - 'A' + 10);
      return true;
     }
   return false;
  }

bool parse_key_hex(const string hex, uchar &out[32])
  {
   string trimmed = hex;
   StringTrimLeft(trimmed);
   StringTrimRight(trimmed);
   if(StringLen(trimmed) != 64)
      return false;
   for(int i = 0; i < 32; ++i)
     {
      uchar hi, lo;
      if(!hex_nibble(StringGetCharacter(trimmed, i * 2), hi))
         return false;
      if(!hex_nibble(StringGetCharacter(trimmed, i * 2 + 1), lo))
         return false;
      out[i] = (uchar)((hi << 4) | lo);
     }
   return true;
  }

// Decodes a Hello payload and returns the protocol version.
bool decode_hello(const uchar &payload[], int &version)
  {
   int pos = 0;
   ulong variant;
   if(!read_uvarint(payload, pos, variant) || variant != MSG_HELLO)
      return false;
   ulong ver = 0;
   if(!read_uvarint(payload, pos, ver))
      return false;
   version = (int)ver;
   ulong caps = 0;
   if(!read_uvarint(payload, pos, caps))
      return false;
   return true;
  }

// Extracts the 16-byte nonce from a Challenge payload.
bool decode_challenge(const uchar &payload[], uchar &nonce[])
  {
   int pos = 0;
   ulong variant;
   if(!read_uvarint(payload, pos, variant) || variant != MSG_CHALLENGE)
      return false;
   if(pos + 16 > ArraySize(payload))
      return false;
   ArrayResize(nonce, 16);
   ArrayCopy(nonce, payload, 0, pos, 16);
   return true;
  }

bool decode_ready(const uchar &payload[])
  {
   int pos = 0;
   ulong variant;
   if(!read_uvarint(payload, pos, variant))
      return false;
   return variant == MSG_READY;
  }

// Runs the client handshake on a freshly connected socket.
bool handshake()
  {
   uchar payload[];
   if(!recv_plain_payload(g_socket, payload, HANDSHAKE_TIMEOUT_MS))
     {
      log_line("handshake: no Hello from daemon");
      return false;
     }
   int version = 0;
   if(!decode_hello(payload, version))
     {
      log_line("handshake: malformed Hello");
      return false;
     }
   if(version != BRIDGE_PROTOCOL_VERSION)
     {
      log_line(StringFormat("handshake: daemon protocol %d, EA protocol %d",
                            version, BRIDGE_PROTOCOL_VERSION));
      return false;
     }

   encode_hello_ack(payload);
   if(!send_plain_payload(g_socket, payload))
     {
      log_line("handshake: HelloAck send failed");
      return false;
     }

   if(!recv_plain_payload(g_socket, payload, HANDSHAKE_TIMEOUT_MS))
     {
      log_line("handshake: no Challenge from daemon");
      return false;
     }
   uchar nonce[];
   if(!decode_challenge(payload, nonce))
     {
      log_line("handshake: malformed Challenge");
      return false;
     }

   uchar response[];
   hmac_sha256(g_session_key, nonce, response);
   encode_challenge_response(payload, response);
   if(!send_plain_payload(g_socket, payload))
     {
      log_line("handshake: ChallengeResponse send failed");
      return false;
     }

   // Ready is authenticated: it proves the daemon holds the frame key.
   g_last_peer_seq = 0;
   if(!recv_auth_payload(g_socket, payload, HANDSHAKE_TIMEOUT_MS))
     {
      log_line("handshake: Ready missing or unauthenticated");
      return false;
     }
   if(!decode_ready(payload))
     {
      log_line("handshake: daemon rejected the client");
      return false;
     }

   g_ready = true;
   g_send_seq = 1;
   g_backoff_ms = RECONNECT_MIN_MS;
   g_last_sent_heartbeat_ms = GetTickCount64();
   ArrayResize(g_rxbuf, 0);
   log_line(StringFormat("connected to %s:%u as %s", InpHost, InpPort, InpClientId));
   return true;
  }

// ---- Connection lifecycle ----------------------------------------------
void close_socket()
  {
   if(g_socket != INVALID_HANDLE)
     {
      SocketClose(g_socket);
      g_socket = INVALID_HANDLE;
     }
   g_ready = false;
   ArrayResize(g_rxbuf, 0);
  }

void schedule_reconnect(const string reason)
  {
   log_line(StringFormat("disconnected: %s; retry in %I64u ms", reason, g_backoff_ms));
   close_socket();
   g_next_attempt_ms = GetTickCount64() + g_backoff_ms;
   ulong next = g_backoff_ms * 2;
   g_backoff_ms = (next > RECONNECT_MAX_MS) ? RECONNECT_MAX_MS : next;
  }

bool attempt_connect()
  {
   g_socket = SocketCreate();
   if(g_socket == INVALID_HANDLE)
     {
      log_line(StringFormat("SocketCreate failed: %d", GetLastError()));
      return false;
     }
   SocketTimeouts(g_socket, CONNECT_TIMEOUT_MS, HANDSHAKE_TIMEOUT_MS);
   if(!SocketConnect(g_socket, InpHost, InpPort, CONNECT_TIMEOUT_MS))
     {
      log_line(StringFormat("SocketConnect failed: %d", GetLastError()));
      close_socket();
      return false;
     }
   if(!handshake())
     {
      close_socket();
      return false;
     }
   return true;
  }

// ---- Inbound message pump ----------------------------------------------
// Processes one decrypted payload from the daemon. Returns false on a
// protocol error that should drop the connection.
bool handle_daemon_payload(const uchar &payload[])
  {
   int pos = 0;
   ulong variant = 0;
   if(!read_uvarint(payload, pos, variant))
      return false;
   switch((int)variant)
     {
      case MSG_HEARTBEAT:
         return true;
      case MSG_TICK:
        {
         // Echo of a stored tick, ignored by the EA.
         ulong zz = 0;
         string symbol;
         double bid, ask, vol;
         if(!read_uvarint(payload, pos, zz) || !read_string(payload, pos, symbol) ||
            !read_f64_le(payload, pos, bid) || !read_f64_le(payload, pos, ask) ||
            !read_f64_le(payload, pos, vol))
            return false;
         return true;
        }
      case MSG_ERROR:
        {
         string code, message;
         if(read_string(payload, pos, code) && read_string(payload, pos, message))
            log_line(StringFormat("daemon error %s: %s", code, message));
         return true;
        }
      case MSG_REJECT:
        {
         string reason;
         if(read_string(payload, pos, reason))
            log_line("daemon rejected the session: " + reason);
         return false;
        }
      case MSG_BAR:
      case MSG_ORDER_UPDATE:
      case MSG_ACCOUNT:
         log_line("daemon sent a message type this EA does not handle yet");
         return true;
      default:
         log_line(StringFormat("unexpected daemon message variant %I64u", variant));
         return false;
     }
  }

// Parses as many complete authenticated frames from g_rxbuf as available.
bool pump_rxbuf()
  {
   while(true)
     {
      int size = ArraySize(g_rxbuf);
      if(size < 4)
         return true;
      uint len = ((uint)g_rxbuf[0] << 24) | ((uint)g_rxbuf[1] << 16) |
                 ((uint)g_rxbuf[2] << 8) | (uint)g_rxbuf[3];
      if(len > BRIDGE_MAX_FRAME_BYTES)
        {
         log_line(StringFormat("oversized frame length %u", len));
         return false;
        }
      int total = 4 + (int)len + MAC_BYTES;
      if(size < total)
         return true;

      uchar wire[];
      ArrayResize(wire, 4 + (int)len);
      ArrayCopy(wire, g_rxbuf, 0, 0, 4 + (int)len);

      uchar mac[32];
      ArrayCopy(mac, g_rxbuf, 0, 4 + (int)len, 32);

      uchar envelope[];
      ArrayResize(envelope, (int)len);
      ArrayCopy(envelope, g_rxbuf, 0, 4, (int)len);

      ulong seq;
      long ts;
      uchar payload[];
      if(!decode_envelope(envelope, seq, ts, payload))
        {
         log_line("malformed envelope");
         return false;
        }
      uchar expected[];
      frame_mac(g_frame_key, seq, ts, wire, expected);
      if(!mac_equal(expected, mac))
        {
         log_line("inbound frame failed its MAC");
         return false;
        }
      if(seq <= g_last_peer_seq)
        {
         log_line("inbound sequence did not advance");
         return false;
        }
      g_last_peer_seq = seq;

      // Consume the frame before handling it.
      uchar rest[];
      int remain = size - total;
      if(remain > 0)
        {
         ArrayResize(rest, remain);
         ArrayCopy(rest, g_rxbuf, 0, total, remain);
        }
      ArrayResize(g_rxbuf, 0);
      if(remain > 0)
         ArrayCopy(g_rxbuf, rest, 0, 0, remain);

      if(!handle_daemon_payload(payload))
         return false;
     }
  }

void pump_socket()
  {
   // Non-blocking read of whatever is available, then parse complete frames.
   while(SocketIsReadable(g_socket) > 0)
     {
      int avail = (int)SocketIsReadable(g_socket);
      if(avail <= 0)
         break;
      uchar chunk[];
      int got = SocketRead(g_socket, chunk, avail, 50);
      if(got <= 0)
         break;
      int size = ArraySize(chunk);
      if(got > size)
         got = size;
      if(got <= 0)
         break;
      buf_append(g_rxbuf, chunk, got);
     }
   if(!pump_rxbuf())
     {
      schedule_reconnect("protocol error");
      return;
     }
   if(!SocketIsConnected(g_socket))
      schedule_reconnect("socket closed");
  }

// ---- Outbound messages --------------------------------------------------
bool send_tick(const MqlTick &tick)
  {
   uchar payload[];
   encode_tick(payload, (long)tick.time_msc, InpSymbol,
               tick.bid, tick.ask, (double)tick.volume);
   return send_auth_payload(g_socket, payload);
  }

bool send_signal(const string symbol, const int kind, const double sl, const bool has_sl,
                 const double tp, const bool has_tp, const string rationale)
  {
   uchar payload[];
   encode_signal(payload, symbol, kind, InpConfidence, has_sl, sl, has_tp, tp,
                 StringLen(rationale) > 0, rationale);
   return send_auth_payload(g_socket, payload);
  }

// ---- Sample EMA crossover strategy -------------------------------------
void maybe_emit_signal(const string symbol, const double mid, const double bid, const double ask)
  {
   if(!InpEmitSignals)
      return;
   g_obs_count++;
   g_fast_sum += mid;
   g_slow_sum += mid;

   double fast;
   double slow;
   if(!g_ema_init)
     {
      g_fast_ema = mid;
      g_slow_ema = mid;
      g_ema_init = true;
      fast = mid;
      slow = mid;
     }
   else
     {
      double avg_fast = g_fast_sum / g_obs_count;
      double avg_slow = g_slow_sum / g_obs_count;
      double kf = 2.0 / (InpFastPeriod + 1.0);
      double ks = 2.0 / (InpSlowPeriod + 1.0);
      fast = g_fast_ema + (avg_fast - g_fast_ema) * kf;
      slow = g_slow_ema + (avg_slow - g_slow_ema) * ks;
     }

   if(g_obs_count >= InpSlowPeriod)
     {
      bool crossed_up = (g_fast_prev <= g_slow_prev) && (fast > slow);
      bool crossed_down = (g_fast_prev >= g_slow_prev) && (fast < slow);
      if(crossed_up && !g_in_position)
        {
         g_in_position = true;
         send_signal(symbol, SIGNAL_ENTER_LONG, bid - 0.001, true, bid + 0.002, true,
                     "fast EMA crossed above slow EMA");
        }
      else if(crossed_down && g_in_position)
        {
         g_in_position = false;
         send_signal(symbol, SIGNAL_EXIT, 0.0, false, 0.0, false,
                     "fast EMA crossed below slow EMA");
        }
     }

   g_fast_prev = g_fast_ema;
   g_slow_prev = g_slow_ema;
   g_fast_ema = fast;
   g_slow_ema = slow;
  }

// ---- Event handlers -----------------------------------------------------
int OnInit()
  {
   if(!parse_key_hex(InpSessionKeyHex, g_session_key))
     {
      Print("[AegisBridge] InpSessionKeyHex must be 64 hex chars");
      return INIT_PARAMETERS_INCORRECT;
     }
   if(!parse_key_hex(InpFrameKeyHex, g_frame_key))
     {
      Print("[AegisBridge] InpFrameKeyHex must be 64 hex chars");
      return INIT_PARAMETERS_INCORRECT;
     }
   if(InpPort == 0 || InpPort > 65535)
     {
      Print("[AegisBridge] InpPort must be 1..65535");
      return INIT_PARAMETERS_INCORRECT;
     }
   if(InpFastPeriod <= 0 || InpSlowPeriod <= 0)
     {
      Print("[AegisBridge] EMA periods must be positive");
      return INIT_PARAMETERS_INCORRECT;
     }
   if(InpSymbol != _Symbol)
     {
      Print("[AegisBridge] attach the EA to the InpSymbol chart: chart is ",
            _Symbol, ", input is ", InpSymbol);
      return INIT_PARAMETERS_INCORRECT;
     }

   g_socket = INVALID_HANDLE;
   g_ready = false;
   g_next_attempt_ms = 0;
   g_backoff_ms = RECONNECT_MIN_MS;
   ArrayResize(g_rxbuf, 0);
   EventSetMillisecondTimer(100);
   log_line("bridge client initialized");
   return INIT_SUCCEEDED;
  }

void OnDeinit(const int reason)
  {
   EventKillTimer();
   close_socket();
   log_line("bridge client stopped");
  }

void OnTimer()
  {
   if(!g_ready)
     {
      if(GetTickCount64() >= g_next_attempt_ms)
        {
         if(!attempt_connect())
            schedule_reconnect("connect/handshake failed");
        }
      return;
     }

   pump_socket();
   if(!g_ready)
      return;

   ulong now = GetTickCount64();
   if(now - g_last_sent_heartbeat_ms >= (ulong)InpHeartbeatMs)
     {
      uchar payload[];
      encode_heartbeat(payload);
      if(!send_auth_payload(g_socket, payload))
        {
         schedule_reconnect("heartbeat send failed");
         return;
        }
      g_last_sent_heartbeat_ms = now;
     }
  }

void OnTick()
  {
   if(!g_ready)
      return;

   // Pump inbound traffic first so a half-closed socket is noticed promptly.
   pump_socket();
   if(!g_ready)
      return;

   MqlTick tick;
   if(!SymbolInfoTick(InpSymbol, tick))
      return;
   if(tick.bid <= 0.0 || tick.ask <= 0.0)
      return;

   if(!send_tick(tick))
     {
      schedule_reconnect("tick send failed");
      return;
     }

   double mid = (tick.bid + tick.ask) / 2.0;
   maybe_emit_signal(InpSymbol, mid, tick.bid, tick.ask);
  }
//+------------------------------------------------------------------+
