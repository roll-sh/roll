import { useReducedMotion } from "@roll/brand";
import { useEffect, useRef, useState, type ComponentType, type CSSProperties } from "react";
import { BotAvatar } from "@/components/bots/bot-avatar";
import type { Bot } from "./bots";
import { useInView, useSeen } from "./in-view";
import { WIDE } from "./layout";
import { FOCUS } from "./nav-panels";
import "./cost-rows.css";

export type Cost = {
  name: string;
  /** A month, in dollars. */
  usd: number;
  /** How much of it is only for starting jobs. */
  starts?: number;
  /** What of theirs it's the price of, where they have more than one. */
  what?: string;
  /** Another of roll's own prices. */
  ours?: boolean;
  url?: string;
  Mark?: ComponentType<{ className?: string }>;
};

const count = (n: number) => n.toLocaleString("en-US");
export const usd = (n: number) => (n < 10 ? `$${n.toFixed(2)}` : `$${count(Math.round(n))}`);

/** The most blocks a row has. */
const BLOCKS = 40;

/**
 * What a month costs on roll and elsewhere, a row of blocks for everybody. A block is what it costs on roll, or
 * a few times that where a row would have too many, so the rows are at scale whatever the month. They're laid at one
 * pace, so roll's is done first. Only roll's prices are in the accent, the first one large; everybody else's is grey,
 * beside its name.
 */
export function CostRows({ month, ours, what, others, label, bot }: { /** Lays them again when it changes. */ month: string; ours: number; what?: string; others: readonly Cost[]; label: string; bot: Bot }) {
  const chart = useRef<HTMLDivElement>(null);
  const seen = useSeen(chart);
  const inView = useInView(chart);
  const reduced = useReducedMotion();
  const highestUsd = Math.max(...others.map((o) => o.usd));
  const block = ours * Math.max(1, Math.ceil(highestUsd / ours / BLOCKS));
  const most = highestUsd / block;
  const highest = Math.ceil(most);
  // The page comes with every row whole. They're laid once they're looked at, and again for another month.
  const [at, setAt] = useState({ month, laid: Infinity });
  useEffect(() => setAt({ month, laid: reduced ? Infinity : 0 }), [month, reduced]);
  const laid = at.month === month ? at.laid : 0;
  useEffect(() => {
    if (!seen || !inView || laid >= highest) return;
    const timer = setTimeout(() => setAt({ month, laid: laid + 1 }), laid ? 105 : 450);
    return () => clearTimeout(timer);
  }, [month, seen, inView, laid, highest]);
  const busy = laid < highest;

  return (
    <div ref={chart} className={`${WIDE} cr-chart`} style={{ "--most": most } as CSSProperties}>
      <div className="cr-row cr-ours cr-first">
        <p>roll{what && <small>{what}</small>}</p>
        <div aria-hidden className="cr-blocks" key={month}>{laid > 0 && <i style={{ "--part": ours / block } as CSSProperties} />}</div>
        <p className="cr-figure"><b>{usd(ours)}</b> <span>a month</span></p>
        <div aria-hidden className="cr-sitter">
          <BotAvatar
            owner="roll" handle={bot.seed} avatar={{ kind: "generated", seed: bot.seed, color: bot.color }} size={130}
            className="size-full" state={busy ? "working" : "done"} activity={busy ? "running" : null} asleep={false} paused={!inView}
          />
        </div>
      </div>
      <ul aria-label={label}>
        {others.map((o) => {
          const blocks = o.usd / block;
          const up = Math.min(laid, blocks);
          const paid = (o.usd - (o.starts ?? 0)) / block;
          const name = <>{o.Mark && <o.Mark className="size-4" />}<span>{o.name}</span>{o.what && <small>{o.what}</small>}</>;
          return (
            <li key={o.name} className={`cr-row ${o.ours ? "cr-ours" : ""}`}>
              {o.url ? <a href={o.url} target="_blank" rel="noreferrer" className={FOCUS}>{name}</a> : <p>{name}</p>}
              <span className="sr-only">: {usd(o.usd)}{o.starts ? `, ${usd(o.starts)} of it for starts` : ""}</span>
              <div aria-hidden className="cr-blocks" key={month}>
                {Array.from({ length: Math.ceil(up) }, (_, k) => (
                  <i key={k} data-starts={(o.starts && k >= Math.round(paid)) || undefined} style={blocks - k < 1 ? ({ "--part": blocks - k } as CSSProperties) : undefined} />
                ))}
              </div>
              <span aria-hidden className="cr-price">{usd(up * block)}{o.starts && !busy ? <small className="rise">{usd(o.starts)} of it for starts</small> : null}</span>
            </li>
          );
        })}
      </ul>
    </div>
  );
}
