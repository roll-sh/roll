/**
 * Server-sent events over `fetch`, so requests can carry `Authorization` (EventSource can't send
 * headers, and private repos need the token). Reconnects with backoff after a drop, like
 * EventSource does.
 */

import { apiPath } from "./api-path";
import { withSession } from "./code-token";

export interface SseEvent {
  event: string;
  data: string;
  id?: string;
}

/** Split complete events off the front of `buffer`; returns them and what's left (a partial event). */
export function parseSse(buffer: string): { events: SseEvent[]; rest: string } {
  const events: SseEvent[] = [];
  const text = buffer.replace(/\r\n?/g, "\n");
  let start = 0;
  for (;;) {
    const end = text.indexOf("\n\n", start);
    if (end === -1) break;
    const block = text.slice(start, end);
    start = end + 2;
    let event = "message";
    let id: string | undefined;
    const data: string[] = [];
    let any = false;
    for (const line of block.split("\n")) {
      if (!line || line.startsWith(":")) continue;
      const i = line.indexOf(":");
      const field = i === -1 ? line : line.slice(0, i);
      let value = i === -1 ? "" : line.slice(i + 1);
      if (value.startsWith(" ")) value = value.slice(1);
      if (field === "event") event = value;
      else if (field === "data") {
        data.push(value);
        any = true;
      } else if (field === "id") id = value;
    }
    if (any) events.push({ event, data: data.join("\n"), ...(id !== undefined ? { id } : {}) });
  }
  return { events, rest: text.slice(start) };
}

export interface SseOptions {
  headers?: () => Record<string, string>;
  onEvent: (e: SseEvent) => void;
  onOpen?: (open: boolean) => void;
  /** Delays between reconnects, in ms; the last one repeats. */
  backoff?: number[];
  /** An answer that isn't worth trying again (a credential refused, a cap reached): no more
   * reconnects, and `onStopped` hears why. Without it a refusal (401, 403, 404) is tried once more:
   * the server ends a stream when its session or the right to it is gone, and asking on is pointless. */
  stopOn?: (status: number) => boolean;
  onStopped?: (status: number) => void;
  fetch?: typeof fetch;
}

const REFUSED = [401, 403, 404];

/** Follow `url` until the returned function is called. A function is asked again on every reconnect. */
export function streamSse(url: string | (() => string), opts: SseOptions): () => void {
  const ctrl = new AbortController();
  const backoff = opts.backoff ?? [500, 1000, 2000, 5000, 10000];
  const doFetch = opts.fetch ?? fetch;
  let attempt = 0;
  let refused = 0;
  (async () => {
    while (!ctrl.signal.aborted) {
      const target = typeof url === "function" ? url() : url;
      try {
        apiPath(target);
      } catch {
        // An id from an address that walks the path (`..`): never followed, never retried.
        opts.onOpen?.(false);
        break;
      }
      try {
        const res = await doFetch(target, withSession({ headers: { accept: "text/event-stream", ...opts.headers?.() }, signal: ctrl.signal, cache: "no-store" }));
        refused = REFUSED.includes(res.status) ? refused + 1 : 0;
        if (!res.ok && (opts.stopOn ? opts.stopOn(res.status) : refused > 1)) {
          opts.onOpen?.(false);
          opts.onStopped?.(res.status);
          return;
        }
        if (!res.ok || !res.body) throw new Error(`${res.status}`);
        opts.onOpen?.(true);
        attempt = 0;
        const reader = res.body.getReader();
        const decoder = new TextDecoder();
        let buffer = "";
        for (;;) {
          const { value, done } = await reader.read();
          if (done) break;
          buffer += decoder.decode(value, { stream: true });
          const { events, rest } = parseSse(buffer);
          buffer = rest;
          for (const e of events) opts.onEvent(e);
        }
      } catch {
        // Dropped, refused or aborted: reconnect below unless we're done.
      }
      if (ctrl.signal.aborted) break;
      opts.onOpen?.(false);
      const delay = backoff[Math.min(attempt++, backoff.length - 1)];
      await new Promise((r) => setTimeout(r, delay));
    }
  })();
  return () => ctrl.abort();
}

/** What a shell's screen tells its viewer: its bytes, a reconnect (the scrollback comes again), its end. */
export interface ScreenHandlers {
  onChunk: (bytes: Uint8Array) => void;
  onReset: () => void;
  /** `why`: when it isn't the viewer's any more (docs/permissions.md, "What's open asks again"). */
  onClosed: (why?: string) => void;
  /** The connection went, or it's back. It's tried again by itself. */
  onOpen?: (open: boolean) => void;
  /** It isn't there any more, or isn't for whoever asks: not tried again. */
  onGone?: () => void;
}

/** A shell session's screen over SSE (roll apps' and previews' `…/shell/sessions/{sh}/screen`):
 * base64 chunks, the scrollback first (again after a reconnect: `onReset`), then `event: closed`.
 * Returns the function that stops it. */
export function followScreen(url: string, headers: () => Record<string, string>, opts: ScreenHandlers): () => void {
  let opened = false;
  const stop = streamSse(url, {
    headers,
    stopOn: opts.onGone && ((status) => status === 401 || status === 403 || status === 404),
    onStopped: opts.onGone,
    onOpen: (open) => {
      if (open && opened) opts.onReset();
      if (open) opened = true;
      opts.onOpen?.(open);
    },
    onEvent: (ev) => {
      if (ev.event === "closed") {
        stop();
        opts.onClosed(ev.data || undefined);
        return;
      }
      const bin = atob(ev.data);
      const out = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
      opts.onChunk(out);
    },
  });
  return stop;
}
