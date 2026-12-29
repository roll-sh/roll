import { drawing, useReducedMotion } from "@roll/brand";
import { useRouter } from "@tanstack/react-router";
import { LucideProvider } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { isComing, pagePanel, scrollStill, stillOf, takeSide, takeStill } from "@/lib/desk-stills";
import { deskMotion, onCrossing } from "@/lib/desk-switch";
import { deskById, deskName, desksState, NEW, useDesks } from "@/lib/desks";
import { useOrgs } from "@/lib/org-scope";
import { DeskIcon } from "./desk-icon";

/** Nothing came or went in the page for this long: it's all there. A canvas puts its cards in a few at a time, closer together than this. */
const QUIET_MS = 150;
/** The same while a part of it still says that it's loading: that part may take its time. */
const STILL_BUSY_MS = 500;
/** A page there's no picture of has this long to put its first things in place. */
const BARE_MS = 120;
/** How long the picture stays at the most. */
const MOST_MS = 3000;
const FADE_MS = 140;

interface Wave {
  canvas: HTMLCanvasElement;
  w: number;
  h: number;
  grid: number;
  sigma: number;
  colors: { dot: string; lit: string };
}

/** The dots where two desks meet: a wave of roll's grid, highest on the seam, where its crest is lit. */
function wave(ctx: CanvasRenderingContext2D, w: number, h: number, f: number, grid: number, sigma: number, { dot, lit }: { dot: string; lit: string }) {
  const seam = w * (1 - f);
  // It rises as the seam comes in from the edge and is gone as it leaves by the other.
  const up = Math.min(1, Math.min(f, 1 - f) / 0.07);
  const swell = up * up * (3 - 2 * up);
  const [from, to] = [Math.max(0, Math.floor((seam - sigma * 3) / grid)), Math.min(w / grid, (seam + sigma * 3) / grid)];
  for (let i = from; i < to; i++) {
    const x = (i + 0.5) * grid;
    for (let y = grid / 2; y < h; y += grid) {
      const off = x - seam + Math.sin(y / 38 + f * 7) * sigma * 0.45;
      const a = Math.exp(-(off * off) / (2 * sigma * sigma)) * swell;
      if (a < 0.04) continue;
      const crest = a > 0.8;
      ctx.fillStyle = crest ? lit : dot;
      ctx.globalAlpha = crest ? a : a * 0.42;
      ctx.beginPath();
      ctx.arc(x, y, 0.6 + a * a * grid * 0.19, 0, 7);
      ctx.fill();
    }
  }
  ctx.globalAlpha = 1;
}

/** A canvas of this size, in the screen's own pixels. */
function sized(canvas: HTMLCanvasElement, rect: { w: number; h: number }) {
  const px = Math.min(2, devicePixelRatio || 1);
  const [w, h] = [Math.round(rect.w * px), Math.round(rect.h * px)];
  if (canvas.width !== w || canvas.height !== h) [canvas.width, canvas.height] = [w, h];
  const ctx = canvas.getContext("2d");
  ctx?.setTransform(px, 0, 0, px, 0, 0);
  ctx?.clearRect(0, 0, rect.w, rect.h);
  return ctx;
}

/** The part of the page's panel that's in the window, inside its border. */
function panelRect(page: HTMLElement) {
  const r = page.getBoundingClientRect();
  const line = page.clientLeft;
  const [x, y] = [r.left + line, Math.max(0, r.top + line)];
  return { x, y, w: r.width - line * 2, h: Math.min(innerHeight, r.bottom - line) - y };
}

/**
 * What a swipe between desks looks like past the sidebar (docs/desks.md), at the document's root so
 * pages come and go under it. The open page slides along with the sidebar and the next desk's comes
 * in beside it, as it was left (`lib/desk-stills.ts`; one that was never open shows its icon and
 * name), and where the two meet a wave of dots goes across both. The still stays over the desk's
 * own page until all of that is there, then fades. With reduced motion there's none of it: the desk is
 * simply there.
 */
export function DeskStage() {
  const router = useRouter();
  const s = useDesks();
  const { orgs } = useOrgs();
  const reduced = useReducedMotion();
  const clip = useRef<HTMLDivElement>(null);
  const main = useRef<HTMLCanvasElement>(null);
  const again = useRef(() => {});
  /** The desks whose pages stand beside the open one now, or over it. */
  const [shown, setShown] = useState<string[]>([]);

  useEffect(() => {
    if (reduced) return;
    const guard = drawing();
    let landing: { id: string; at: number; /** When the desk's own page was first there. */ there: number; /** When something last came or went in it. */ stirred: number } | null = null;
    let frame = 0;
    let moved: HTMLElement[] = [];
    let last = "";
    /** Where everything is, read once a swipe: nothing but the swipe moves while it lasts, and reading it each frame would lay the page out each frame. */
    let laid: { page: HTMLElement; r: ReturnType<typeof panelRect>; waves: Wave[] } | null = null;

    const letGo = (page?: HTMLElement) => {
      if (!moved.length) return;
      delete (page ?? moved[0].parentElement)?.dataset.deskMoving;
      for (const el of moved) el.style.removeProperty("translate");
      moved = [];
    };
    const lay = (page: HTMLElement) => {
      const r = panelRect(page);
      const at = { left: `${r.x}px`, top: `${r.y}px`, width: `${r.w}px`, height: `${r.h}px` };
      Object.assign(clip.current!.style, at, { borderRadius: getComputedStyle(page).borderRadius });
      if (main.current) Object.assign(main.current.style, at);
      // The sidebar's is its own, under its rows.
      const side = [...document.querySelectorAll<HTMLCanvasElement>("[data-desk-wave]")].find((c) => c.clientWidth > 0);
      const waves: Wave[] = [];
      for (const [canvas, w, h, grid, sigma] of [
        [main.current, r.w, r.h, 22, 44],
        [side, side?.clientWidth ?? 0, side?.clientHeight ?? 0, 14, 20],
      ] as const) {
        if (!canvas) continue;
        const { color, fill } = getComputedStyle(canvas);
        waves.push({ canvas, w, h, grid, sigma, colors: { dot: color, lit: fill } });
      }
      return { page, r, waves };
    };
    const draw = () => {
      frame = 0;
      const page = pagePanel();
      const m = deskMotion.get();
      const { current } = desksState();
      const want = [...new Set([...(m ? [m.from, m.to].filter((id) => id !== current) : []), ...(landing ? [landing.id] : [])])];
      if (want.join() !== last) {
        last = want.join();
        setShown(want);
      }
      const box = clip.current;
      if (!m) for (const c of document.querySelectorAll<HTMLElement>(".desk-wave")) c.style.visibility = "hidden";
      if (!page || !box || !want.length) {
        letGo();
        laid = null;
        if (box) box.style.visibility = "hidden";
        return;
      }
      if (!m || laid?.page !== page) {
        letGo();
        laid = lay(page);
      }
      const { r, waves } = laid;
      box.style.visibility = "visible";
      const at = (id: string) => (!m ? 0 : id === m.from ? -m.f * r.w : (1 - m.f) * r.w);
      for (const el of box.children) (el as HTMLElement).style.transform = `translateX(${at((el as HTMLElement).dataset.id!)}px)`;
      if (m && (m.from === current || m.to === current)) {
        if (!moved.length) {
          moved = [...page.children] as HTMLElement[];
          page.dataset.deskMoving = "";
        }
        // On each of them and not on the panel: that would style everything in the page anew each frame.
        for (const el of moved) el.style.translate = `${at(current)}px 0`;
      } else letGo(page);
      if (!m) return;
      for (const { canvas, w, h, grid, sigma, colors } of waves) {
        canvas.style.visibility = "visible";
        const ctx = sized(canvas, { w, h });
        if (ctx) wave(ctx, w, h, m.f, grid, sigma, colors);
      }
    };
    const soon = () => void (frame ||= requestAnimationFrame(guard(draw)));
    again.current = soon;

    /** What comes in on a page of its own is there at once on this one: they've seen it come in with the swipe. */
    const atRest = (el: Element | null | undefined) => {
      for (const a of el?.getAnimations({ subtree: true }) ?? []) if (a.playState !== "finished" && Number.isFinite(a.effect?.getComputedTiming().endTime)) a.finish();
    };
    const stirs = new MutationObserver((all) => {
      const page = pagePanel();
      if (landing && page && all.some((r) => page.contains(r.target))) landing.stirred = performance.now();
    });
    let turn = 0;
    const reveal = () => {
      const { id } = landing!;
      cancelAnimationFrame(turn);
      stirs.disconnect();
      const el = clip.current?.querySelector<HTMLElement>(`[data-id="${CSS.escape(id)}"]`);
      const gone = () => {
        if (landing?.id !== id) return;
        landing = null;
        soon();
      };
      if (!el?.animate) return gone();
      el.animate([{ opacity: 1 }, { opacity: 0 }], { duration: FADE_MS, easing: "ease-out", fill: "forwards" }).finished.then(gone, gone);
    };
    /** The still over the desk's page goes once all of that is there: until then they'd watch it being put together. */
    const wait = () => {
      if (!landing) return;
      const now = performance.now();
      const page = pagePanel();
      const still = stillOf(landing.id);
      soon();
      if (landing.there && page) {
        atRest(page);
        atRest([...document.querySelectorAll("[data-desk-pager]")].find((el) => el.clientWidth));
        // Where they had scrolled to, once the page is high enough for it.
        if (still?.scroll.window && window.scrollY !== still.scroll.window) window.scrollTo(0, still.scroll.window);
        if (still?.scroll.panel && page.scrollTop !== still.scroll.panel) page.scrollTop = still.scroll.panel;
        const quiet = now - Math.max(landing.stirred, landing.there);
        const busy = router.state.status === "pending" || isComing(page);
        // With no picture there's only the desk's name to look at, so the page comes as soon as it can.
        if (still ? quiet > (busy ? STILL_BUSY_MS : QUIET_MS) : now - landing.there > BARE_MS && !(busy && now - landing.there < 4 * BARE_MS)) return reveal();
      }
      if (now - landing.at > MOST_MS) return reveal();
      turn = requestAnimationFrame(guard(wait));
    };
    /** Whoever does something on the page wants that one, however far it is. */
    const touched = (e: Event) => landing?.there && pagePanel()?.contains(e.target as Node) && reveal();
    const offs = [
      deskMotion.subscribe(soon),
      onCrossing({
        leaving: (id) => {
          // Left before its page was all there: the picture they came with is the better one.
          if (id !== NEW && !(landing?.id === id && stillOf(id))) guard(() => (takeStill(id), takeSide(id)))();
        },
        arriving: (id) => {
          cancelAnimationFrame(turn);
          const now = performance.now();
          landing = { id, at: now, there: 0, stirred: now };
          stirs.observe(document.body, { childList: true, subtree: true });
          soon();
          // Its page may be the one that's open (Home to Home): then nothing's on its way.
          requestAnimationFrame(() => requestAnimationFrame(() => landing && router.state.status === "idle" && (landing.there ||= performance.now())));
          wait();
        },
      }),
      router.subscribe("onRendered", () => landing && (landing.there ||= performance.now())),
    ];
    addEventListener("resize", relay);
    addEventListener("pointerdown", touched, true);
    addEventListener("wheel", touched, { capture: true, passive: true });
    function relay() {
      laid = null;
      soon();
    }
    return () => {
      offs.forEach((off) => off());
      removeEventListener("resize", relay);
      removeEventListener("pointerdown", touched, true);
      removeEventListener("wheel", touched, true);
      stirs.disconnect();
      cancelAnimationFrame(frame);
      cancelAnimationFrame(turn);
      letGo();
    };
  }, [reduced, router]);

  // Drawn at once where it stands: a layer that just came is placed before it's seen.
  useEffect(() => {
    if (shown.length) again.current();
  }, [shown]);

  if (reduced || typeof document === "undefined") return null;
  return createPortal(
    <LucideProvider strokeWidth={1.5}>
      <div data-agents aria-hidden className="desk-stage print:hidden">
        <div ref={clip} className="desk-clip" style={{ visibility: "hidden" }}>
          {shown.map((id) => (
            <div key={id} data-id={id} className="absolute inset-0 overflow-hidden bg-canvas" style={{ transform: "translateX(110%)" }}>
              <Picture id={id} />
              {!stillOf(id) && (
                <div className="absolute inset-0 grid place-items-center">
                  <div className="flex flex-col items-center gap-4 text-fg">
                    <DeskIcon desk={deskById(s, id) ?? s.desks[0]} size={44} />
                    <span className="text-[22px] font-semibold tracking-[-0.04em]">{deskName(deskById(s, id) ?? s.desks[0], orgs)}</span>
                  </div>
                </div>
              )}
            </div>
          ))}
        </div>
        <canvas ref={main} className="desk-wave fixed z-30" style={{ visibility: "hidden" }} />
      </div>
    </LucideProvider>,
    document.body,
  );
}

/** A desk's page as it was left, the size it was. */
function Picture({ id }: { id: string }) {
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const still = stillOf(id);
    if (!still || !box.current) return;
    box.current.append(still.el);
    // Its edge is under the panel's own: one pixel off, and everything would move by it once the page itself is there.
    still.el.style.cssText = `position:absolute;left:${-still.line}px;right:${-still.line}px;top:${-still.line - still.top}px;height:${still.height}px`;
    scrollStill(still);
  }, [id]);
  return <div ref={box} inert className="contents" />;
}
