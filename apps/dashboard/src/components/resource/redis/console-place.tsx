import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { X } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { splitArgs } from "@/lib/redis-api";
import { BranchMenu } from "./branch-menu";
import { Still } from "../doing";
import { span } from "../postgres/words";
import { asClient, awake, useRedis, why } from "./data";
import { counted, written } from "./words";

type Entry = { n: number; line: string; from?: number; text?: string; more?: number; failed?: string; ms?: number };
/** They go on answering, and one answer is all there is here. */
const STREAMS = ["SUBSCRIBE", "PSUBSCRIBE", "SSUBSCRIBE", "MONITOR"];
const EXAMPLES = ["DBSIZE", "INFO keyspace", "MEMORY STATS", "SCAN 0 COUNT 20"];
const KEPT = 200;

export function Console() {
  const { db } = useRedis();
  return <In key={db.id} />;
}
function In() {
  const { db, written: asked } = useRedis();
  const [line, type] = useState("");
  const [entries, set] = useState<readonly Entry[]>([]);
  const [busy, ask] = useState(false);
  const before = useRef<string[]>([]);
  const at = useRef(-1);
  const n = useRef(0);
  const out = useRef<HTMLDivElement>(null);
  const field = useRef<HTMLInputElement>(null);
  useLayoutEffect(() => void out.current?.scrollTo({ top: out.current.scrollHeight }), [entries]);
  useEffect(() => {
    if (!asked) return;
    type(asked.line);
    field.current?.focus();
  }, [asked]);

  const send = async (typed: string) => {
    const text = typed.trim();
    if (!text || busy) return;
    if (/^clear$/i.test(text)) {
      set([]);
      return type("");
    }
    const entry: Entry = { n: ++n.current, line: text };
    const say = (more: Partial<Entry>) => set((was) => [...was.filter((e) => e.n !== entry.n), { ...entry, ...more }].slice(-KEPT));
    before.current = [text, ...before.current.filter((b) => b !== text)].slice(0, 100);
    at.current = -1;
    let args: string[];
    try {
      args = splitArgs(text);
    } catch {
      return say({ failed: "A quote is open. Close it and send it again." });
    }
    const verb = args[0]?.toUpperCase() ?? "";
    if (STREAMS.includes(verb)) {
      type("");
      return say({ failed: `${verb} goes on answering, and here a command answers once. Use it from redis-cli.` });
    }
    if ((verb === "FLUSHALL" || verb === "FLUSHDB") && !(await confirmAction(`Run ${verb} on ${db.name}? Every key in it is deleted. ${db.history_retention_s ? `You can bring ${db.name} back to before it for ${span(db.history_retention_s)}.` : "That can't be undone."}`, { action: "Delete every key", danger: true }))) return;
    type("");
    const began = performance.now();
    say({ from: began });
    ask(true);
    try {
      const { text, more } = written(await asClient(db.id, args));
      say({ text, more, ms: performance.now() - began });
    } catch (e) {
      say({ failed: why(e), ms: performance.now() - began });
    }
    ask(false);
    requestAnimationFrame(() => field.current?.focus());
  };
  return (
    <div className="rd-place">
      <div className="rd-bar">
        <BranchMenu />
        <div className="rd-end">
          {EXAMPLES.map((e) => (
            <button key={e} className="rp-place rd-try" disabled={busy} onClick={() => void send(e)}>
              {e}
            </button>
          ))}
          {entries.length > 0 && (
            <button className="rp-place rp-more" aria-label="Clear" title="Clear (Ctrl L)" onClick={() => set([])}>
              <X />
            </button>
          )}
        </div>
      </div>
      <div className="rd-console">
        <div ref={out} role="log" aria-label="Answers">
          {!entries.length && <p>{awake(db) ? "Type a command. The arrow keys bring back earlier ones." : `${db.name} is asleep. The first command wakes it.`}</p>}
          {entries.map((e) => (
            <div key={e.n}>
              <p>
                <code>{e.line}</code>
                <small>{e.ms !== undefined && `${Math.round(e.ms)} ms`}</small>
              </p>
              {e.failed ? <pre data-bad>{e.failed}</pre> : e.text === undefined ? <pre data-waiting><Still says="Running" from={e.from!} /></pre> : <pre>{e.text || '""'}</pre>}
              {!!e.more && <small>{counted(e.more, "more line")}</small>}
            </div>
          ))}
        </div>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void send(line);
          }}
        >
          {/* The label is the empty space under the answers too: a click there goes to the field. */}
          <label>
            <span aria-hidden>{db.name}&gt;</span>
            <input
              ref={field}
              aria-label="Command"
              autoComplete="off"
              autoCapitalize="off"
              spellCheck={false}
              readOnly={busy}
              value={line}
              onChange={(e) => type(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "l" && e.ctrlKey) {
                  e.preventDefault();
                  return set([]);
                }
                const by = { ArrowUp: 1, ArrowDown: -1 }[e.key];
                if (!by || !before.current.length) return;
                e.preventDefault();
                at.current = Math.max(-1, Math.min(before.current.length - 1, at.current + by));
                type(before.current[at.current] ?? "");
              }}
            />
          </label>
        </form>
      </div>
    </div>
  );
}
