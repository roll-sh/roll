import { SANS } from "../building/palette";
import type { Saying } from "./saying";
import type { World } from "./world";

interface Layer {
  el: HTMLElement;
  head: HTMLElement;
  lines: HTMLElement[];
  sub: HTMLElement;
  act: HTMLElement;
}

/**
 * The words in the sky, twice: as they're read, and once more in the colour that shows on the sun
 * or the moon, cut to its disc. They pass behind the words, which turn over where they cross.
 */
export class Words {
  shown: Saying | null = null;
  private readonly layers: Layer[];
  private readonly meter = document.createElement("canvas").getContext("2d");
  private rolled = 0;
  private rim = 0;
  private wide = 0;
  private size = 1;

  constructor(private readonly v: World, say: HTMLElement, over: HTMLElement) {
    this.layers = [say, over].map((el) => ({
      el,
      head: el.querySelector<HTMLElement>("[data-head]")!,
      lines: [...el.querySelectorAll<HTMLElement>("[data-line]")],
      sub: el.querySelector<HTMLElement>("[data-sub]")!,
      act: el.querySelector<HTMLElement>("[data-act]")!,
    }));
  }

  /** A line's width at a size of 1. */
  private ems(s: string) {
    if (!this.meter) return s.length / 2;
    this.meter.font = `600 100px ${SANS}`;
    return this.meter.measureText(s).width / 100 - 0.058 * s.length;
  }

  /** Whether it's saying something else now. */
  set(s: Saying): boolean {
    const { v, shown } = this;
    const same = shown?.a === s.a && shown.b === s.b && shown.at === s.at && shown.room === s.room;
    if (same && shown.sub === s.sub && shown.act === s.act && this.rim === v.rim0 && this.wide === v.w) return false;
    // Hours that rush past are swapped without a roll, or they'd pile up.
    const rolls = shown !== null && !v.still && v.now - this.rolled > 0.22;
    this.rolled = v.now;
    this.rim = v.rim0;
    this.wide = v.w;
    this.shown = s;
    this.lay(s, rolls);
    return !same;
  }

  private lay(s: Saying, rolls: boolean) {
    const { w, h, mob, short, rim0, P0 } = this.v;
    const split = s.at === "split" && !this.v.upright;
    // On its side there's no room at the left only where the calendar stands.
    const right = s.at === "r" && !mob && (!short || s.id === "nap" || s.id === "own");
    // On a phone everything starts at the left, but the last words, which go around the planet.
    const left = s.at === "l" || (mob ? s.at !== "split" : short && !right && !split);
    const pad = mob ? 20 : Math.max(48, (w - 1440) / 2 + 48);
    const room = split ? w / 2 - Math.min(w, h) * 0.27 - pad - 128 : Math.min(w - pad * 2, mob ? w : w * (short ? 0.42 : (s.room ?? 1)) - pad);
    const top0 = short ? 66 : mob ? 78 : 84;
    const tall = rim0 - top0;
    const over = top0 + (mob ? 4 : tall * (s.at === "c" ? 0.05 : 0.045));
    // Room for the moon under the last words, and for a house under a sentence of two lines.
    const under = s.at === "split" ? (split ? h : this.v.moonTop - 16) : s.at === "c" && !mob && !short ? rim0 - 172 * P0 - (s.id === "hour" ? 50 : 76) : h;
    const high = Math.min(tall * (mob ? 0.17 : short ? 0.2 : s.at === "c" ? 0.27 : 0.255), (under - over) / 1.86);
    const size = Math.min(room / Math.max(this.ems(s.a), this.ems(s.b)), mob ? w * 0.19 : w * s.k, high);
    const top = split ? h * (short ? 0.57 : 0.515) - size : over;
    const subWidth = Math.min(w - pad * 2, s.at === "split" ? 760 : short ? (right ? 210 : 300) : s.at === "c" ? 520 : 390);
    const subTop = s.at === "split" ? h - (short ? 32 : mob ? 84 : 62) : top + size * 1.86 + (short ? 8 : mob ? 12 : 22);
    // Both sides are always said: until this runs, the words stand where midnight's do (tasks-day.css).
    const side = split ? `left:${pad}px;right:${pad}px` : right ? `left:auto;right:${pad}px;text-align:right` : left ? `left:${pad}px;right:auto;text-align:left` : "left:0;right:0;text-align:center";
    const grew = this.size / size;
    this.size = size;
    for (const L of this.layers) {
      L.head.style.cssText = `font-size:${size}px;top:${top}px;${side}`;
      L.lines.forEach((line, i) => {
        line.style.cssText = split ? `position:absolute;${i ? "right" : "left"}:0;top:.5em` : "";
        this.roll(line, i ? s.b : s.a, i, rolls, right, grew);
      });
      if (L.sub.textContent !== s.sub) {
        L.sub.textContent = s.sub;
        if (rolls) L.sub.animate?.([{ opacity: 0, transform: "translateY(6px)" }, { opacity: 1, transform: "none" }], { duration: 320, easing: "ease-out" });
      }
      L.sub.style.cssText = `top:${subTop}px;width:${subWidth}px;${right ? `left:auto;right:${pad}px;text-align:right` : left ? `left:${pad}px;text-align:left` : `left:${(w - subWidth) / 2}px;text-align:center`}`;
      L.act.textContent = s.act ?? "";
      L.act.style.cssText = `top:${subTop + L.sub.offsetHeight + (short ? 6 : mob ? 10 : 16)}px;${right ? "right" : "left"}:${pad}px`;
    }
  }

  /** The old line goes up and the new one comes after it. */
  private roll(line: HTMLElement, text: string, i: number, rolls: boolean, right: boolean, grew: number) {
    const old = line.querySelector<HTMLElement>("i:not([data-out])");
    if (old?.textContent === text) return;
    for (const gone of line.querySelectorAll("[data-out]")) gone.remove();
    const fresh = document.createElement("i");
    fresh.textContent = text;
    if (old && rolls && old.animate) {
      old.dataset.out = right ? "right" : "left";
      // It leaves at the size it was read at.
      old.style.fontSize = `${grew}em`;
      const options: KeyframeAnimationOptions = { duration: 460, delay: i * 45, easing: "cubic-bezier(.3,.9,.25,1)", fill: "both" };
      old.animate([{ transform: "none" }, { transform: "translateY(-140%)" }], options).onfinish = () => old.remove();
      fresh.animate([{ transform: "translateY(140%)" }, { transform: "none" }], options);
    } else old?.remove();
    line.append(fresh);
  }

  /** The disc the words turn over in. */
  paint() {
    const { v } = this;
    this.layers[1].el.style.clipPath = `circle(${v.dr}px at ${v.dx}px ${v.dy}px)`;
  }
}
