import { describe, expect, it } from "vitest";
import { followLog, type Connect, type FollowState } from "./ci-follow";
import type { SseEvent } from "./sse";

/** A fake `streamSse`: each connection records the URL it asked for and takes events from the test. */
function fakeStream() {
  const conns: { url: string; send: (event: string, data: unknown) => void; open: (up: boolean) => void; closed: boolean }[] = [];
  const connect: Connect = (url, h) => {
    const c = {
      url: url(),
      send: (event: string, data: unknown) => h.onEvent({ event, data: JSON.stringify(data) } as SseEvent),
      open: (up: boolean) => h.onOpen?.(up),
      closed: false,
    };
    conns.push(c);
    return () => {
      c.closed = true;
    };
  };
  return { conns, connect };
}

function follow(from = 0) {
  const s = fakeStream();
  let text = "";
  const states: FollowState[] = [];
  const stop = followLog({
    url: (o) => `/stream?offset=${o}`,
    from,
    connect: s.connect,
    onText: (t) => (text += t),
    onState: (st) => states.push(st),
  });
  return { ...s, stop, text: () => text, state: () => states[states.length - 1] };
}

describe("following a run's log", () => {
  it("appends pieces in order and skips what a reconnect sends again", () => {
    const f = follow();
    expect(f.conns[0].url).toBe("/stream?offset=0");
    f.conns[0].open(true);
    f.conns[0].send("log", { offset: 0, next: 6, text: "hello\n" });
    f.conns[0].send("log", { offset: 0, next: 6, text: "hello\n" });
    f.conns[0].send("log", { offset: 6, next: 12, text: "world\n" });
    expect(f.text()).toBe("hello\nworld\n");
    expect(f.state()).toMatchObject({ phase: "live", next: 12 });
  });

  it("cuts an overlapping piece to its new bytes, counting bytes, not characters", () => {
    const f = follow();
    f.conns[0].send("log", { offset: 0, next: 4, text: "né\n" }); // é is two bytes
    f.conns[0].send("log", { offset: 1, next: 8, text: "é\nnew\n" });
    expect(f.text()).toBe("né\nnew\n");
    expect(f.state().next).toBe(8);
  });

  it("asks again from where it is after a gap", () => {
    const f = follow();
    f.conns[0].send("log", { offset: 0, next: 3, text: "ab\n" });
    f.conns[0].send("log", { offset: 10, next: 12, text: "zz" });
    expect(f.text()).toBe("ab\n");
    expect(f.conns[0].closed).toBe(true);
    expect(f.conns[1].url).toBe("/stream?offset=3");
  });

  it("on waiting, follows again from the same offset (the stream reconnects with the current URL)", () => {
    const f = follow(42);
    f.conns[0].open(true);
    f.conns[0].send("waiting", { status: "queued", said: "the run hasn't started after 5 minutes" });
    expect(f.state()).toMatchObject({ phase: "waiting", said: "the run hasn't started after 5 minutes", next: 42 });
    // The server ends the stream: it isn't closed by us, so it reconnects at offset 42.
    expect(f.conns[0].closed).toBe(false);
    f.conns[0].open(false);
    expect(f.state().phase).toBe("waiting");
  });

  it("stops at end and says when the log is incomplete or cut", () => {
    const f = follow();
    f.conns[0].send("log", { offset: 0, next: 2, text: "x\n" });
    f.conns[0].send("end", { size: 2, cut: true, incomplete: true, status: "failure", outcome: "failed" });
    expect(f.conns[0].closed).toBe(true);
    expect(f.state()).toMatchObject({ phase: "ended", end: { cut: true, incomplete: true, status: "failure", outcome: "failed" } });
    // Nothing after the end counts.
    f.conns[0].send("log", { offset: 2, next: 4, text: "y\n" });
    expect(f.text()).toBe("x\n");
  });

  it("shows an error until the next piece arrives, and stops when asked", () => {
    const f = follow();
    f.conns[0].send("error", { error: "object storage refused" });
    expect(f.state().error).toBe("object storage refused");
    f.conns[0].send("log", { offset: 0, next: 1, text: "a" });
    expect(f.state().error).toBeNull();
    f.stop();
    expect(f.conns[0].closed).toBe(true);
  });
});
