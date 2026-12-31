import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { State, StreamEvent } from "./agents-api";
import { AgentsClient, type AgentsTransport } from "./agents-client";
import { approval, ev, machine, machineConfig, mirrored, node, project, run, terminal, thread } from "@/test/agents";

function fakeTransport() {
  const streams: { threads: readonly string[]; after: () => number; on: (ev: StreamEvent, id: number | null) => void; stopped: boolean }[] = [];
  const states: (readonly string[])[] = [];
  let cursor = 10;
  const t: AgentsTransport = {
    state: async (threads) => {
      states.push(threads);
      const s: State = {
        cursor,
        machines: [machine()],
        entities: [
          mirrored("project", project(), 1),
          mirrored("thread", thread(), 2),
          ...(threads.includes("thr_1") ? [mirrored("node", node({ type: "message", text: "hi" }), 3)] : []),
        ],
      };
      return s;
    },
    stream: (threads, after, on, onOpen) => {
      const s = { threads, after, on, stopped: false };
      streams.push(s);
      onOpen(true);
      return () => (s.stopped = true);
    },
    command: vi.fn(async () => ({ type: "ok" as const })),
  };
  return { t, streams, states, setCursor: (c: number) => (cursor = c) };
}

describe("agents client", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("loads, streams with resume, and follows thread detail", async () => {
    const f = fakeTransport();
    const c = new AgentsClient("acme", f.t, (fn) => fn());
    const release = c.hold();
    await vi.advanceTimersByTimeAsync(0);
    expect(c.getSnapshot().conn).toBe("live");
    expect(c.data.threads.size).toBe(1);
    expect(f.streams).toHaveLength(1);
    expect(f.streams[0].after()).toBe(10);

    f.streams[0].on(ev("thread", thread({ status: "running" }), 11), 11);
    expect(c.data.threads.get("thr_1")?.value.status).toBe("running");
    expect(f.streams[0].after()).toBe(11);

    // Following a thread fetches its detail and resumes the stream from that snapshot.
    f.setCursor(12);
    c.follow("canvas", ["thr_1"]);
    await vi.advanceTimersByTimeAsync(200);
    expect(f.states.at(-1)).toEqual(["thr_1"]);
    expect(c.data.nodes.get("thr_1")?.size).toBe(1);
    expect(f.streams).toHaveLength(2);
    expect(f.streams[0].stopped).toBe(true);
    expect(f.streams[1].threads).toEqual(["thr_1"]);
    expect(f.streams[1].after()).toBe(12);

    // Unfollowing needs no snapshot.
    c.unfollow("canvas");
    await vi.advanceTimersByTimeAsync(200);
    expect(f.states).toHaveLength(2);
    expect(c.data.nodes.size).toBe(0);
    expect(f.streams[2].threads).toEqual([]);

    release();
    expect(f.streams[2].stopped).toBe(true);
  });

  it("keeps bot chats out of the workspace across snapshots and live updates, retaining real projects and delegated agents", async () => {
    const f = fakeTransport();
    const c = new AgentsClient("acme", f.t, (fn) => fn());
    const internal = project({ id: "prj_home", name: "Bots' leads", path: "/var/lib/roll/leads" });
    const real = project({ name: internal.name, path: "/work/leads" });
    const chat = thread({ private_to: "usr_ada", project: real.id, status: "waiting" });
    const m = machine();
    f.t.state = async () => ({
      cursor: 9,
      machines: [machine({ info: { ...m.info!, settings: machineConfig({}, { config_path: "/var/lib/roll/config.toml" }) } })],
      entities: [
        mirrored("project", internal, 1),
        mirrored("project", real, 2),
        // Where agents run as their own user, the folder is in that user's home, not beside the config.
        mirrored("project", project({ id: "prj_agent_home", name: internal.name, path: "/home/roll/agent/.local/share/roll/agent/leads" }), 2),
        mirrored("run", run({ prompt: "internal instructions" }), 3),
        mirrored("thread", chat, 4),
        mirrored("request", approval(), 5),
        mirrored("terminal", terminal({ thread: chat.id }), 6),
        mirrored("thread", thread({ id: "thr_child", private_to: chat.private_to, lineage: { parent: chat.id, relation: "subagent", root: chat.id, from_run: "run_1" } }), 7),
        mirrored("thread", thread({ id: "thr_work" }), 8),
        mirrored("terminal", terminal({ id: "trm_work", thread: "thr_work" }), 9),
        mirrored("node", node({ type: "message", text: "internal instructions" }), 9),
      ],
    });
    // A pin or a deep link saved before the chat moved to the teammate panel.
    c.follow("saved", [chat.id, "thr_child"]);
    const release = c.hold();
    await vi.advanceTimersByTimeAsync(0);
    expect([...c.data.projects.keys()]).toEqual([real.id]);
    expect([...c.data.threads.keys()]).toEqual(["thr_child", "thr_work"]);
    expect([...c.data.terminals.keys()]).toEqual(["trm_work"]);
    expect(c.data.requests.size).toBe(0);
    expect(c.data.runs.size).toBe(0);
    expect([...c.data.detail]).toEqual(["thr_child"]);
    expect(c.data.nodes.has(chat.id)).toBe(false);
    const stream = f.streams[0];
    stream.on(ev("thread", thread({ id: "thr_lead", project: internal.id, cwd: internal.path + "/thr_lead" }), 10), 10);
    stream.on(ev("run", run({ thread: "thr_lead", id: "run_2" }), 11), 11);
    stream.on(ev("thread", { ...chat, status: "running" }, 12), 12);
    stream.on(ev("run", run({ thread: "thr_work", id: "run_3" }), 13), 13);
    expect([...c.getSnapshot().data.threads.keys()]).toEqual(["thr_child", "thr_work"]);
    expect([...c.data.runs.keys()]).toEqual(["run_3"]);
    expect(stream.after()).toBe(13);
    release();
  });

  it("keeps terminal output for a late viewer", () => {
    const c = new AgentsClient("acme", fakeTransport().t, (fn) => fn());
    c.enqueue({ type: "delta", machine: "mch_1", delta: { type: "terminal", terminal: "trm_1", data: "aGk=" } });
    const seen: string[] = [];
    const { backlog, off } = c.onTerminal("trm_1", (b) => seen.push(b));
    expect(backlog).toEqual(["aGk="]);
    c.enqueue({ type: "delta", machine: "mch_1", delta: { type: "terminal", terminal: "trm_1", data: "Cg==" } });
    expect(seen).toEqual(["Cg=="]);
    off();
  });
});
