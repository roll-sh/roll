import { Head } from "../building/head";
import { clamp, lerp, still } from "../building/ticker";
import { BOTS } from "./bots";
import { inOut, INK, lines, MONO, outCubic, paper, rng, SANS, sheetOf, TAU, txt, unit, type Art, type G } from "./draw";
import { FILES, print, type Spot } from "./files";
import { covers, cut, dashed, drawShadow, drawSprite, mat, onto, sprite, type Placed, type Sprite } from "./sprite";
import { Stage, type Listen } from "./stage";

const WIDE: Spot[] = [
  ["lake", 0.895, 0.115, -0.05], ["egg", 0.572, 0.9, 0.07], ["report", 0.74, 0.82, -0.07], ["moon", 0.935, 0.46, 0.07], ["cat", 0.795, 0.4, -0.06],
];
const TALL: Spot[] = [
  ["report", 0.07, 0.8, 0.07], ["lake", 0.95, 0.05, -0.08], ["egg", 0.42, 0.8, -0.06], ["moon", 0.93, 0.57, 0.09], ["cat", 0.72, 0.42, -0.07],
];

/** Juno's paws, in the bin's shade. */
const PAW = "rgb(192,120,158)";

interface Home extends Placed {
  order: number;
}
/** Something on the desk: a file, or a letter of the headline. */
export interface Item extends Placed {
  key: string;
  name: string;
  sp: Sprite;
  glyph: { s: string; px: number; by: number; pad: number } | null;
  /** A visitor's own, which never leaves the page. */
  own: boolean;
  st: "rest" | "held" | "fall" | "bin" | "hand" | "fly";
  order: number;
  vx: number;
  vy: number;
  vr: number;
  lift: number;
  sc: number;
  /** Where it goes back to, and where it lay at first. */
  home: Home;
  first: Home;
  /** Where the hand holding it is, and where on it the hand has it. */
  hand: { x: number; y: number; gx: number; gy: number } | null;
  /** The fall or the flight it's on. */
  trip: { t: number; dur: number; from: Placed & { sc: number }; spin: number };
  pile: Placed;
  /** How high it is on its way back. */
  z: number;
}

/** Juno's way through one round of putting things back. */
interface Round {
  t: number;
  n: number;
  next: number;
  flying: number;
  rest: number;
  last: Item | null;
}
interface Demo {
  it: Item;
  t: number;
  phase: "come" | "carry" | "leave";
  x: number;
  y: number;
  from: { x: number; y: number };
  spot: { x: number; y: number };
  bend: number;
}

const NOWHERE = { t: 0, dur: 1, from: { x: 0, y: 0, r: 0, sc: 1 }, spin: 0 };
const homeOf = (i: Item): Home => ({ x: i.x, y: i.y, r: i.r, order: i.order });

/** The desk: throw a file in the bin and Juno, who lives in it, puts it back where it lay. */
export class Desk extends Stage {
  items: Item[] = [];
  private S = 1;
  private top = 0;
  private tall = false;
  private bg: HTMLCanvasElement | null = null;
  private bin = { x: 0, y: 0, R: 1, bx: 0, by: 0 };
  private held: Item | null = null;
  /** The file the keyboard is on, or the pointer. */
  private picked: Item | null = null;
  private ringed: Item | null = null;
  private press: { i: Item; x: number; y: number; id: number } | null = null;
  private readonly ptr = { x: 0, y: 0, on: false, moved: -9 };
  private readonly juno = new Head(BOTS.juno.seed, BOTS.juno.color, "idle");
  /** How far out of the bin Juno is: 0 at the bottom, 1 at the rim, more above it. */
  private out = { d: 0.12, to: 0.12, v: 0, lean: 0, leanV: 0, dir: -2.4 };
  private round: Round | null = null;
  private queue: Item[] = [];
  private queuedAt = 0;
  private dim = 0;
  private demo: Demo | null = null;
  private demoAt = 2.4;
  private shown = false;
  /** The desk under the bin as it was last drawn, so that Juno can breathe without drawing all of it again. */
  private under: HTMLCanvasElement | null = null;
  private underOk = false;
  private readonly shade = sheetOf(1, 1);

  constructor(
    canvas: HTMLCanvasElement,
    /** What just happened, in words; null when there's nothing to say any more. */
    private readonly tell: (said: string | null) => void,
    private readonly changed: () => void,
  ) {
    super(canvas);
  }

  // ── making it ──

  protected build() {
    const { W, H, D } = this;
    const tall = (this.tall = W < 720);
    const S = (this.S = tall ? clamp(W / 390, 0.8, 1.7) * 0.6 : clamp(Math.min(Math.sqrt((W * H) / (1440 * 836)), W / 1200), 0.62, 1.6));
    this.bg = mat(W, H, D, tall ? S * 1.4 : S, this.look);
    const R = tall ? 62 * Math.min(W / 390, 1.4) : 122 * S;
    const x = W - R - (tall ? 14 : 42 * S);
    const y = H - R - (tall ? 16 : 34 * S);
    const a = Math.atan2(H * 0.4 - y, W * 0.45 - x);
    this.bin = { x, y, R, bx: x + Math.cos(a) * R * 0.2, by: y + Math.sin(a) * R * 0.2 };
    const own = this.items.filter((i) => i.own);
    this.items = [];
    this.top = 0;
    this.queue = [];
    this.held = this.picked = this.ringed = this.press = this.round = this.demo = null;
    this.out = { ...this.out, d: 0.12, to: 0.12, v: 0 };
    this.dim = 0;
    for (const [id, u, v, r] of tall ? TALL : WIDE) this.add(id, FILES[id].name, sprite(FILES[id], S, D), u * W, v * H, r);
    for (const i of own) this.add(i.key, i.name, i.sp, clamp(i.x, 60, W - 60), clamp(i.y, 60, H - 60), i.r).own = true;
    this.letters();
    this.underOk = false;
    if (still()) this.pose();
    this.changed();
  }

  private add(key: string, name: string, sp: Sprite, x: number, y: number, r: number): Item {
    const home = { x, y, r, order: ++this.top };
    const it: Item = { key, name, sp, x, y, r, order: home.order, home, first: home, glyph: null, own: false, st: "rest", vx: 0, vy: 0, vr: 0, lift: 0, sc: 1, z: 0, hand: null, trip: NOWHERE, pile: { x: 0, y: 0, r: 0 } };
    this.items.push(it);
    return it;
  }

  /** The headline lies on the desk a letter at a time, where the page's own heading stood until now. */
  private letters() {
    const { W, H, D, tall } = this;
    const rows = tall ? ["Deleted", "the wrong", "file?", "Get it", "back."] : ["Deleted the", "wrong file?", "Get it back."];
    const px = tall ? Math.min(W * 0.2, H * 0.115) : Math.min(W * 0.134, H * 0.225);
    const ruler = sheetOf(1, 1)[1];
    if (!ruler) return;
    const font = `700 ${px}px ${SANS}`;
    ruler.font = font;
    const r = rng(40);
    const x0 = W * (tall ? 0.055 : 0.064);
    const y0 = H * (tall ? 0.05 : 0.035);
    rows.forEach((s, row) => {
      for (let i = 0; i < s.length; i++) {
        if (s[i] === " ") continue;
        const w = ruler.measureText(s[i]).width;
        const x = x0 + ruler.measureText(s.slice(0, i + 1)).width - w - i * px * 0.042;
        const pad = px * 0.06;
        const by = px * 0.84;
        const edge = Math.max(1, px * 0.011);
        const [c, q] = sheetOf((w + pad * 2) * D, px * 1.12 * D);
        if (!q) return;
        q.scale(D, D);
        q.font = font;
        q.fillStyle = this.look.muted;
        q.fillText(s[i], pad + edge, by + edge * 1.6);
        q.fillStyle = this.look.fg;
        q.fillText(s[i], pad, by);
        const turn = (r() - 0.5) * 0.085;
        const y = y0 + row * px * 0.9 + px * 0.56 + (r() - 0.5) * px * 0.035;
        this.add(`letter ${row} ${i}`, `the letter ${s[i]}`, cut(c, w + pad * 2, px * 1.12), x + w / 2, y, turn).glyph = { s: s[i], px, by, pad };
      }
    });
  }

  /** Under reduced motion, the still that tells the whole story: the cat on its way back in Juno's hands. */
  private pose() {
    const cat = this.items.find((i) => i.key === "cat");
    if (!cat || this.touched) return;
    this.out.d = this.out.to = 1.42;
    cat.st = "hand";
    cat.trip = { ...NOWHERE, t: 1 };
    this.queue = [cat];
  }

  // ── picking up, throwing, deleting ──

  private hit(x: number, y: number): Item | null {
    let best: Item | null = null;
    for (const i of this.items) if (i.st === "rest" && (!best || i.order > best.order) && covers(i.sp, i, x, y)) best = i;
    return best;
  }
  private grab(i: Item, x: number, y: number) {
    i.home = homeOf(i);
    const [gx, gy] = onto(i, x, y);
    i.hand = { x, y, gx, gy };
    i.st = "held";
    i.order = ++this.top;
    this.held = this.picked = i;
    this.change();
  }
  private drop() {
    const i = this.held;
    if (!i) return;
    this.held = null;
    i.st = "rest";
    const v = Math.hypot(i.vx, i.vy);
    if (v > 2600) {
      i.vx *= 2600 / v;
      i.vy *= 2600 / v;
    }
    if (this.overBin(i, 1)) {
      this.fall(i);
      if (still()) this.cutIn();
    }
    this.change();
  }
  private overBin(i: Item, k: number) {
    const { x, y, R } = this.bin;
    const at = i.hand ?? i;
    return Math.hypot(at.x - x, at.y - y) < R * k && Math.hypot(i.x - x, i.y - y) < R * 2 * k;
  }
  private fall(i: Item, delay = 0) {
    if (i.st !== "rest" && i.st !== "held") return;
    if (this.held === i) this.held = null;
    if (this.picked === i) this.picked = null;
    const { bin } = this;
    i.hand = null;
    i.st = "fall";
    i.vx = i.vy = i.vr = 0;
    i.trip = { t: -delay, dur: clamp(0.34 + Math.hypot(i.x - bin.x, i.y - bin.y) / 2600, 0.34, 0.8), from: { x: i.x, y: i.y, r: i.r, sc: 1 }, spin: (i.x < bin.x ? 1 : -1) * (0.7 + Math.random() * 0.8) };
    i.pile = { x: (Math.random() - 0.5) * 0.7, y: (Math.random() - 0.5) * 0.7, r: Math.random() * 6 };
    this.queue.push(i);
    this.queuedAt = this.clock + delay + i.trip.dur;
    this.changed();
    if (delay === 0) this.tell(i.own ? `${i.name} is in the bin. It never left your browser.` : `Deleted ${i.name}. Kept for seven days.`);
  }
  /** Under reduced motion there's no falling and no flying: it's in the bin, and a moment later it's back. */
  private cutIn() {
    for (const i of this.queue) if (i.st === "fall") this.settle(i);
    this.change();
    const mine = [...this.queue];
    this.after(1800, () => {
      const back = mine.filter((i) => this.queue.includes(i));
      if (!back.length) return;
      this.queue = this.queue.filter((i) => !back.includes(i));
      back.forEach((i) => this.land(i));
      this.tell(back.length > 1 ? "Everything is back, exactly where it lay." : `${back[0].name} is back, exactly where it lay.`);
      this.change();
    });
  }
  private settle(i: Item) {
    const { bin } = this;
    i.st = "bin";
    i.r = i.pile.r;
    i.x = bin.bx + i.pile.x * bin.R * 0.4;
    i.y = bin.by + i.pile.y * bin.R * 0.4;
    i.sc = Math.min(0.42, (bin.R * 0.8) / Math.max(i.sp.w, i.sp.h));
    i.order = ++this.top;
  }

  /** Somebody's here: what plays by itself lets go. */
  private yours() {
    this.touched = true;
    if (this.demo) {
      if (this.held === this.demo.it) {
        this.held = null;
        this.demo.it.st = "rest";
        this.demo.it.hand = null;
      }
      this.demo = null;
    }
    if (still() && this.queue[0]?.st === "hand") {
      this.land(this.queue[0]);
      this.queue = [];
      this.out.d = this.out.to = 0.12;
    }
  }

  // ── what the page's own buttons do ──

  remove(i: Item) {
    if (!this.open) return;
    this.yours();
    if (i.st !== "rest") return;
    i.home = homeOf(i);
    this.fall(i);
    if (still()) this.cutIn();
  }
  everything() {
    if (!this.open) return;
    this.yours();
    this.drop();
    if (this.round) return;
    const all = this.items.filter((i) => i.st === "rest");
    if (!all.length) return;
    const far = (i: Item) => Math.hypot(i.x - this.bin.x, i.y - this.bin.y);
    const most = Math.max(1, ...all.map(far));
    for (const i of all) {
      i.home = i.first;
      this.fall(i, 0.01 + (far(i) / most) * 1.05 + Math.random() * 0.14);
    }
    this.queuedAt += 0.9;
    if (still()) this.cutIn();
    this.tell("All of it deleted. All of it kept for seven days.");
  }
  /** The keyboard is on this one, or on none. */
  ring(i: Item | null) {
    if (!this.open) return;
    if (i) this.yours();
    this.ringed = i;
    this.change();
  }
  push(i: Item, dx: number, dy: number) {
    if (i.st !== "rest") return;
    this.yours();
    i.order = ++this.top;
    if (still()) {
      i.x = clamp(i.x + dx * 60, 24, this.W - 24);
      i.y = clamp(i.y + dy * 60, 24, this.H - 24);
    } else {
      i.vx += dx * 620;
      i.vy += dy * 620;
      i.vr += (Math.random() - 0.5) * 2;
    }
    this.change();
  }
  /** The file nearest to this one in a direction. */
  beside(from: Item, dx: number, dy: number): Item | null {
    let best: Item | null = null;
    let least = Infinity;
    for (const i of this.items) {
      if (i === from || i.glyph) continue;
      const x = i.home.x - from.home.x;
      const y = i.home.y - from.home.y;
      const d = Math.hypot(x, y);
      if (x * dx + y * dy < d * 0.55 || d >= least) continue;
      least = d;
      best = i;
    }
    return best;
  }

  /** A visitor's own files, which stay in the page. */
  private async take(files: File[], x: number, y: number) {
    this.yours();
    let n = 0;
    for (const f of files.slice(0, 8)) {
      const short = f.name.length > 26 ? `${f.name.slice(0, 22)}…` : f.name;
      const bitmap = f.type.startsWith("image/") ? await createImageBitmap(f).catch(() => null) : null;
      const art = bitmap ? printed(short, bitmap) : blank(f, short);
      const { W, H } = this;
      const i = this.add(`own ${this.top}`, f.name, sprite(art, this.S, this.D), clamp(x + n * 26, 60, W - 60), clamp(y + n * 22, 60, H - 60), (Math.random() - 0.5) * 0.24);
      i.own = true;
      i.lift = 1;
      n++;
    }
    this.changed();
    this.change();
    this.tell("Yours, on the desk. It stays in your browser, so go on and throw it away.");
  }

  // ── Juno, who lives in the bin ──

  private junoTick(dt: number, now: number) {
    const { out, queue, bin } = this;
    if (still()) return this.juno.step(now, dt);
    if (!this.round && queue.length && this.clock > this.queuedAt + (queue.length > 3 ? 1.1 : 0.85) && !(this.held && !this.demo) && queue.every((i) => i.st === "bin")) {
      this.round = { t: 0, n: queue.length, next: 0.72, flying: 0, rest: 0, last: null };
      queue.sort((a, b) => a.home.order - b.home.order);
    }
    const a = this.round;
    let eye: { x: number; y: number } | null = null;
    if (a) {
      a.t += dt;
      const many = a.n > 3;
      out.to = a.t < 0.36 ? 0.62 : queue.length || a.flying ? 1.42 : 1.2;
      const next = queue[0] as Item | undefined;
      eye = next?.home ?? a.last?.home ?? null;
      if (next && !many && next.st === "bin" && a.t > 0.34) {
        next.st = "hand";
        next.trip = { ...next.trip, t: 0 };
      }
      if (next?.st === "hand") next.trip.t += dt;
      if (next && a.t >= a.next && (next.st === "bin" || next.st === "hand")) {
        queue.shift();
        a.flying++;
        a.last = next;
        const from = next.st === "hand" ? this.inHand(next) : { x: bin.x, y: bin.y, r: next.pile.r, sc: 0.36 };
        next.st = "fly";
        next.z = 0;
        next.trip = { t: 0, dur: clamp(0.5 + Math.hypot(from.x - next.home.x, from.y - next.home.y) / 2400, 0.55, 1), from, spin: 0 };
        out.leanV += many ? 60 : 330;
        out.dir = Math.atan2(next.home.y - bin.y, next.home.x - bin.x);
        a.next = a.t + (many ? clamp(2.3 / a.n, 0.03, 0.2) : 0.62);
      }
      if (!queue.length && !a.flying) {
        if (a.rest === 0) this.juno.nod();
        a.rest += dt;
        if (a.rest > 0.75) {
          this.round = null;
          out.to = 0.12;
        }
      }
    }
    eye ??= this.held ?? this.demo ?? (this.ptr.on ? this.ptr : { x: bin.x - 300, y: bin.y - 90 });
    const c = this.junoAt();
    const dx = eye.x - c.x;
    const dy = eye.y - c.y;
    const q = Math.hypot(dx, dy) || 1;
    const f = Math.min(1, q / 160);
    this.juno.gaze = { x: (dx / q) * f, y: (dy / q) * f };
    this.juno.step(now, dt);
    out.v += ((out.to - out.d) * 170 - out.v * 20) * dt;
    out.d += out.v * dt;
    out.leanV += (-out.lean * 210 - out.leanV * 17) * dt;
    out.lean += out.leanV * dt;
  }
  private junoAt() {
    const { bin, out } = this;
    const u = unit(out.d);
    const o = Math.max(0, out.d - 1);
    return {
      x: lerp(bin.bx, bin.x, u) + Math.cos(out.dir) * out.lean - o * bin.R * 0.12,
      y: lerp(bin.by, bin.y, u) + Math.sin(out.dir) * out.lean - o * bin.R * 0.3 + bin.R * 0.02,
      size: bin.R * (out.d < 1 ? lerp(0.92, 1.42, u) : lerp(1.42, 2.1, o / 0.42)),
    };
  }
  /** Where Juno holds a file up before throwing it back. */
  private inHand(i: Item) {
    const { bin } = this;
    const c = this.junoAt();
    const k = outCubic(unit(i.trip.t / 0.34));
    const wind = Math.sin(unit((i.trip.t - 0.2) / 0.2) * Math.PI) * 14;
    const fit = Math.min(0.95, (bin.R * 1.45) / Math.max(i.sp.w, i.sp.h));
    return { x: lerp(bin.bx, c.x - c.size * 0.1, k) + wind, y: lerp(bin.by, c.y + c.size * 0.17 + (i.sp.h * fit) / 2, k) + wind * 0.6, r: lerp(i.pile.r % 1, -0.1, k), sc: lerp(0.3, fit, k) };
  }

  // ── a hand that isn't yours shows once how it goes ──

  private demoTick(dt: number) {
    const { W, H, bin, clock } = this;
    if (!this.demo) {
      if (this.shown) return;
      if (!this.alone) this.demoAt = Math.max(this.demoAt, clock + 1.5);
      if (clock < this.demoAt || clock < this.ptr.moved + 2 || this.round || this.queue.length) return;
      this.shown = true;
      const it = this.items.find((i) => i.key === "cat")!;
      // A corner of it that nothing covers.
      let spot: { x: number; y: number } | null = null;
      for (let k = 0; k < 160 && !spot; k++) {
        const u = (Math.random() - 0.5) * 0.86 * it.sp.w;
        const v = (Math.random() - 0.5) * 0.86 * it.sp.h;
        const x = it.x + u * Math.cos(it.r) - v * Math.sin(it.r);
        const y = it.y + u * Math.sin(it.r) + v * Math.cos(it.r);
        if (x > 30 && y > 30 && x < W - 30 && y < H - 30 && this.hit(x, y) === it) spot = { x, y };
      }
      if (!spot) return;
      const from = { x: Math.min(W - 40, spot.x + 260), y: H + 40 };
      this.demo = { it, t: 0, phase: "come", ...from, from, spot, bend: (spot.x < bin.x - 300 ? -1 : 1) * 70 };
    }
    const d = this.demo;
    d.t += dt;
    if (d.phase === "come") {
      const k = inOut(unit(d.t / 1.05));
      d.x = lerp(d.from.x, d.spot.x, k);
      d.y = lerp(d.from.y, d.spot.y, k);
      if (d.t <= 1.25) return;
      this.grab(d.it, d.x, d.y);
      Object.assign(d, { phase: "carry", t: 0 });
    } else if (d.phase === "carry") {
      const k = inOut(unit((d.t - 0.12) / 1.15));
      d.x = lerp(d.spot.x, bin.x, k);
      d.y = lerp(d.spot.y, bin.y, k) + Math.sin(k * Math.PI) * d.bend;
      if (d.it.hand) Object.assign(d.it.hand, { x: d.x, y: d.y });
      if (d.t <= 1.42) return;
      this.drop();
      Object.assign(d, { phase: "leave", t: 0, spot: { x: d.x, y: d.y } });
    } else {
      const k = unit((d.t - 0.25) / 0.8) ** 3;
      d.x = lerp(d.spot.x, d.spot.x - 240, k);
      d.y = lerp(d.spot.y, H + 50, k);
      if (d.t > 1.1) this.demo = null;
    }
  }

  // ── one step ──

  protected tick(dt: number, now: number) {
    this.demoTick(dt);
    const moving = this.step(dt);
    this.junoTick(dt, now);
    const busy = moving || !!this.demo || !!this.round || this.queue.length > 0 || Math.abs(this.out.d - this.out.to) > 0.004;
    const dim = this.queue.length && this.out.d < 0.8 ? 1 : 0;
    this.dim = still() ? dim : this.dim + (dim - this.dim) * Math.min(1, dt * (dim ? 4 : 3));
    if (busy || this.dim > 0.01 || this.dirty) this.underOk = false;
    this.dirty = true;
  }

  private step(dt: number) {
    const { W, H, bin, S } = this;
    let moving = false;
    for (const i of this.items) {
      if (i.st === "held" && i.hand) {
        carry(i, i.hand, dt);
        moving = true;
      } else if (i.st === "rest") {
        const v = Math.hypot(i.vx, i.vy);
        if (v > 3 || Math.abs(i.vr) > 0.02) {
          const slow = Math.max(0, v - (950 + v * 1.7) * dt);
          if (v > 0) {
            i.vx *= slow / v;
            i.vy *= slow / v;
          }
          i.vr = Math.sign(i.vr) * Math.max(0, Math.abs(i.vr) - (4.4 + Math.abs(i.vr) * 1.6) * dt);
          i.x += i.vx * dt;
          i.y += i.vy * dt;
          i.r += i.vr * dt;
          if (i.x < 24 || i.x > W - 24) {
            i.vx *= -0.3;
            i.x = clamp(i.x, 24, W - 24);
          }
          if (i.y < 24 || i.y > H - 24) {
            i.vy *= -0.3;
            i.y = clamp(i.y, 24, H - 24);
          }
          if (v > 260 && Math.hypot(i.x - bin.x, i.y - bin.y) < bin.R * 0.72) this.fall(i);
          moving = true;
        } else i.vx = i.vy = i.vr = 0;
      } else if (i.st === "fall") {
        i.trip.t += dt;
        moving = true;
        if (i.trip.t > 0) {
          const { from, spin, dur, t } = i.trip;
          const k = unit(t / dur);
          const e = k * k;
          const w = 1 - (1 - e) ** 1.4;
          const deep = unit(k * 2 - 1);
          i.x = lerp(from.x, lerp(bin.x, bin.bx + i.pile.x * bin.R * 0.4, deep), w);
          i.y = lerp(from.y, lerp(bin.y, bin.by + i.pile.y * bin.R * 0.4, deep), w);
          i.r = from.r + spin * e * 2.2;
          i.sc = lerp(1, Math.min(0.42, (bin.R * 0.8) / Math.max(i.sp.w, i.sp.h)), e);
          if (k >= 1) {
            i.pile.r = i.r;
            this.settle(i);
          }
        }
      } else if (i.st === "fly") {
        i.trip.t += dt;
        moving = true;
        const { from, dur, t } = i.trip;
        const k = unit(t / dur);
        const e = 1 - (1 - k) ** 2.2;
        i.z = Math.sin(k * Math.PI);
        i.x = lerp(from.x, i.home.x, e);
        i.y = lerp(from.y, i.home.y, e) - i.z * 46 * S;
        i.r = lerp(from.r, i.home.r, e);
        i.sc = lerp(from.sc, 1, outCubic(k)) + i.z * 0.2;
        if (k >= 1) this.back(i);
      }
      const up = i.st === "held" ? 1 : 0;
      if (Math.abs(i.lift - up) > 0.004) {
        i.lift = still() ? up : i.lift + (up - i.lift) * Math.min(1, dt * 16);
        moving = true;
      }
    }
    for (const i of this.items) if (i.st === "held" || (i.st === "rest" && (i.vx || i.vy))) this.shove(i, dt);
    return moving;
  }
  /** Paper drags the paper it touches. */
  private shove(a: Item, dt: number) {
    if (Math.hypot(a.vx, a.vy) < 90) return;
    const f = a.st === "held" ? 0.035 : 0.075;
    const ra = Math.min(a.sp.w, a.sp.h) * 0.5;
    for (const b of this.items) {
      if (b === a || b.st !== "rest") continue;
      const dx = b.x - a.x;
      const dy = b.y - a.y;
      const reach = ra + Math.min(b.sp.w, b.sp.h) * 0.42;
      const d = Math.hypot(dx, dy);
      if (d > reach) continue;
      const o = (1 - d / reach) * dt * f;
      b.x += a.vx * o;
      b.y += a.vy * o;
      b.r += ((dx * a.vy - dy * a.vx) / (reach * reach)) * o * 1.6;
    }
  }
  private land(i: Item) {
    Object.assign(i, { ...i.home, st: "rest", sc: 1, z: 0, vx: 0, vy: 0, vr: 0 });
    this.changed();
  }
  /** Back from the bin, by Juno's hand. */
  private back(i: Item) {
    this.land(i);
    const a = this.round;
    if (!a) return;
    a.flying--;
    if (a.n > 3) {
      if (!this.queue.length && !a.flying) this.tell("Everything is back, exactly where it lay.");
      return;
    }
    this.tell(`${i.name} is back, exactly where it lay.`);
    if (i.glyph) return;
    for (const b of this.items) {
      const dx = b.x - i.x;
      const dy = b.y - i.y;
      const d = Math.hypot(dx, dy);
      if (b === i || b.st !== "rest" || d <= 1 || d >= 210 * this.S) continue;
      b.vx += (dx / d) * 34;
      b.vy += (dy / d) * 34;
      b.vr += (Math.random() - 0.5) * 0.3;
    }
  }

  // ── drawing ──

  protected draw(g: G) {
    const { D, bin } = this;
    g.setTransform(D, 0, 0, D, 0, 0);
    const r = bin.R * 1.45;
    const at = [Math.max(0, bin.x - r), Math.max(0, bin.y - r)] as const;
    if (this.underOk && this.under) g.drawImage(this.under, at[0], at[1], this.under.width / D, this.under.height / D);
    else {
      this.drawDesk(g);
      this.underOk = true;
      if (!this.under || this.under.width !== Math.ceil(r * 2 * D)) this.under = sheetOf(r * 2 * D, r * 2 * D)[0];
      const u = this.under.getContext("2d");
      u?.clearRect(0, 0, this.under.width, this.under.height);
      u?.drawImage(g.canvas, -Math.round(at[0] * D), -Math.round(at[1] * D));
    }
    this.drawBin(g);
    this.drawAbove(g);
  }

  private ghost(g: G, i: Item, filled = true) {
    const { x, y, r } = i.home;
    g.save();
    g.translate(x, y);
    g.rotate(r);
    if (i.glyph) {
      const { s, px, by, pad } = i.glyph;
      g.font = `700 ${px}px ${SANS}`;
      g.textAlign = "left";
      g.textBaseline = "alphabetic";
      g.setLineDash([5, 5]);
      g.lineWidth = 1.5;
      g.strokeStyle = this.look.muted;
      g.strokeText(s, -i.sp.w / 2 + pad, -i.sp.h / 2 + by);
    } else {
      if (filled) {
        g.fillStyle = "rgba(128,128,128,.1)";
        g.fillRect(-i.sp.w / 2, -i.sp.h / 2, i.sp.w, i.sp.h);
      }
      dashed(g, i.sp.w, i.sp.h, this.look.muted);
    }
    g.restore();
  }
  private label(g: G, i: Item) {
    if (i.own || i.glyph) return;
    g.save();
    g.translate(clamp(i.home.x, 84, this.W - 84), clamp(i.home.y, 40, this.H - 40));
    g.font = `500 12px ${MONO}`;
    const w = Math.max(g.measureText(i.name).width, 88);
    g.fillStyle = this.look.panel;
    g.strokeStyle = this.look.line2;
    g.lineWidth = 1;
    g.beginPath();
    g.roundRect(-w / 2 - 11, -21, w + 22, 42, 7);
    g.fill();
    g.stroke();
    txt(g, i.name, 0, -4, 12, { f: MONO, c: this.look.fg, a: "center", w: 500 });
    txt(g, "7 days left", 0, 12, 12, { f: MONO, c: this.look.muted, a: "center" });
    g.restore();
  }

  private drawDesk(g: G) {
    const { W, H, items } = this;
    if (this.bg) g.drawImage(this.bg, 0, 0, W, H);
    const waiting = (i: Item) => i.st === "fall" && i.trip.t < 0;
    const gone = items.filter((i) => i.st !== "rest" && i.st !== "held" && !waiting(i));
    const few = gone.length <= 3;
    const flat = [...items.filter((i) => i.st === "rest" || waiting(i)).map((i) => ({ i, order: i.order, there: true })), ...gone.map((i) => ({ i, order: i.home.order, there: false }))];
    flat.sort((a, b) => a.order - b.order);
    for (const { i, there } of flat) {
      if (!there) this.ghost(g, i);
      else {
        drawShadow(g, i.sp, i.x, i.y, i.r, 1, i.lift, !i.glyph ? 0.5 : this.look.dark ? 0.62 : 0.14 + 0.3 * Math.min(1, i.lift));
        drawSprite(g, i.sp, i.x, i.y, i.r, 1 + i.lift * 0.045);
      }
    }
    if (this.dim > 0.01) {
      g.globalAlpha = 0.6 * this.dim;
      g.fillStyle = this.look.bg;
      g.fillRect(0, 0, W, H);
      g.globalAlpha = 1;
      if (few) for (const i of gone) this.ghost(g, i, false);
    }
    if (few) for (const i of gone) this.label(g, i);
    if (this.ringed) this.drawRing(g, this.ringed);
  }
  private drawRing(g: G, i: Item) {
    const at = i.st === "rest" ? i : i.home;
    g.save();
    g.translate(at.x, at.y);
    g.rotate(at.r);
    g.beginPath();
    g.roundRect(-i.sp.w / 2 - 6, -i.sp.h / 2 - 6, i.sp.w + 12, i.sp.h + 12, 7);
    g.lineWidth = 8;
    g.strokeStyle = this.look.bg;
    g.stroke();
    g.lineWidth = 4;
    g.strokeStyle = this.look.accent;
    g.stroke();
    g.restore();
  }

  private inBin(g: G, paint: () => void) {
    g.save();
    g.beginPath();
    g.arc(this.bin.x, this.bin.y, this.bin.R, 0, TAU);
    g.clip();
    paint();
    g.restore();
  }
  /** The bin, Juno in it, and what's in the pile. */
  private drawBin(g: G) {
    const { x, y, R, bx, by } = this.bin;
    const { d } = this.out;
    g.fillStyle = "rgba(0,0,0,.3)";
    g.beginPath();
    g.arc(x + R * 0.09, y + R * 0.13, R * 1.05, 0, TAU);
    g.fill();
    this.inBin(g, () => {
      g.fillStyle = "#131313";
      g.fillRect(x - R, y - R, 2 * R, 2 * R);
      g.lineWidth = Math.max(0.8, R / 90);
      for (let k = 0; k < 56; k++) {
        const a = (k / 56) * TAU;
        g.strokeStyle = `rgba(225,225,225,${0.16 + 0.14 * Math.cos(a - 0.9)})`;
        g.beginPath();
        g.moveTo(bx + Math.cos(a) * R * 0.6, by + Math.sin(a) * R * 0.6);
        g.lineTo(x + Math.cos(a) * R, y + Math.sin(a) * R);
        g.stroke();
      }
      for (let k = 0; k < 7; k++) {
        const t = (k / 7) ** 0.8;
        g.strokeStyle = `rgba(225,225,225,${0.1 + t * 0.2})`;
        g.beginPath();
        g.arc(lerp(bx, x, t), lerp(by, y, t), R * lerp(0.6, 1, t), 0, TAU);
        g.stroke();
      }
      g.fillStyle = "#0a0a0a";
      g.beginPath();
      g.arc(bx, by, R * 0.6, 0, TAU);
      g.fill();
      if (d < 1) this.drawJuno(g);
      const pile = this.items.filter((i) => i.st === "bin" || (i.st === "fall" && i.trip.t / i.trip.dur > 0.78));
      for (const i of pile) {
        drawSprite(g, i.sp, i.x, i.y, i.r, i.sc);
        if (i.st !== "bin" || i.glyph) continue;
        g.save();
        g.translate(i.x, i.y);
        g.rotate(i.r);
        g.fillStyle = "rgba(8,8,8,.42)";
        g.fillRect((-i.sp.w * i.sc) / 2, (-i.sp.h * i.sc) / 2, i.sp.w * i.sc, i.sp.h * i.sc);
        g.restore();
      }
      if (d >= 1 || !pile.length) return;
      // Over the pile: all of Juno on the way up, the ears and eyes until then.
      const c = this.junoAt();
      g.beginPath();
      g.rect(c.x - c.size, c.y - c.size, c.size * 2, d > 0.45 ? c.size * 2 : c.size * 1.12);
      g.clip();
      this.drawJuno(g);
    });
    const hot = this.held && this.overBin(this.held, 1.1);
    const line = (w: number, color: string, r: number, from = 0, to = TAU) => {
      g.lineWidth = R * w;
      g.strokeStyle = color;
      g.beginPath();
      g.arc(x, y, R * r, from, to);
      g.stroke();
    };
    line(0.085, hot ? this.look.accent : this.look.dark ? "#c4c4c4" : "#2e2e2e", 1.01);
    line(0.02, this.look.dark ? "#fff" : "#8a8a8a", 1.035, 2.6, 5.2);
    line(0.02, "rgba(0,0,0,.4)", 0.965);
    if (d >= 1) this.drawJuno(g);
  }
  private drawJuno(g: G) {
    const { x, y, size } = this.junoAt();
    const { d } = this.out;
    const [c, q] = this.shade;
    const box = Math.ceil(size * 1.5 * this.D);
    if (!q) return;
    if (c.width !== box) c.width = c.height = box;
    q.setTransform(this.D, 0, 0, this.D, 0, 0);
    q.clearRect(0, 0, box, box);
    this.juno.draw(q, size * 0.75, size * 0.75, size);
    // Deep in the bin it's dark.
    const light = unit(0.4 + d * 0.62);
    if (light < 0.98) {
      q.globalCompositeOperation = "source-atop";
      q.fillStyle = `rgba(16,16,16,${1 - light})`;
      q.fillRect(0, 0, size * 1.5, size * 1.5);
      q.globalCompositeOperation = "source-over";
    }
    const busy = this.round && this.round.n > 3 && this.queue.length;
    g.save();
    g.translate(x, y);
    if (busy) g.rotate(Math.sin(this.clock * 17) * 0.08);
    g.drawImage(c, -size * 0.75, -size * 0.75, size * 1.5, size * 1.5);
    g.restore();
  }
  private drawPaws(g: G, holds: Item | null) {
    const { bin, out, clock } = this;
    if (out.d < 0.72) return;
    const { R } = bin;
    const paw = (x: number, y: number, r: number, k = 1) => {
      g.fillStyle = PAW;
      g.beginPath();
      g.ellipse(x, y, R * 0.19 * k, R * 0.15 * k, r, 0, TAU);
      g.fill();
    };
    if (holds) {
      const p = this.inHand(holds);
      const w = Math.min(holds.sp.w * p.sc * 0.5, R);
      for (const d of [-1, 1]) paw(p.x + d * w, p.y - d * 5, 0);
      return;
    }
    const k = unit((out.d - 0.72) * 5);
    const many = this.round && this.round.n > 3 && this.queue.length;
    for (const d of [-1, 1]) {
      const up = many ? Math.max(0, Math.sin(clock * 24 + (d > 0 ? Math.PI : 0))) * R * 0.5 : 0;
      const a = Math.PI / 2 - d * 0.86;
      paw(bin.x + Math.cos(a) * R, bin.y + Math.sin(a) * R - up, -d * 0.5, k);
    }
  }
  /** What's above the desk: in Juno's hands, in yours, or in the air. */
  private drawAbove(g: G) {
    const holds = this.queue[0]?.st === "hand" ? this.queue[0] : null;
    if (holds) {
      const p = this.inHand(holds);
      drawSprite(g, holds.sp, p.x, p.y, p.r, p.sc);
    }
    this.drawPaws(g, holds);
    for (const i of [...this.items].sort((a, b) => a.order - b.order)) {
      if (i.st === "held") {
        drawShadow(g, i.sp, i.x, i.y, i.r, 1, i.lift, 0.42);
        drawSprite(g, i.sp, i.x, i.y, i.r, 1 + i.lift * 0.045);
      } else if (i.st === "fly") {
        drawShadow(g, i.sp, i.x, i.y + i.z * 40, i.r, i.sc * 0.96, 0.4 + i.z, 0.34);
        drawSprite(g, i.sp, i.x, i.y, i.r, i.sc);
      } else if (i.st === "fall" && i.trip.t > 0 && i.trip.t / i.trip.dur <= 0.78) drawSprite(g, i.sp, i.x, i.y, i.r, i.sc);
    }
    if (this.demo) this.drawHand(g, this.demo);
  }
  private drawHand(g: G, { x, y, phase }: Demo) {
    const down = phase === "carry";
    g.save();
    g.translate(x, y);
    g.lineWidth = 2;
    g.strokeStyle = "#fff";
    g.beginPath();
    if (this.tall) {
      g.arc(0, 0, down ? 15 : 19, 0, TAU);
      g.fillStyle = "rgba(255,255,255,.45)";
    } else {
      const k = down ? 0.92 : 1.02;
      g.scale(k, k);
      g.lineJoin = "round";
      for (const [a, b] of [[0, 0], [0, 23], [5.6, 17.8], [9.4, 26.4], [13.6, 24.5], [9.9, 16.2], [17.2, 15.8]]) g.lineTo(a, b);
      g.closePath();
      g.fillStyle = "#000";
    }
    g.fill();
    g.stroke();
    g.restore();
  }

  // ── input ──

  protected listen(on: Listen) {
    const { canvas } = this;
    on("pointerdown", (e) => {
      if (e.button) return;
      const [x, y] = this.at(e);
      this.yours();
      const i = Math.hypot(x - this.bin.x, y - this.bin.y) > this.bin.R ? this.hit(x, y) : null;
      if (!i) return;
      this.press = { i, x, y, id: e.pointerId };
      // A finger may be on its way down the page: it takes the file once it goes sideways.
      if (e.pointerType === "touch") return;
      canvas.setPointerCapture(e.pointerId);
      canvas.style.cursor = "grabbing";
    });
    on("pointermove", (e) => {
      const [x, y] = this.at(e);
      Object.assign(this.ptr, { x, y, on: true, moved: this.clock });
      const p = this.press;
      if (p && !this.held && Math.hypot(x - p.x, y - p.y) > 5) {
        this.grab(p.i, p.x, p.y);
        canvas.setPointerCapture(p.id);
      }
      if (this.held?.hand && !this.demo) {
        Object.assign(this.held.hand, { x, y });
        this.change();
        return;
      }
      if (e.pointerType !== "mouse" || p) return;
      if (this.demo?.phase === "come") {
        this.demo = null;
        this.shown = false;
      }
      this.picked = this.hit(x, y);
      canvas.style.cursor = this.picked ? "grab" : "default";
    });
    const up = (e: PointerEvent) => {
      const p = this.press;
      this.press = null;
      if (e.pointerType !== "mouse") this.ptr.on = false;
      canvas.style.cursor = "grab";
      if (this.held && !this.demo) this.drop();
      else if (p && e.type === "pointerup") this.remove(p.i);
    };
    on("pointerup", up);
    on("pointercancel", up);
    on("pointerleave", () => {
      this.ptr.on = false;
      if (!this.held) this.picked = null;
    });
  }

  /** What's heard outside the canvas: Delete with the pointer on a file, and a visitor's own files. Answers what stops it. */
  hear() {
    const seen = () => {
      const r = this.canvas.getBoundingClientRect();
      return this.open && r.bottom > 0 && r.top < innerHeight;
    };
    const onKey = (e: KeyboardEvent) => {
      if ((e.key !== "Delete" && e.key !== "Backspace") || !this.picked || document.activeElement !== document.body || !seen()) return;
      e.preventDefault();
      this.remove(this.picked);
    };
    const onOver = (e: DragEvent) => {
      if (!e.dataTransfer?.types.includes("Files") || !seen()) return;
      e.preventDefault();
      e.dataTransfer.dropEffect = "copy";
    };
    const onDrop = (e: DragEvent) => {
      const files = [...(e.dataTransfer?.files ?? [])];
      if (!files.length || !seen()) return;
      e.preventDefault();
      void this.take(files, ...this.at(e));
    };
    window.addEventListener("keydown", onKey);
    window.addEventListener("dragover", onOver);
    window.addEventListener("drop", onDrop);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("dragover", onOver);
      window.removeEventListener("drop", onDrop);
    };
  }
}

/** Moves something held after the hand that has it: it swings around where it's held. */
export function carry(i: Placed & { vx: number; vy: number; vr: number; sp: Sprite }, hand: { x: number; y: number; gx: number; gy: number }, dt: number, turn = 0.55) {
  const arm = () => [hand.gx * Math.cos(i.r) - hand.gy * Math.sin(i.r), hand.gx * Math.sin(i.r) + hand.gy * Math.cos(i.r)];
  if (still()) {
    const [ax, ay] = arm();
    i.x = hand.x - ax;
    i.y = hand.y - ay;
    return;
  }
  const h = dt / 3;
  const m = (i.sp.w ** 2 + i.sp.h ** 2) / 9 + 400;
  for (let k = 0; k < 3; k++) {
    const [ax, ay] = arm();
    const fx = (hand.x - i.x - ax) * 620;
    const fy = (hand.y - i.y - ay) * 620;
    i.vx += (fx - i.vx * 34) * h;
    i.vy += (fy - i.vy * 34) * h;
    i.vr = clamp(i.vr + (((ax * fy - ay * fx) / m) * turn - i.vr * 9) * h, -9, 9);
    i.x += i.vx * h;
    i.y += i.vy * h;
    i.r += i.vr * h;
  }
}

/** A visitor's picture, as a print. */
function printed(name: string, b: ImageBitmap): Art {
  const k = 230 / Math.max(b.width, b.height);
  return print(name, (g, w, h) => g.drawImage(b, 0, 0, w, h), Math.max(90, b.width * k) + 16, Math.max(60, b.height * k) + 32);
}
/** Any other file: a sheet with its extension on it. */
function blank(f: File, name: string): Art {
  const ext = (f.name.split(".").pop() || "file").slice(0, 5);
  return {
    name,
    w: 190,
    h: 246,
    draw(g, w, h) {
      paper(g, w, h);
      txt(g, `.${ext}`, 16, 74, ext.length > 3 ? 44 : 58, { w: 700, c: INK, ls: -0.06 });
      lines(g, 16, 104, w - 32, 9, 11, rng(f.size));
      txt(g, name, 16, h - 15, 8.5, { f: MONO, c: "#777" });
    },
  };
}
