import { useMemo, useState, type ReactNode } from "react";
import { Check, Copy } from "lucide-react";
import { appsApi, type EnvironmentPut } from "@/lib/apps-api";
import { formatCount } from "@/lib/format-count";
import { showNotice } from "@/lib/notice";
import { useCopied } from "../top-row";
import { Button } from "../states";
import { trace } from "../trace";
import type { Desk } from "./desk";
import type { Said } from "./figures";

/** What the numbers under it say, in words. */
export function Answer({ said, children }: { said: Said; children?: ReactNode }) {
  return (
    <header className="an-says" data-bad={said.bad || undefined}>
      <h2>{said.title}</h2>
      {(said.text || children) && (
        <p>
          {said.text} {children}
        </p>
      )}
    </header>
  );
}

/** The last hour of something small, without an axis: how it went, and how near its limit. */
export function Spark({ values, top, label }: { values: readonly (number | null)[]; top?: number; label: string }) {
  const { line, area } = useMemo(() => trace(values, top ?? (Math.max(0, ...values.map((v) => v ?? 0)) * 1.15 || 1)), [values, top]);
  return (
    <svg className="an-spark" viewBox="0 0 1000 100" preserveAspectRatio="none" role="img" aria-label={label}>
      <path d={area} fill="currentColor" fillOpacity={0.12} />
      <path d={line} fill="none" stroke="currentColor" strokeWidth={1.4} strokeLinejoin="round" vectorEffect="non-scaling-stroke" />
    </svg>
  );
}

export type Ranked = { key: string; name: ReactNode; n: number; title?: string };
/** The busiest first, each as long as its part of the busiest. */
export function Rank({ title, all, few = 6, none, children }: { title: string; all: readonly Ranked[]; few?: number; none?: string; children?: ReactNode }) {
  const [whole, set] = useState(false);
  const most = Math.max(1, ...all.map((r) => r.n));
  if (!all.length && !none) return null;
  return (
    <section className="an-rank">
      <h3>{title}</h3>
      {children}
      {all.length ? (
        <ol>
          {(whole ? all : all.slice(0, few)).map((r) => (
            <li key={r.key} title={r.title}>
              <i style={{ width: `${Math.max(1, (r.n / most) * 100)}%` }} />
              <span>{r.name}</span>
              <b>{formatCount(r.n)}</b>
            </li>
          ))}
        </ol>
      ) : (
        <p className="ap-none">{none}</p>
      )}
      {all.length > few && (
        <button type="button" className="ap-more" onClick={() => set(!whole)}>
          {whole ? "Only the first" : `All ${all.length}`}
        </button>
      )}
    </section>
  );
}

/** Something nobody measures yet: what it would say, and the button that starts it. */
export function TurnOn({ title, children, may, busy, on, whose = "somebody who can change this app" }: { title: string; children: ReactNode; may: boolean; busy: boolean; on: () => void; whose?: string }) {
  return (
    <div className="an-off">
      <h2>{title}</h2>
      <p>{children}</p>
      {may ? (
        <Button disabled={busy} onClick={on}>
          {busy ? "One moment…" : "Turn it on"}
        </Button>
      ) : (
        <p>It takes {whose} to turn it on.</p>
      )}
    </div>
  );
}
/** Turns a measurement of this environment on or off, with the way back. */
export function useMeasure({ app }: Desk) {
  const put = async (to: EnvironmentPut, back: EnvironmentPut | null, say: string) => {
    const done = await app.act("measure", "Couldn't change it", () => appsApi.putEnvironment(app.id, app.name, to));
    if (done) showNotice({ text: say, action: back ? { label: "Undo", run: () => void put(back, null, "It's as it was") } : undefined });
  };
  return { put, busy: app.acting === "measure" };
}

/** A short text somebody takes somewhere else. */
export function Take({ text, children }: { text: string; children: ReactNode }) {
  const [copied, copy] = useCopied();
  return (
    <button type="button" className="an-take" title={text} onClick={() => copy(text)}>
      {copied ? <Check /> : <Copy />}
      {copied ? "Copied" : children}
    </button>
  );
}

/** Where it's turned off again, and what else there is to set. */
export const Where = ({ desk, item, children }: { desk: Desk; item: string; children: ReactNode }) => (
  <button type="button" className="an-link" onClick={() => desk.go({ place: "settings", item })}>
    {children}
  </button>
);
