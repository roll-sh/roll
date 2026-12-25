import { useCallback, useRef, useState, type ReactNode } from "react";
import { Ban, Check, Copy, Eye, RotateCcw } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { setKnown } from "@/lib/known";
import { call, callQuiet } from "@/lib/roll-api";
import type { RunContents } from "@/lib/tasks-api";
import { usePageAddress } from "../address";
import { Beside } from "../beside";
import { useHere } from "../here";
import { useCopied } from "../top-row";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { Folded } from "../settings";
import { Button, Heard } from "../states";
import { contentsOf, over, useRun, useTasks, type OpenRun } from "./data";
import { useAgain } from "./failed";
import { To } from "./overview";
import { behindOf, lasted, movedOf, said, stillOf, stopOf, tookOf, until, waitsFor, whenExactly, whyOf } from "./words";

/** One line of what's known about something. */
export const Fact = ({ name, children }: { name: string; children: ReactNode }) => (
  <div>
    <dt>{name}</dt>
    <dd>{children}</dd>
  </div>
);
export function CopyId({ id }: { id: string }) {
  const [copied, copy] = useCopied();
  return (
    <button className="tk-id" aria-label={copied ? "Copied" : `Copy ${id}`} onClick={() => copy(id)}>
      <span>{id}</span>
      {copied ? <Check /> : <Copy />}
    </button>
  );
}
/** An error as its own words, everything else as it was stored. */
function textOf(v: unknown): string {
  if (typeof v === "string") return v;
  const e = v as { name?: unknown; message?: unknown; stack?: unknown } | null;
  if (e && typeof e === "object" && typeof e.message === "string" && Object.keys(e).every((k) => ["name", "message", "stack", "cause", "step"].includes(k))) {
    const says = `${typeof e.name === "string" ? e.name + ": " : ""}${e.message}`;
    return typeof e.stack === "string" ? (e.stack.includes(e.message) ? e.stack : `${says}\n${e.stack}`) : says;
  }
  return JSON.stringify(v, null, 2) ?? "";
}

/**
 * For what's stored and opened by a click: `asked()` answers whether what comes back is still for them. Not once they left,
 * also where they're back before it came: `left` dropped what they saw then, and this one goes the same way.
 */
export function useOpened(left: () => void): () => () => boolean {
  const visit = useRef(0);
  useHere(() => {
    visit.current++;
    left();
  });
  return useCallback(() => {
    const mine = visit.current;
    return () => visit.current === mine;
  }, []);
}

/** What's stored: asked for by a click, held here and nowhere else, and gone with this. */
export function Held({ says, open, children }: { /** On the button. */ says: string; open: () => Promise<readonly (readonly [string, unknown])[]>; children?: ReactNode }) {
  const { can } = useOpenCard();
  const [state, set] = useState<{ busy?: boolean; wrong?: string; has?: readonly (readonly [string, unknown])[] }>({});
  const asked = useOpened(() => set({}));
  if (!can.contents)
    return (
      <p className="tk-quiet">
        You can&apos;t open what&apos;s stored in it. <AskAdmins />
      </p>
    );
  if (state.has)
    return (
      <>
        {state.has.map(([name, v], i) => (
          <div key={name + i} className="tk-held" data-bad={/^Error|failed with$/.test(name) || undefined}>
            <h3>{name}</h3>
            <pre>{textOf(v) || "Nothing"}</pre>
          </div>
        ))}
        {!state.has.length && <p className="tk-quiet">Nothing is stored.</p>}
      </>
    );
  return (
    <div className="tk-decide">
      <Button
        disabled={state.busy}
        onClick={() => {
          const theirs = asked();
          set({ busy: true });
          open().then(
            (has) => theirs() && set({ has: has.filter(([, v]) => v !== undefined) }),
            (e) => theirs() && set({ wrong: whyOf(e) }),
          );
        }}
      >
        <Eye />
        {state.busy ? "Opening…" : says}
      </Button>
      {state.wrong ? (
        <p className="tk-quiet" role="alert" data-bad="">
          {state.wrong}
        </p>
      ) : (
        children
      )}
    </div>
  );
}

const did: Record<string, string> = { sleep: "Slept", wait_for_event: "Waited for an event", invoke: "Ran another function", send_event: "Sent an event" };

/** It didn't get to its end, so it can go on. */
const stopped = (r: OpenRun) => r.status === "failed" || r.status === "canceled";

export function OneRun({ id }: { id: string }) {
  const { base, busy, act, latest } = useTasks();
  const { can } = useOpenCard();
  const { go } = usePageAddress();
  const run = useRun(base, id);
  const { goOn, over: startOver, busy: goes } = useAgain();
  const r = run.value;
  const path = `${base}/runs/${encodeURIComponent(id)}`;
  /** Nothing goes out beside a call that may still be running, unless somebody says so. */
  const sure = async (does: string) => {
    const still = Math.max(0, ...(r?.letters ?? []).map((l) => l.still ?? 0));
    return still <= Date.now() || confirmAction(`${does} now? ${stillOf(still)}`, { action: `${does} now`, keep: "Go back", danger: true });
  };
  const cancel = async () => {
    if (!(await confirmAction(`Cancel this run of ${r!.fn}? What it did stays done, and the rest never happens.`, { action: "Cancel the run", keep: "Go back" }))) return;
    if (!(await act("cancel", "The run wasn't canceled", () => call("POST", `${path}/cancel`)))) return void run.again();
    setKnown<OpenRun>(path, (was) => ({ ...was, status: "canceled", ended: Date.now(), waits: [] }));
    void latest.again();
  };
  return (
    <Beside
      title={r?.fn ?? "Run"}
      close={() => go({ item: null })}
      actions={
        r &&
        can.change &&
        (r.next ? null : stopped(r) ? (
          <Button disabled={!!goes} title="From where it stopped. What's done isn't done again." onClick={async () => void ((await sure("Continue")) && goOn(r))}>
            <RotateCcw />
            {goes === r.id ? "One moment…" : "Continue"}
          </Button>
        ) : over(r) ? (
          <Button disabled={!!goes} onClick={() => void startOver(r)}>
            <RotateCcw />
            {goes ? "Starting…" : "Run again"}
          </Button>
        ) : (
          <Button disabled={busy === "cancel"} onClick={() => void cancel()}>
            <Ban />
            {busy === "cancel" ? "Canceling…" : "Cancel"}
          </Button>
        ))
      }
    >
      <div className="tk-one">
        <Heard of={run} what="this run">
          {(r) => (
            <>
              <Told run={r} />
              {can.change && stopped(r) && (
                <div className="tk-decide">
                  {!r.next && <Goes run={r} />}
                  <Button disabled={!!goes} onClick={async () => void ((await sure("Start over")) && startOver(r))}>
                    {goes === "over" ? "Starting…" : "Start over"}
                  </Button>
                </div>
              )}
            </>
          )}
        </Heard>
      </div>
    </Beside>
  );
}

/** What going on wouldn't change, where only starting over does. */
function Goes({ run: r }: { run: OpenRun }) {
  const stops = r.stopped;
  const at = stops?.at === "step" ? r.steps.find((s) => s.id === stops.id) : undefined;
  if (stops?.at === "code") return <p className="tk-quiet">It stopped in the function&apos;s own code, not at a step. When it continues with the same code, it may stop there again.</p>;
  if (at?.op === "invoke") return <p className="tk-quiet">When it continues, {at.name} goes on with the data it was given the first time. Only starting over gives it new data.</p>;
  return null;
}

function Told({ run: r }: { run: OpenRun }) {
  const { base, fns } = useTasks();
  const began = r.began ?? r.at;
  const took = tookOf(r);
  const calls = r.letters.filter((l) => l.kind === "run");
  const failed = r.status === "failed";
  const cut = over(r) ? undefined : calls.find((l) => l.cut);
  const held = over(r) ? undefined : calls.find((l) => l.held)?.held;
  return (
    <>
      <p className="tk-said">
        <i data-is={r.status} />
        <strong data-bad={failed ? "" : undefined}>{said[r.status]}</strong>
        <span>{r.status === "waiting" && r.waits.length ? waitsFor(r.waits[0]) : took !== undefined && r.status !== "queued" ? `${over(r) ? "after" : "for"} ${lasted(took)}` : ""}</span>
      </p>
      {r.stopped && r.stopped.at !== "step" && <p className="tk-quiet">{stopOf(r.stopped, true)}.</p>}
      {cut ? <p className="tk-quiet">{movedOf(cut.due)}</p> : held && <p className="tk-quiet">{behindOf(held)}</p>}
      {(r.steps.length > 0 || r.waits.length > 0) && (
        <ol className="tk-steps">
          {r.steps.map((s) => (
            <li key={s.id}>
              <i data-is={s.failed ? "failed" : "completed"} />
              <strong>{s.name}</strong>
              <span data-bad={s.failed ? "" : undefined}>{s.failed ? `Failed${s.tries > 1 ? ` ${s.tries} times` : ""}` : [did[s.op], s.tries > 1 && `${s.tries} tries`].filter(Boolean).join(", ")}</span>
              {s.kept ? <span>Before</span> : <time title="Since the run began">{lasted(Math.max(0, s.at - began))}</time>}
            </li>
          ))}
          {r.waits.map((w) => (
            <li key={w.step}>
              <i data-is="waiting" />
              <strong>{w.step}</strong>
              <span>
                Waits {waitsFor(w)}
                {w.op !== "sleep" && w.until ? `, gives up ${until(w.until)}` : ""}
              </span>
              {w.child_run && <To change={{ item: w.child_run }}>Its run</To>}
            </li>
          ))}
          {r.status === "running" && (
            <li>
              <i data-is="running" />
              <strong>{Object.keys(r.tries).find((t) => !r.steps.some((s) => s.id === t)) ?? "The next step"}</strong>
              <span>{cut ? `Cut short, again ${until(cut.due)}` : held ? "Waits for its turn" : "Runs now"}</span>
            </li>
          )}
        </ol>
      )}
      <Held
        says={failed ? "Show the error and its data" : "Show its data"}
        open={async () => {
          const d = await contentsOf<RunContents>(`${base}/runs/${encodeURIComponent(r.id)}`);
          // The step that ended the run has the error as the app's own code threw it; the run's is about it.
          const at = (d.error as { step?: unknown } | null | undefined)?.step;
          const broke = at ? d.steps.find((s) => s.error && (s.id === at || s.name === at)) : undefined;
          return [
            ["Error", broke?.error ?? d.error ?? undefined],
            ...d.events.map((e, i) => [d.events.length > 1 ? `Was given, ${i + 1} of ${d.events.length}` : "Was given", e.data ?? undefined] as const),
            ...d.steps.filter((s) => s.op !== "sleep" && s !== broke).map((s) => [`${s.name ?? s.id} ${s.error ? "failed with" : "returned"}`, s.error ?? s.data ?? undefined] as const),
            ["Returned", d.output ?? undefined],
          ];
        }}
      >
        <p className="tk-quiet">What it was given, what each step returned{failed ? ", and what went wrong" : ""}.</p>
      </Held>
      <dl className="tk-facts">
        <Fact name="Function">
          <To change={{ place: "runs", of: r.fn, item: r.id }}>{r.fn}</To>
        </Fact>
        <Fact name="Began with">{r.event ? r.event.name === "roll/function.invoked" ? "A call" : r.event.name.startsWith("roll/schedule") ? "Its schedule" : r.event.id ? <To change={{ place: "events", item: r.event.id }}>{r.event.name}</To> : r.event.name : "Its schedule"}{r.events > 1 && `, ${r.events} in one go`}</Fact>
        {r.from && (
          <Fact name="Goes on from">
            <To change={{ item: r.from }}>An earlier run</To>
          </Fact>
        )}
        {r.next && (
          <Fact name="Went on as">
            <To change={{ item: r.next }}>A later run</To>
          </Fact>
        )}
        {r.why && <Fact name="Why">{r.why}</Fact>}
        {r.parent && (
          <Fact name="Started by">
            <To change={{ item: r.parent }}>Another run</To>
          </Fact>
        )}
        {(!r.began || r.began - r.at > 1000) && <Fact name="Asked for">{whenExactly(r.at)}</Fact>}
        {r.began && <Fact name="Began">{whenExactly(r.began)}</Fact>}
        {r.ended && <Fact name="Ended">{whenExactly(r.ended)}</Fact>}
        <Fact name="App">{r.app}</Fact>
        <Fact name="Id">
          <CopyId id={r.id} />
        </Fact>
      </dl>
      {calls.length > 0 && (
        <div className="tk-folds">
          <Folded title={`Calls to ${fns.find((f) => f.id === r.fn)?.app_id ?? r.app}`} says={calls.length}>
            <ul className="tk-calls">
              {calls.map((l) => (
                <li key={l.id}>
                  <To change={{ place: "messages", item: l.id }}>
                    <span data-bad={l.last?.failed && !l.cut ? "" : undefined}>{l.cut ? "Cut short" : l.last ? (l.last.status ?? "No answer") : l.state === "active" ? "Runs now" : l.state === "canceled" ? "Canceled" : "Waits"}</span>
                    <span>{l.last ? lasted(l.last.ms) : ""}</span>
                    <time>{whenExactly(l.last?.at ?? l.at)}</time>
                  </To>
                </li>
              ))}
            </ul>
          </Folded>
        </div>
      )}
    </>
  );
}
