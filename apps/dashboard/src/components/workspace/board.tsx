import { GitPullRequest, HardDrive, LoaderCircle } from "lucide-react";
import { useEffect, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import type { ResourceKind } from "@/lib/workspace-api";
import { CARD_H, CARD_W, KIND_BLURB, KIND_LABEL, type ResourceView } from "@/lib/workspace-resources";
import type { Staged } from "@/lib/workspace-store";
import { KindTile } from "./kind";

/** A card on the board: a placed resource (with its view) or a staged one. */
export type Card =
  | { type: "placed"; key: string; x: number; y: number; view: ResourceView }
  | { type: "staged"; key: string; x: number; y: number; staged: Staged };

const DOT: Record<string, string> = {
  online: "bg-ok",
  idle: "bg-subtle",
  starting: "bg-accent animate-pulse motion-reduce:animate-none",
  missing: "bg-danger",
  failed: "bg-danger",
};

/** A phone's width: the canvas is a list there. */
const NARROW = "(max-width: 639px)";

function useNarrow() {
  const [narrow, setNarrow] = useState(false);
  useEffect(() => {
    const m = window.matchMedia(NARROW);
    setNarrow(m.matches);
    const on = () => setNarrow(m.matches);
    m.addEventListener("change", on);
    return () => m.removeEventListener("change", on);
  }, []);
  return narrow;
}

/**
 * The project's canvas: cards where the workspace put them, on the dot grid. Drag a card to move
 * it (the position is saved on release), click one to open it. On a phone the same cards are one
 * column in reading order (by row, then column), full width and scrolled by touch: at their
 * desktop positions they sat half off a 390 px screen, and dragging there fought scrolling.
 */
export function Board({
  cards,
  edges = [],
  shift = 0,
  selected,
  onSelect,
  onMove,
  children,
}: {
  cards: Card[];
  /** Cards joined by a line (a service and what it links), by key. */
  edges?: [string, string][];
  /** Move the cards right by this much (a panel open on the left), sliding with it. */
  shift?: number;
  selected: string | null;
  onSelect: (key: string | null) => void;
  onMove: (card: Card, x: number, y: number) => void;
  children?: React.ReactNode;
}) {
  const narrow = useNarrow();
  const width = Math.max(0, ...cards.map((c) => c.x + CARD_W)) + 160;
  const height = Math.max(0, ...cards.map((c) => c.y + CARD_H)) + 160;
  if (narrow) {
    const order = [...cards].sort((a, b) => a.y - b.y || a.x - b.x);
    return (
      <div className="absolute inset-0 overflow-y-auto bg-[radial-gradient(var(--line-3)_1px,transparent_1.3px)] [background-size:20px_20px]" onPointerDown={(e) => e.target === e.currentTarget && onSelect(null)}>
        <div className="flex flex-col gap-3 p-4">
          {order.map((c) => (
            <Node key={c.key} card={c} selected={selected === c.key} onSelect={() => onSelect(c.key)} onMove={() => {}} flow />
          ))}
          {/* The previews overlay is drawn at canvas positions, which a list doesn't have. */}
        </div>
      </div>
    );
  }
  return (
    <div
      className="absolute inset-0 overflow-auto bg-[radial-gradient(var(--line-3)_1px,transparent_1.3px)] [background-size:20px_20px] [scrollbar-width:thin]"
      onPointerDown={(e) => e.target === e.currentTarget && onSelect(null)}
    >
      <div
        className="relative min-h-full min-w-full transition-transform duration-300 ease-drawer motion-reduce:transition-none"
        style={{ width, height, transform: shift ? `translateX(${shift}px)` : undefined }}
        onPointerDown={(e) => e.target === e.currentTarget && onSelect(null)}>
        <Edges cards={cards} edges={edges} />
        {cards.map((c) => (
          <Node key={c.key} card={c} selected={selected === c.key} onSelect={() => onSelect(c.key)} onMove={(x, y) => onMove(c, x, y)} />
        ))}
        {children}
      </div>
    </div>
  );
}

/** The lines between joined cards: from the right edge of one to the left edge of the other,
 *  a soft curve in hairline ink under the cards. */
function Edges({ cards, edges }: { cards: Card[]; edges: [string, string][] }) {
  if (!edges.length) return null;
  const at = new Map(cards.map((c) => [c.key, c]));
  const mid = CARD_H / 2;
  return (
    <svg className="pointer-events-none absolute inset-0 h-full w-full overflow-visible" aria-hidden>
      {edges.map(([a, b]) => {
        const from = at.get(a);
        const to = at.get(b);
        if (!from || !to) return null;
        // From whichever side faces the other card.
        const leftToRight = from.x <= to.x;
        const x1 = leftToRight ? from.x + CARD_W : from.x;
        const x2 = leftToRight ? to.x : to.x + CARD_W;
        const [y1, y2] = [from.y + mid, to.y + mid];
        const bend = Math.max(40, Math.abs(x2 - x1) / 2) * (leftToRight ? 1 : -1);
        return (
          <path
            key={`${a}>${b}`}
            d={`M${x1},${y1} C${x1 + bend},${y1} ${x2 - bend},${y2} ${x2},${y2}`}
            fill="none"
            stroke="var(--line-3)"
            strokeWidth={1.25}
            strokeDasharray="4 3"
          />
        );
      })}
    </svg>
  );
}

function Node({ card, selected, onSelect, onMove, flow = false }: { card: Card; selected: boolean; onSelect: () => void; onMove: (x: number, y: number) => void; flow?: boolean }) {
  const el = useRef<HTMLDivElement>(null);

  const down = (e: ReactPointerEvent<HTMLDivElement>) => {
    // In the phone's list a card is tapped, never dragged (the finger scrolls the list).
    if (flow) return;
    if (e.button !== 0 || !el.current) return;
    const node = el.current;
    const start = { x: e.clientX, y: e.clientY };
    let at = { x: card.x, y: card.y };
    let moved = false;
    node.setPointerCapture(e.pointerId);
    const move = (ev: PointerEvent) => {
      const dx = ev.clientX - start.x;
      const dy = ev.clientY - start.y;
      if (!moved && Math.hypot(dx, dy) < 4) return;
      moved = true;
      node.dataset.dragging = "";
      at = { x: Math.max(0, Math.round(card.x + dx)), y: Math.max(0, Math.round(card.y + dy)) };
      node.style.transform = `translate(${at.x - card.x}px, ${at.y - card.y}px)`;
    };
    const up = () => {
      node.removeEventListener("pointermove", move);
      node.removeEventListener("pointerup", up);
      node.removeEventListener("pointercancel", up);
      delete node.dataset.dragging;
      node.style.transform = "";
      if (moved) onMove(at.x, at.y);
      else onSelect();
    };
    node.addEventListener("pointermove", move);
    node.addEventListener("pointerup", up);
    node.addEventListener("pointercancel", up);
  };

  const staged = card.type === "staged" ? card.staged : null;
  const view = card.type === "placed" ? card.view : null;
  const kind: ResourceKind = staged ? staged.kind : view!.kind;

  return (
    <div
      ref={el}
      onPointerDown={down}
      onKeyDown={(e) => (e.key === "Enter" || e.key === " ") && (e.preventDefault(), onSelect())}
      tabIndex={0}
      role="button"
      aria-pressed={selected}
      onClick={flow ? onSelect : undefined}
      className={`group rise outline-none select-none ${flow ? "relative w-full cursor-pointer" : "absolute cursor-grab touch-none data-[dragging]:z-10 data-[dragging]:cursor-grabbing"}`}
      style={flow ? undefined : { left: card.x, top: card.y, width: CARD_W }}
    >
      <div
        className={`rounded-[10px] border bg-sheet shadow-card inset-shadow-highlight transition-[border-color,box-shadow] duration-150 group-hover:shadow-card-hover group-focus-visible:border-accent/70 group-data-[dragging]:shadow-card-hover ${
          staged
            ? `border-dashed ${staged.phase === "failed" ? "border-danger/60" : "border-accent/60"} bg-sheet/80`
            : selected
              ? "border-accent/70"
              : "border-line-2 group-hover:border-line-3"
        }`}
      >
        <div className="flex items-start gap-2 px-2.5 pt-2.5 pb-2">
          <KindTile kind={kind} />
          <div className="min-w-0 flex-1 leading-tight">
            <div className="truncate text-[12.5px] font-semibold tracking-[-0.01em]">{staged ? staged.name : view!.name}</div>
            <div className="mt-0.5 truncate font-mono text-[10.5px] text-muted">{staged ? KIND_BLURB[kind] : view!.sub}</div>
          </div>
        </div>
        <div className="flex items-center gap-1.5 border-t border-line px-2.5 py-1.5 text-[11px] whitespace-nowrap text-muted">
          {staged ? (
            staged.phase === "creating" ? (
              <>
                <LoaderCircle className="size-3.5 animate-spin text-accent motion-reduce:animate-none" />
                Creating
              </>
            ) : staged.phase === "failed" ? (
              <>
                <i className="size-1.5 rounded-full bg-danger" />
                <span className="truncate text-danger">Failed · {staged.error}</span>
              </>
            ) : (
              <>
                <i className="size-1.5 rounded-full shadow-[inset_0_0_0_1.25px_var(--accent)]" />
                Staged · {KIND_LABEL[kind]}
              </>
            )
          ) : (
            <>
              <i className={`size-1.5 shrink-0 rounded-full ${DOT[view!.state]}`} />
              <span className="truncate">
                {view!.stateLabel}
                {view!.note && <span className="font-mono text-[10.5px] text-subtle"> · {view!.note}</span>}
                {!!view!.toDeploy?.length && <span className="text-accent"> · changes to deploy</span>}
              </span>
              <span className="ml-auto font-mono text-[10.5px] text-subtle">{view!.meta}</span>
            </>
          )}
        </div>
      </div>
      {view?.attached && (
        <div className="mx-3 flex items-center gap-1.5 rounded-b-lg border border-t-0 border-line-2 bg-canvas px-2 py-1 font-mono text-[10px] text-muted">
          {view.kind === "repo" ? <GitPullRequest className="size-3.5" /> : <HardDrive className="size-3.5" />}
          <span className="truncate">{view.attached}</span>
        </div>
      )}
    </div>
  );
}
