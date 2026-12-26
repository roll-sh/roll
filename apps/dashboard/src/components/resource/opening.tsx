import { memo, useLayoutEffect, useRef, type ReactNode } from "react";
import { cardOf } from "./calm";
import { drawing, number } from "./flight";

/** How long opening and closing take. What's on the page reads long before that. */
const length = { in: 180, out: 140 };
/** How long its contents and its ground take, each on a clock of its own. */
const fades = { in: { seen: 64, ground: 48 }, out: { seen: 56, ground: 120 } };
const frame = 1000 / 60;
const mix = (a: number, b: number, t: number) => a + (b - a) * t;
const clamp = (t: number) => Math.max(0, Math.min(1, t));

type At = { move: number; seen: number; ground: number };

/** Measured once, before the first frame; turning round halfway keeps the same ends. */
function measure(root: HTMLElement, card: HTMLElement, drawn: boolean, last: { chart?: Element }) {
  const page = root.getBoundingClientRect();
  const row = card.getBoundingClientRect();
  const k = row.width / card.offsetWidth;
  const x = row.left - page.left;
  const y = row.top - page.top;
  const el = <T extends Element = HTMLElement>(q: string) => root.querySelector<T>(q)!;
  const ground = el(".rp-ground");
  const edge = el<SVGRectElement>(".rp-frame rect");
  const title = el(".rp-title");
  const head = title.parentElement!;
  const name = title.getBoundingClientRect();
  const start = card.querySelector("[data-card-title]")!.getBoundingClientRect();
  const contents = [...head.children, ...root.querySelectorAll(":scope > .rp-room")].filter((c) => c !== title) as HTMLElement[];

  const state = head.querySelector<HTMLElement>(":scope > .rp-state");
  const plans = drawn ? [number(root, card), drawing(root, card, last)] : [];

  // What else the card shows leaves as it grows: a copy, since the card itself stays where it is.
  const ghost = document.createElement("div");
  ghost.className = "rp-ghost";
  const copy = card.cloneNode(true) as HTMLElement;
  copy.removeAttribute("data-card-key");
  copy.style.cssText = `left:0;top:0;width:${card.offsetWidth}px;height:${card.offsetHeight}px;transform-origin:0 0`;
  ghost.append(copy);
  const air = el(".rp-air");
  air.append(ghost);
  const flights = plans.flatMap((plan) => plan?.(air, ghost) ?? []);

  return {
    paint({ move, seen, ground: cover }: At) {
      ground.style.opacity = String(cover);
      const left = mix(x, 1, move);
      const top = mix(y, 1, move);
      edge.setAttribute("x", String(left));
      edge.setAttribute("y", String(top));
      edge.setAttribute("width", String(mix(x + row.width, page.width - 1, move) - left));
      edge.setAttribute("height", String(mix(y + row.height, page.height * 0.62, move) - top));
      edge.style.opacity = String(1 - clamp((move - 0.2) / 0.75));
      copy.style.transform = `translate(${left}px,${top}px) scale(${k})`;
      // Until its page is drawn, what the card says stays.
      ghost.style.opacity = String(drawn ? 1 - seen : 1);
      title.style.transform = `translate(${mix(start.left - name.left, 0, move)}px,${mix(start.top - name.top, 0, move)}px) scale(${mix(start.height / name.height, 1, move)})`;
      for (const flight of flights) flight.paint(move, move);
      for (const node of contents) node.style.opacity = String(seen);
      // Its name comes in over where its state stands.
      if (state) state.style.opacity = String(seen * clamp((move - 0.75) / 0.2));
    },
    dispose() {
      flights.forEach((f) => f.dispose());
      ghost.remove();
      for (const node of [ground, title, ...contents]) {
        node.style.removeProperty("opacity");
        node.style.removeProperty("transform");
      }
    },
  };
}

/** A card opens on a press and a button on a click: either way, what's there is what was meant. */
function under(x: number, y: number) {
  const el = document.elementFromPoint(x, y);
  const card = el?.closest<HTMLElement>("[data-card-key]");
  const own = el?.closest<HTMLElement>("button, a");
  if (own && (!card || card.contains(own))) own.click();
  else card?.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
}

/** What a page stands on. First in it, so it's back at the top before its places go to what the address names and before anything is measured. */
function Ground({ anew }: { anew: boolean }) {
  const at = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (anew) for (const el of at.current!.parentElement!.querySelectorAll(".rp-body, .rp-body *")) if (el.scrollTop) el.scrollTop = 0;
  }, [anew]);
  return <div className="rp-ground" ref={at} />;
}

type Props = {
  id: string;
  /** Open, or on its way in or out. Otherwise it's drawn out of sight, ready to be. */
  up: boolean;
  closing: boolean;
  /** Nothing moves: it came with the address, or whoever looks asked for that. */
  still: boolean;
  /** Opened from the canvas, so it starts at the top wherever it was left. */
  anew: boolean;
  /** Its page is there, and not just its top row. */
  drawn: boolean;
  done: () => void;
  children: ReactNode;
};
/**
 * A card that has grown into its page. It opens out of the card and closes back into it, and turns round
 * wherever it is. It can be used from its first frame: a press, a key or the wheel ends the movement.
 */
export const Opened = memo(function Opened({ id, up, closing, still, anew, drawn, done, children }: Props) {
  const root = useRef<HTMLDivElement>(null);
  const at = useRef<At>({ move: 0, seen: 0, ground: 0 });
  const last = useRef<{ chart?: Element }>({});
  const had = useRef(drawn);
  useLayoutEffect(() => {
    const page = root.current!;
    const to = closing ? 0 : 1;
    const rest = { move: to, seen: to, ground: to };
    if (!up) at.current = { move: 0, seen: 0, ground: 0 };
    if (had.current !== drawn) at.current.seen = 0;
    had.current = drawn;
    if (!up) return;
    // Its last frame out hid it. Opened again right then, it was never told that it's back.
    if (!closing) delete page.dataset.off;
    const card = cardOf(id);
    if (still || !card) {
      at.current = rest;
      if (closing) done();
      return;
    }
    if (at.current.move === to && at.current.seen === to) return closing ? done() : undefined;
    const way = closing ? "out" : "in";
    page.dataset.moving = way;
    const effect = measure(page, card, drawn, last.current);
    const from = at.current.move;
    // The first frame is already on its way.
    let time = 0;
    let before = 0;
    let raf = 0;
    const fade = (key: "seen" | "ground", dt: number) => clamp(at.current[key] + (closing ? -dt : dt) / fades[way][key]);
    function advance(dt: number) {
      time += dt;
      const left = (1 - clamp(time / length[way])) ** 3;
      at.current = { move: to + (from - to) * left, seen: fade("seen", dt), ground: fade("ground", dt) };
      effect.paint(at.current);
      if (!left && at.current.seen === to && at.current.ground === to) end();
    }
    function next(now: number) {
      raf = requestAnimationFrame(next);
      advance(Math.min(now - (before || now - frame), before ? 50 : frame));
      before = now;
    }
    function end() {
      at.current = rest;
      cancelAnimationFrame(raf);
      // What its card says stands in until the page is there.
      if (!drawn && !closing) return effect.paint(rest);
      if (!closing) return stop();
      // Out of sight at once; hiding it for good is work for the next frame.
      page.dataset.off = "";
      stop();
      raf = requestAnimationFrame(done);
    }
    function stop() {
      cancelAnimationFrame(raf);
      effect.dispose();
      delete page.dataset.moving;
      removeEventListener("keydown", hurry, true);
      page.removeEventListener("pointerdown", hurry, true);
      page.removeEventListener("wheel", hurry, true);
    }
    function hurry(e: Event) {
      if (!closing) {
        if ((e as KeyboardEvent).key !== "Escape" && !(e.target as Element).closest?.(".rp-back")) end();
      } else if (e.type === "pointerdown") {
        // It was meant for what's under the page, which is out of the way when the button is let go.
        end();
        addEventListener("click", ({ clientX, clientY }) => under(clientX, clientY), { once: true, capture: true });
      }
    }
    addEventListener("keydown", hurry, true);
    page.addEventListener("pointerdown", hurry, true);
    page.addEventListener("wheel", hurry, { capture: true, passive: true });
    raf = requestAnimationFrame(next);
    advance(frame);
    return stop;
  }, [id, up, closing, still, drawn, done]);
  return (
    // Laid out ahead, a field in it that focuses itself would take what somebody types on the open page.
    <div className="rp-page" ref={root} tabIndex={-1} data-page={id} data-off={!up || undefined} inert={!up}>
      <Ground anew={anew} />
      <svg className="rp-frame" aria-hidden>
        <rect rx="12" />
      </svg>
      {children}
      {/* What flies goes in here: beside the page it would have all of it restyled. */}
      <div className="rp-air" />
    </div>
  );
});
