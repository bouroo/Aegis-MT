import { wsUrl } from "./api";
import type { LogLine, StreamEvent } from "./types";

/**
 * Opens an authenticated WebSocket. The browser WebSocket API cannot set an
 * Authorization header, so the token travels as a `token` query parameter; the
 * server's bearer middleware accepts either.
 */
function connect(path: string, token: string): WebSocket {
  const separator = path.includes("?") ? "&" : "?";
  return new WebSocket(`${wsUrl(path)}${separator}token=${encodeURIComponent(token)}`);
}

export function subscribeEvents(
  token: string,
  onEvent: (event: StreamEvent) => void,
  onStatus?: (connected: boolean) => void,
): () => void {
  const socket = connect("/api/v1/events", token);
  socket.onopen = () => onStatus?.(true);
  socket.onclose = () => onStatus?.(false);
  socket.onerror = () => onStatus?.(false);
  socket.onmessage = (message) => {
    try {
      onEvent(JSON.parse(message.data as string) as StreamEvent);
    } catch {
      // Ignore malformed frames.
    }
  };
  return () => socket.close();
}

export function subscribeLogs(
  token: string,
  level: string,
  onLog: (line: LogLine) => void,
  onStatus?: (connected: boolean) => void,
): () => void {
  const socket = connect(`/api/v1/logs?level=${encodeURIComponent(level)}`, token);
  socket.onopen = () => onStatus?.(true);
  socket.onclose = () => onStatus?.(false);
  socket.onerror = () => onStatus?.(false);
  socket.onmessage = (message) => {
    try {
      onLog(JSON.parse(message.data as string) as LogLine);
    } catch {
      // Ignore malformed frames.
    }
  };
  return () => socket.close();
}
