import { random } from "@/lib/portrait";
import { EDGE, FAN, FLOOR, SILL, WALL, YELLOW } from "./palette";
import { clamp, fit, lerp, paint, play, pointer, smooth, still } from "./ticker";
import { ASKS, JOBS, Win } from "./window";

/**
 * The front of the building: some eighty windows with an agent in each, on one canvas, and the
 * opened one on a second canvas over it. It measures the page, lights the windows, opens one under
 * the pointer (or one of its own when nobody touches it), and tells React when something it renders
 * has changed (`onChange`): the windows' buttons, the opened one's card and the sign.
 */

interface Cell {
  row: number;
  col: number;
  x: number;
  y: number;
  w: number;
  h: number;
}
export interface Box {
  x: number;
  y: number;
  w: number;
  h: number;
}
export interface Pane {
  key: string;
  win: Win;
  cell: Cell;
  /** Ms after the building appeared when its light comes on. */
  wakes: number;
}
interface Plan {
  W: number;
  H: number;
  phone: boolean;
  shaft: number;
  cols: number;
  cw: number;
  rh: number;
  tower: number;
  roof: number;
  top: number;
  rows: number;
}
export interface FrontElements {
  building: HTMLElement;
  hero: HTMLElement;
  sign: HTMLElement;
  ledge: HTMLElement;
  shaft: HTMLElement;
  front: HTMLCanvasElement;
  over: HTMLCanvasElement;
  card: HTMLElement;
}

const inside = (x: number, y: number, r: Box) => x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h;
const between = (v: number, a: number, b: number) => clamp(v, Math.min(a, b), Math.max(a, b));

export class Front {
  panes: Pane[] = [];
  opened: Pane | null = null;
  /** Where the opened window is, in the hero. */
  box: Box = { x: 0, y: 0, w: 0, h: 0 };
  /** Nobody has a question: the sign says so and the sky goes dark. */
  quiet = false;
  private plan: Plan | null = null;
  private wall: HTMLCanvasElement | null = null;
  private quietness = 0;
  private born = 0;
  private dirty = false;
  private touched = 0;
  private auto: Pane | null = null;
  /** The window the pointer is about to open, and the timer that opens or shuts one. */
  private aim: Pane | null = null;
  private timer: ReturnType<typeof setTimeout> | undefined;
  private hush: ReturnType<typeof setTimeout> | undefined;
  private pilot: ReturnType<typeof setTimeout> | undefined;
  private stops: (() => void)[] = [];

  constructor(
    private readonly el: FrontElements,
    private readonly onChange: () => void,
    private readonly onKnock: (loud: boolean) => void,
  ) {}

  start() {
    this.layout();
    const { hero } = this.el;
    let w = window.innerWidth;
    let h = window.innerHeight;
    const on = <K extends keyof WindowEventMap>(target: EventTarget, type: K, run: (e: WindowEventMap[K]) => void) => {
      target.addEventListener(type, run as EventListener, { passive: true });
      this.stops.push(() => target.removeEventListener(type, run as EventListener));
    };
    on(window, "resize", () => {
      // A phone's address bar coming and going isn't a new size.
      if (window.innerWidth === w && Math.abs(window.innerHeight - h) < 120) return;
      w = window.innerWidth;
      h = window.innerHeight;
      this.layout();
    });
    on(window, "scroll", () => {
      if (!this.opened || performance.now() - this.touched < 400) return;
      const top = -hero.getBoundingClientRect().top;
      if (this.box.y + this.box.h < top + 40 || this.box.y > top + window.innerHeight - 40) this.show(null);
    });
    on(hero, "pointermove", (e) => e.pointerType === "mouse" && this.point(e));
    on(hero, "pointerleave", () => {
      for (const p of this.panes) p.win.hovered = false;
      this.aim = null;
    });
    on(document, "pointerdown", (e) => {
      if (this.opened && e.pointerType !== "mouse" && !(e.target as Element).closest?.(".ab-card, .ab-pane, .ab-ledge")) this.show(null);
    });
    this.stops.push(play(hero, (now, dt) => this.frame(now, dt)));
    this.fly(0, still() ? 0 : 1500);
  }
  stop() {
    for (const stop of this.stops) stop();
    this.stops = [];
    clearTimeout(this.timer);
    clearTimeout(this.hush);
    clearTimeout(this.pilot);
  }

  get asking() {
    return this.panes.filter((p) => p.win.state === "ask");
  }

  // ── what a person does ──

  open(pane: Pane) {
    this.touch();
    clearTimeout(this.timer);
    this.timer = undefined;
    this.show(pane);
  }
  shut() {
    this.show(null);
  }
  answer(first: boolean) {
    if (!this.opened) return;
    this.touch();
    this.opened.win.answer(first);
    clearTimeout(this.hush);
    if (!this.asking.length) this.hush = setTimeout(() => !this.asking.length && this.setQuiet(true), still() ? 0 : 2600);
    this.onChange();
    paint();
  }
  /** The next one with a question. When there's none left, they all have theirs again. */
  next(): Pane | null {
    this.touch();
    const { asking } = this;
    if (!asking.length) {
      clearTimeout(this.hush);
      this.setQuiet(false);
      for (const p of this.panes) {
        const q = this.questionAt(p.cell);
        if (q) p.win.ask(q);
      }
      this.onChange();
      return null;
    }
    const pane = asking.find((p) => p !== this.opened) ?? asking[0];
    this.show(pane);
    return pane;
  }
  /** The window beside this one, for the arrow keys. */
  beside({ cell }: Pane, dx: number, dy: number) {
    return this.panes.find((p) => p.cell.col === cell.col + dx && p.cell.row === cell.row + dy);
  }

  private touch() {
    this.touched = performance.now();
    this.auto = null;
  }
  private setQuiet(on: boolean) {
    this.quiet = on;
    if (on) this.show(null);
    this.onChange();
    paint();
  }
  private show(pane: Pane | null) {
    if (pane === this.opened) return;
    this.opened = pane?.win.state === "empty" ? null : pane;
    if (this.opened) {
      this.box = this.place(this.opened);
      if (this.opened.win.state === "ask") this.onKnock(true);
    }
    this.onChange();
    paint();
  }

  private point(e: PointerEvent) {
    this.touch();
    const r = this.el.hero.getBoundingClientRect();
    const x = e.clientX - r.left;
    const y = e.clientY - r.top;
    const under = this.panes.find((p) => inside(x, y, p.cell)) ?? null;
    for (const p of this.panes) p.win.hovered = p === under;
    const later = (ms: number, run: () => void) => {
      clearTimeout(this.timer);
      this.timer = setTimeout(() => {
        this.timer = undefined;
        run();
      }, ms);
    };
    if (this.opened && (inside(x, y, this.box) || under === this.opened)) {
      clearTimeout(this.timer);
      this.timer = undefined;
      this.aim = null;
    } else if (under && under.win.state !== "empty" && !(e.target as Element).closest(".ab-ledge")) {
      if (this.aim === under) return;
      this.aim = under;
      later(this.opened ? 130 : 70, () => {
        if (this.aim === under) this.show(under);
        this.aim = null;
      });
    } else {
      this.aim = null;
      if (this.opened && !this.timer) later(240, () => this.show(null));
    }
  }

  /** While nobody touches it, a window opens now and then by itself. */
  private fly(turn: number, wait: number) {
    this.pilot = setTimeout(() => {
      const top = -this.el.hero.getBoundingClientRect().top;
      const busy = this.touched && performance.now() - this.touched < 12000;
      if (busy || this.opened || document.hidden || top > window.innerHeight * 0.5) return this.fly(turn, 1500);
      const want = turn % 2 || this.quiet ? "work" : "ask";
      const seen = this.panes.filter((p) => p.cell.y > top + 80 && p.cell.y + p.cell.h < top + window.innerHeight && p.win.state === want);
      const pane = seen[(turn * 5) % (seen.length || 1)];
      if (still()) {
        // One question stands open, and stays.
        if (pane) this.show(pane);
        return;
      }
      if (pane) {
        this.show(pane);
        this.auto = pane;
      }
      this.pilot = setTimeout(
        () => {
          if (this.auto && this.auto === this.opened) this.show(null);
          this.auto = null;
          this.fly(turn + 1, 2200);
        },
        turn ? 5200 : 8000,
      );
    }, wait);
  }

  // ── the building ──

  private questionAt({ row, col }: Cell) {
    const { phone, tower, cols } = this.plan!;
    const at = phone ? [[0, 2], [1, 1], [2, 3]] : [[1, tower + 2], [0, cols - 2], [2, Math.min(tower + 4, cols - 1)]];
    const i = at.findIndex(([r, k]) => r === row && k === col);
    return i < 0 ? null : ASKS[i];
  }

  private layout() {
    const { building, hero, sign, ledge, shaft: lift, front, over } = this.el;
    const W = document.documentElement.clientWidth;
    const vh = Math.max(window.innerHeight, 640);
    const phone = W < 720;
    const shaft = phone ? 40 : 72;
    const cols = phone ? 4 : Math.max(6, Math.round((W - shaft) / 124));
    const cw = (W - shaft) / cols;
    const tower = phone ? 1 : cols > 9 ? 3 : 2;
    const rh = phone ? cw * 1.14 : cw * 0.98;
    building.style.setProperty("--tower", `${tower * cw}px`);
    building.style.setProperty("--shaft", `${shaft}px`);
    const roof = sign.offsetTop + sign.offsetHeight + (phone ? 20 : 30);
    const top = Math.round(roof + ledge.offsetHeight + (phone ? 4 : 8));
    const rows = Math.max(5, Math.ceil((vh * 1.22 - top) / rh));
    const H = Math.round(top + rows * rh + 26);
    hero.style.height = `${H}px`;
    hero.style.minHeight = "0";
    lift.style.top = `${hero.offsetTop + roof - (phone ? 34 : 58)}px`;
    this.plan = { W, H, phone, shaft, cols, cw, rh, tower, roof, top, rows };

    const gap = phone ? 7 : 12;
    const was = new Map(this.panes.map((p) => [p.key, p]));
    let job = 0;
    this.panes = [];
    for (let row = -Math.ceil(top / rh); row < rows; row++) {
      for (let col = 0; col < cols; col++) {
        // Above the roof there's only the tower.
        if (row < 0 && (col >= tower || top + row * rh + gap < 66)) continue;
        const cell = { row, col, x: col * cw + gap, y: top + row * rh + gap, w: cw - gap * 2, h: rh - gap * 2 - 4 };
        const key = `${row}:${col}`;
        const question = this.questionAt(cell);
        const old = was.get(key);
        const win = old?.win ?? new Win(random(`w${key}`), Math.abs(row * 17 + col * 5) + this.panes.length);
        if (question && (!old || (!win.said && !this.quiet))) win.ask(question);
        else if (!old || win.state === "ask") {
          const d = old ? 1 : random(`d${key}`)();
          if (d >= 0.15) win.job(JOBS[(job++ * 5) % JOBS.length]);
          else if (d >= 0.055) win.sleep();
        }
        this.panes.push({ key, win, cell, wakes: old || still() ? 0 : 300 + random(`o${key}`)() * 1100 });
      }
    }
    this.opened = this.panes.find((p) => p.key === this.opened?.key) ?? null;
    if (this.opened) this.box = this.place(this.opened);
    fit(front, W, H);
    fit(over, W, H);
    this.drawWall();
    this.onChange();
    paint();
  }

  /** Where a window goes when it opens: around its place, and all of it in the browser's window. */
  private place({ cell }: Pane): Box {
    const { W, H, phone, shaft, tower, top } = this.plan!;
    const w = phone ? W - 20 : 452;
    const h = phone ? 282 : 306;
    const from = -this.el.hero.getBoundingClientRect().top;
    const lo = Math.max(from + 76, cell.col >= tower ? top + 4 : 76);
    const hi = Math.min(from + window.innerHeight - h - 14, H - h - 10);
    return { x: clamp(cell.x + cell.w / 2 - w / 2, phone ? 10 : 56, W - w - (phone ? 10 : shaft + 56)), y: between(cell.y + cell.h / 2 - h / 2, lo, hi), w, h };
  }

  /** What doesn't move, drawn once: the walls, floors and frames, and the scaffold the sign hangs on. */
  private drawWall() {
    const { W, H, phone, shaft, cw, rh, tower, roof, top, rows } = this.plan!;
    this.wall = document.createElement("canvas");
    const c = fit(this.wall, W, H);
    if (!c) return;
    const tw = tower * cw;
    const right = W - shaft;

    const { sign } = this.el;
    const h1 = sign.querySelector("h1")!;
    const words = [...h1.querySelectorAll<HTMLElement>("[data-word]")];
    const left = sign.offsetLeft;
    const width = Math.max(...words.map((e) => e.offsetLeft + e.offsetWidth)) + 6;
    const lines = Math.max(1, Math.round(h1.offsetHeight / parseFloat(getComputedStyle(h1).lineHeight)));
    const lh = sign.offsetHeight / lines;
    const n = Math.max(3, Math.round(width / (phone ? 44 : 74)));
    const g = width / n;
    c.strokeStyle = WALL;
    c.lineWidth = phone ? 1.5 : 2.5;
    c.beginPath();
    for (let i = 0; i <= n; i++) {
      c.moveTo(left + i * g, sign.offsetTop + lh * 0.3);
      c.lineTo(left + i * g, roof);
    }
    for (let l = 0; l < lines; l++) {
      for (const f of [0.34, 0.78]) {
        c.moveTo(left, sign.offsetTop + lh * (l + f));
        c.lineTo(left + width, sign.offsetTop + lh * (l + f));
      }
    }
    for (let i = 0; i < n; i++) {
      c.moveTo(left + (i + (i % 2)) * g, roof);
      c.lineTo(left + (i + 1 - (i % 2)) * g, sign.offsetTop + lh * (lines - 0.22));
    }
    c.stroke();

    const fill = (color: string, x: number, y: number, w: number, h: number) => {
      c.fillStyle = color;
      c.fillRect(x, y, w, h);
    };
    fill(WALL, 0, 0, tw, H);
    fill(WALL, 0, roof, W, H - roof);
    fill(EDGE, tw, roof, right - tw, 3);
    fill(EDGE, tw - 1, 0, 1, roof);
    for (let row = -Math.ceil(top / rh); row <= rows; row++) fill(FLOOR, 0, top + row * rh - 2, row <= 0 ? tw : right, 3);
    fill(FLOOR, tw - 1, roof, 2, H);
    for (const { cell: k } of this.panes) {
      fill(EDGE, k.x - 3, k.y - 3, k.w + 6, k.h + 6);
      fill(SILL, k.x - 6, k.y + k.h + 3, k.w + 12, phone ? 3 : 4);
    }
    // A drainpipe, and some fans.
    fill(FLOOR, tw + cw * (phone ? 2 : 5) - 2, top - 2, phone ? 3 : 5, H);
    const rnd = random("fans");
    for (const { cell: k, win } of this.panes) {
      if (rnd() >= 0.09 || phone || win.state === "ask") continue;
      fill(FAN, k.x + 8, k.y + k.h + 6, 34, 15);
      c.fillStyle = WALL;
      c.beginPath();
      c.arc(k.x + 18, k.y + k.h + 13.5, 5, 0, Math.PI * 2);
      c.fill();
    }
  }

  // ── each frame ──

  private frame(now: number, dt: number) {
    const c = this.el.front.getContext("2d");
    if (!this.plan || !this.wall || !c) return;
    this.born ||= now;
    const calm = still();
    const { W, H } = this.plan;
    const d = this.el.front.width / W;
    const r = this.el.hero.getBoundingClientRect();
    c.setTransform(1, 0, 0, 1, 0, 0);
    c.clearRect(0, 0, this.el.front.width, this.el.front.height);
    c.drawImage(this.wall, 0, 0);
    c.setTransform(d, 0, 0, d, 0, 0);
    this.quietness += ((this.quiet ? 1 : 0) - this.quietness) * (calm ? 1 : 1 - Math.exp(-dt * 1.2));
    for (const pane of this.panes) {
      const { win, cell: k } = pane;
      const goal = this.opened === pane ? 1 : 0;
      win.hover += ((win.hovered ? 1 : 0) - win.hover) * Math.min(1, dt * 12);
      if (now - this.born < pane.wakes) continue;
      if (calm) win.open = goal;
      else {
        // A spring swings it open.
        win.openSpeed += (190 * (goal - win.open) - 25 * win.openSpeed) * dt;
        win.open += win.openSpeed * dt;
        if (!goal && win.open < 0.001) win.open = win.openSpeed = 0;
      }
      const seen = r.top + k.y < window.innerHeight + 40 && r.top + k.y + k.h > -40;
      if (!seen && win.open === 0) continue;
      if (pointer.x === null || pointer.y === null || !win.at) win.head?.sense(null);
      else win.head?.sense(pointer.x - r.left - win.at.x, pointer.y - r.top - win.at.y, win.at.size);
      win.step(now, dt, lerp(1, 0.5 + win.deco * 0.25, this.quietness));
      if (win.open === 0) this.drawPane(c, pane, now, calm);
    }

    const up = this.panes.filter((p) => p.win.open > 0).sort((a, b) => a.win.open - b.win.open);
    const over = this.el.over.getContext("2d");
    if (over && (up.length || this.dirty)) {
      over.setTransform(d, 0, 0, d, 0, 0);
      over.clearRect(0, 0, W, H);
      this.dirty = up.length > 0;
      for (const pane of up) this.drawOpened(over, pane, now);
    }
    if (up.length) {
      // The others step back.
      c.fillStyle = `oklch(0.13 0.01 275 / ${Math.min(0.26, up[up.length - 1].win.open * 0.26)})`;
      for (const { win, cell: k } of this.panes) if (win.alarm < 0.5) c.fillRect(k.x, k.y, k.w, k.h);
    }
    if (this.opened) this.el.card.style.opacity = String(calm ? 1 : smooth((this.opened.win.open - 0.7) / 0.28));
  }

  private drawPane(c: CanvasRenderingContext2D, { win, cell: k }: Pane, now: number, calm: boolean) {
    let shake = 0;
    if (win.state === "ask" && !calm) {
      const kn = win.knock(now);
      if (kn.since < 0.25) shake = Math.sin(kn.since * 90) * 1.6 * (1 - kn.since / 0.25);
      if (kn.id && win.heard !== kn.id) {
        win.heard = kn.id;
        if (kn.since < 0.1) this.onKnock(false);
      }
    }
    if (win.alarm > 0.02) {
      c.globalAlpha = win.alarm;
      c.fillStyle = YELLOW;
      c.fillRect(k.x - 3 + shake, k.y - 3, k.w + 6, k.h + 6);
      c.fillRect(k.x - 6, k.y + k.h + 3, k.w + 12, 4);
      c.globalAlpha = 1;
    }
    win.draw(c, k.x + shake, k.y, k.w, k.h, 0, now);
    if (win.alarm >= 0.5) return;
    if (win.deco2 > 0.35) {
      c.fillStyle = EDGE;
      c.fillRect(k.x, k.y + k.h * 0.2, k.w, 2);
    }
    if (win.hover > 0.02) {
      c.strokeStyle = `rgb(255 255 255 / ${win.hover * 0.5})`;
      c.lineWidth = 1.5;
      c.strokeRect(k.x - 1, k.y - 1, k.w + 2, k.h + 2);
    }
  }

  /** A window on its way to `box` or back, its two sashes swung out. */
  private drawOpened(c: CanvasRenderingContext2D, { win, cell: k }: Pane, now: number) {
    const o = win.open;
    const oc = clamp(o, 0, 1);
    const to = this.opened?.win === win ? (win.to = this.box) : (win.to ?? this.box);
    const X = lerp(k.x, to.x, o);
    const Y = lerp(k.y, to.y, o);
    const W = lerp(k.w, to.w, o);
    const H = lerp(k.h, to.h, o);
    const f = lerp(3, 7, oc);
    const asks = win.alarm > 0.5;
    const frame = asks ? "white" : SILL;
    const out = (this.plan!.phone ? 0 : 46) * oc;
    const skew = 16 * oc;
    if (out > 1) {
      for (const s of [-1, 1]) {
        const hinge = s < 0 ? X - f : X + W + f;
        c.beginPath();
        c.moveTo(hinge, Y - f);
        c.lineTo(hinge + s * out, Y - f - skew);
        c.lineTo(hinge + s * out, Y + H + f + skew);
        c.lineTo(hinge, Y + H + f);
        c.closePath();
        c.fillStyle = asks ? "oklch(0.95 0.1 98 / .5)" : "oklch(0.75 0.12 275 / .16)";
        c.fill();
        c.lineWidth = 5;
        c.lineJoin = "round";
        c.strokeStyle = frame;
        c.stroke();
      }
    }
    c.fillStyle = frame;
    c.fillRect(X - f, Y - f, W + f * 2, H + f * 2);
    win.draw(c, X, Y, W, H, oc, now);
    c.fillStyle = frame;
    c.fillRect(X - f * 2, Y + H, W + f * 4, f * 1.5);
  }
}
