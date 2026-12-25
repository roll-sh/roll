import { Bot, Eye, KeyRound, LayoutGrid, Package, Plug, type LucideIcon } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState, type RefObject } from "react";
import type { AuditEvent } from "@/lib/access-api";
import { didOf, laneOf, linesOf, plural, SPANS, type Bead, type Span, type Touched } from "@/lib/access-lanes";
import { plain, type Names } from "@/lib/access-words";
import { HoverCard, tip } from "../hover";
import { Link } from "../link";
import { Face } from "../resource/face";
import { ProjectIcon } from "../workspace/project-icon";
import { didSaid } from "./connection";
import { Saying } from "./names";
import { clock } from "./shell";

/** The products that aren't a card on a canvas. */
const PLAIN: Record<string, LucideIcon> = { workspace: LayoutGrid, agents: Bot, access: Plug, previews: Eye, packages: Package };

/** What a thing looks like: its card's logo, its project's icon, or its product's sign. */
export function ThingFace({ of, size }: { of: Touched; size: number }) {
  if (of.project)
    return (
      <span className="block" style={{ width: size, height: size }}>
        <ProjectIcon project={of.project} className="size-full" />
      </span>
    );
  if (of.kind) return <Face kind={of.kind} logo={of.logo} size={size} />;
  const Sign = (of.product && PLAIN[of.product]) || KeyRound;
  return <Sign aria-hidden size={size} strokeWidth={1.5} className="block text-muted" />;
}

/** How wide an element is, to tell which beads stand too close. */
export function useWide(ref: RefObject<HTMLElement | null>): number {
  const [wide, setWide] = useState(0);
  useLayoutEffect(() => {
    if (ref.current) setWide(ref.current.clientWidth);
  }, [ref]);
  useEffect(() => {
    if (!ref.current || typeof ResizeObserver === "undefined") return;
    const seen = new ResizeObserver(([e]) => setWide(Math.round(e.contentRect.width)));
    seen.observe(ref.current);
    return () => seen.disconnect();
  }, [ref]);
  return wide;
}

const weekday = new Intl.DateTimeFormat("en-US", { weekday: "short" });
const left = (t: number, from: number, to: number) => `${((t - from) / (to - from)) * 100}%`;

/** The hours (or days) over the lanes, and now at their end. */
export function Axis({ span, to }: { span: Span; to: number }) {
  const from = to - SPANS[span].ms;
  return (
    <div aria-hidden className="relative h-7 text-[11.5px] text-subtle tabular-nums">
      {linesOf(span, to).map((t, i) => (
        <span key={t} className={`absolute bottom-1.5 -translate-x-1/2 ${i % 2 || t > to - SPANS[span].ms * 0.14 ? "max-sm:hidden" : ""}`} style={{ left: `max(${left(t, from, to)}, 1.1rem)` }}>
          {span === "week" ? weekday.format(t) : clock(t)}
        </span>
      ))}
      <span className="absolute right-0 bottom-1.5 text-accent">Now</span>
    </div>
  );
}

/**
 * What one connection did, from the window's start to now: columns for what it only looked at, in
 * the colour of the kind of thing, and a mark with the thing's logo for each it made or changed.
 * `lit`: the thing that's pointed at above; everything else steps back.
 */
export function Lane({ name, rows, span, to, readFrom, busy, touched, names, lit }: { name: string; rows: AuditEvent[]; span: Span; to: number; readFrom: number; busy: boolean; touched: (e: AuditEvent) => Touched; names: Names; lit: string | null }) {
  const box = useRef<HTMLDivElement>(null);
  const wide = useWide(box);
  const from = to - SPANS[span].ms;
  const byKey = new Map<string, Touched>();
  const keyOf = (e: AuditEvent) => {
    const t = touched(e);
    if (!byKey.has(t.key)) byKey.set(t.key, t);
    return t.key;
  };
  const { bars, beads } = laneOf(rows, from, to, wide || 600, keyOf);
  const most = Math.max(4, ...bars.map((b) => b.count));
  return (
    <div ref={box} className="relative h-full min-h-13 min-w-0" aria-label={`What ${name} did ${SPANS[span].says}`} role="group">
      {linesOf(span, to).map((t) => (
        <i key={t} aria-hidden className="absolute inset-y-0 w-px bg-line" style={{ left: left(t, from, to) }} />
      ))}
      <i aria-hidden className="absolute inset-y-0 right-0 w-px bg-accent/50" />
      {readFrom > from + 60_000 && (
        <span aria-hidden title="Older than this page reads: it's in Everything they did" className="absolute inset-y-0 left-0 bg-fg/[0.03]" style={{ width: left(readFrom, from, to) }} />
      )}
      <div className="lane-in absolute inset-0">
        {bars.map((b) => {
          const of = byKey.get(b.key);
          return (
            <i
              key={b.at}
              aria-hidden
              {...tip(plural(b.count, "look"), `${of?.name ? `${of.name}, ` : ""}${(span === "week" ? day.format : clock)(from + b.at * (to - from))}`)}
              className="pointer-events-auto absolute bottom-0 h-6 w-[5px] -translate-x-1/2"
              style={{ left: `${b.at * 100}%` }}
            >
              <i className="absolute inset-x-px bottom-0 rounded-t-[1.5px] transition-opacity duration-150" style={{
                height: 3 + Math.round(15 * Math.sqrt(b.count / most)),
                background: of?.kind ? `var(--kind-${of.kind}, var(--muted))` : "var(--subtle)",
                opacity: lit === null ? 0.75 : lit === b.key ? 1 : 0.15,
              }} />
            </i>
          );
        })}
        {wide > 0 && beads.map((b) => <BeadMark key={b.rows.at(-1)!.id} bead={b} name={name} touched={touched} names={names} lit={lit} span={span} />)}
      </div>
      {busy && <i aria-hidden className="pulse-dot absolute right-[-3.5px] bottom-[-3.5px] z-10 size-2 rounded-full bg-accent" />}
    </div>
  );
}

const day = new Intl.DateTimeFormat("en-US", { weekday: "short", hour: "2-digit", minute: "2-digit", hourCycle: "h23" });

function BeadMark({ bead, name, touched, names, lit, span }: { bead: Bead; name: string; touched: (e: AuditEvent) => Touched; names: Names; lit: string | null; span: Span }) {
  // The thing that's pointed at above; else something refused shows through what else happened beside it.
  const told = (lit !== null && bead.rows.find((e) => touched(e).key === lit)) || (bead.rows.find((e) => didOf(e) === "refused") ?? bead.rows[0]);
  const of = touched(told);
  const did = didOf(told);
  const on = lit === null || bead.rows.some((e) => touched(e).key === lit);
  const edge = did === "refused" ? "border-danger" : did === "asked" ? "border-accent" : "border-line-3";
  return (
    <span className={`absolute bottom-0 flex -translate-x-1/2 flex-col items-center transition-opacity duration-150 focus-within:z-20 hover:z-20 ${on ? "" : "opacity-20"}`} style={{ left: `${bead.at * 100}%` }}>
      <HoverCard tap width={320} className={`bead pointer-events-auto relative grid size-[27px] cursor-pointer place-items-center rounded-[9px] border bg-raised transition-transform duration-150 ease-out hover:-translate-y-0.5 motion-reduce:transition-none ${edge}`} card={() => <BeadCard bead={bead} touched={touched} names={names} span={span} />}>
        <ThingFace of={of} size={15} />
        <span className="sr-only">{`${name}: ${bead.rows.slice(0, 3).map((e) => plain(didSaid(e, names))).join(", ")}${bead.rows.length > 3 ? ` and ${bead.rows.length - 3} more` : ""}`}</span>
        {bead.rows.length > 1 && (
          <span aria-hidden className="absolute -top-1.5 -right-1.5 grid h-3.5 min-w-3.5 place-items-center rounded-full bg-fg px-[3px] text-[9px] leading-none font-semibold text-bg tabular-nums">
            {bead.rows.length > 99 ? "99+" : bead.rows.length}
          </span>
        )}
      </HoverCard>
      <i aria-hidden className={`block h-5 w-px max-lg:h-4 ${did === "refused" ? "bg-danger" : did === "asked" ? "bg-accent" : "bg-line-3"}`} />
    </span>
  );
}

/** What a mark stands for, line by line, each with the way to its thing. */
function BeadCard({ bead, touched, names, span }: { bead: Bead; touched: (e: AuditEvent) => Touched; names: Names; span: Span }) {
  const shown = bead.rows.slice(0, 7);
  return (
    <ul className="space-y-2.5">
      {shown.map((e) => {
        const of = touched(e);
        const said = <Saying {...didSaid(e, names)} />;
        return (
          <li key={e.id} className="flex items-start gap-2.5 text-[13px] leading-[1.35]">
            <span className="grid h-[1.35em] w-4 shrink-0 place-items-center">
              <ThingFace of={of} size={14} />
            </span>
            <span className="min-w-0 flex-1 text-muted [overflow-wrap:anywhere]">
              {of.href ? (
                <Link href={of.href} className="hover:text-fg">
                  {said}
                </Link>
              ) : (
                said
              )}
            </span>
            <span className="shrink-0 text-[12px] text-subtle tabular-nums">{span === "week" ? day.format(e.at) : clock(e.at)}</span>
          </li>
        );
      })}
      {bead.rows.length > shown.length && <li className="pl-6.5 text-[12.5px] text-subtle">And {bead.rows.length - shown.length} more</li>}
    </ul>
  );
}
