import { useContext, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { followLog, type LogLine } from "@/lib/apps-api";
import { Looking } from "@/lib/known";
import { toDo } from "@/lib/reauth";
import { callQuiet } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { AskAdmins } from "../people";
import { Button, Failed } from "../states";
import { useCopied } from "../top-row";
import type { Desk } from "./desk";
import { refused } from "./log-data";
import { entriesOf, isBad } from "./log-model";
import type { Ran } from "./jobs-model";

const most = 5000;
/** Drawn at first, from the end. */
const some = 1000;

type Of = { desk: Desk; /** A command's output can be anything it can read, so the server only gives it to who may open values. A cron run's is in the logs, which everybody reads. */ kind: "job" | "run"; r: Ran; /** What the sign-in dialog says it's for. */ what: string };
/** What one of them printed, live while it goes on. Kept only here, and gone when it's closed. */
function useOutput({ desk: { app }, kind, r, what }: Of) {
  const look = useContext(Looking);
  const on = useSyncExternalStore(look.subscribe, () => look.now, () => false);
  const [state, set] = useState<{ lines?: LogLine[]; error?: Error; lost?: boolean; stopped?: string }>({});
  const [n, again] = useState(0);
  const running = r.status === "running";
  const at = useRef({ running, what });
  at.current = { running, what };
  useEffect(() => {
    if (!on || !app.at) return;
    let gone = false;
    let stop = () => {};
    let lines: LogLine[] = [];
    let drawing = 0;
    const draw = () => {
      drawing = 0;
      set({ lines: lines.slice() });
    };
    // Asked for once first: that's where a refusal says why, and where signing in again is asked for.
    toDo(at.current.what, () => callQuiet<LogLine[]>(`${app.at}/${kind}s/${encodeURIComponent(r.id)}/logs?tail=${most}`)).then(
      (read) => {
        if (gone) return;
        set({ lines: (lines = read) });
        if (!at.current.running) return;
        stop = followLog(kind === "job" ? { job: { service: app.id, env: app.name, job: r.id } } : { run: { service: app.id, env: app.name, run: r.id } }, {
          tail: most,
          onReset: () => void (lines = []),
          onOpen: (open) => set((was) => ({ ...was, lost: !open, stopped: undefined })),
          onStopped: (status) => set((was) => ({ ...was, lost: false, stopped: refused(status) })),
          onLine: (l) => {
            lines.push(l);
            if (lines.length > most) lines.splice(0, lines.length - most);
            drawing ||= window.setTimeout(draw, 32);
          },
        });
      },
      (error: Error) => !gone && set({ error }),
    );
    return () => {
      gone = true;
      stop();
      clearTimeout(drawing);
    };
  }, [on, kind, r.id, app.at, app.id, app.name, n]);
  return { ...state, again: async () => again((x) => x + 1) };
}

/** What it printed. Opening it is asking for it, but a link alone isn't: that one waits for a click. */
export function Output(of: Of) {
  const { came } = usePageAddress();
  const { rights, app } = of.desk;
  const held = of.kind === "job";
  const [asked, ask] = useState(!came || !held);
  if (held && !rights.values)
    return (
      <p className="ap-none">
        What it printed can hold people's data, so it isn't shown to everybody. <AskAdmins environment={{ name: app.name }} />
      </p>
    );
  return asked ? <Printed {...of} /> : <Button onClick={() => ask(true)}>Show what it printed</Button>;
}

function Printed(of: Of) {
  const { lines, error, lost, stopped, again } = useOutput(of);
  const running = of.r.status === "running";
  const box = useRef<HTMLDivElement>(null);
  /** It follows the end until somebody scrolls up. */
  const follows = useRef(running);
  const [pages, more] = useState(1);
  const [copied, copy] = useCopied();
  const all = useMemo(() => entriesOf(lines ?? []).reverse().flatMap((e) => [{ key: e.key, text: e.line.text, t: e.line.t, tone: isBad(e) ? "bad" : e.line.stream === "system" ? "roll" : undefined }, ...e.more.map((m, i) => ({ key: `${e.key}|${i}`, text: m.text, t: m.t, tone: "bad" as string | undefined }))]), [lines]);
  const shown = all.slice(-some * pages);
  useEffect(() => {
    if (follows.current && box.current) box.current.scrollTop = box.current.scrollHeight;
  }, [all]);
  if (!lines) return error ? <Failed what="what it printed" error={error} again={again} /> : <div className="ap-output" aria-busy="true" />;
  return (
    <div className="ap-printed">
      <div
        className="ap-output"
        ref={box}
        role="log"
        aria-live="off"
        aria-label="What it printed"
        tabIndex={0}
        onScroll={({ currentTarget: el }) => void (follows.current = el.scrollHeight - el.scrollTop - el.clientHeight < 24)}
      >
        {all.length > shown.length && <button type="button" onClick={() => more(pages + 1)}>{(all.length - shown.length).toLocaleString("en-US")} lines before these</button>}
        {shown.map((l) => (
          <p key={l.key} data-tone={l.tone} title={new Date(l.t).toLocaleString()}>
            {l.text || " "}
          </p>
        ))}
        {!all.length && <p data-tone="roll">{running ? "Nothing printed so far." : "It printed nothing."}</p>}
      </div>
      {all.length > 0 && (
        <button type="button" className="ap-copy" onClick={() => copy(all.map((l) => l.text).join("\n"))}>
          {copied ? "Copied" : "Copy"}
        </button>
      )}
      {stopped && running && (
        <p className="ap-none" role="status">
          {stopped}{" "}
          <button type="button" onClick={again}>
            Try again
          </button>
        </p>
      )}
      {lost && running && <p className="ap-none">The connection was lost. It goes on by itself when it&apos;s back.</p>}
    </div>
  );
}
