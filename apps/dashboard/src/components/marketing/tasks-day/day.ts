import type { PointerEvent as ReactPointerEvent, KeyboardEvent as ReactKeyboardEvent } from "react";
import { clamp, fit, lerp, paint, play, smooth, still } from "../building/ticker";
import { makeCrew, makeHands } from "./bots";
import { SANS } from "../building/palette";
import { MONO } from "./colours";
import { hhmm, retimed, type Job } from "./job";
import { saying } from "./saying";
import { Letterbox } from "./scenes/paper";
import { Line } from "./scenes/line";
import { Nap } from "./scenes/nap";
import { Owns, type Own } from "./scenes/own";
import { Stairs, STEPS } from "./scenes/stairs";
import { Tidy } from "./scenes/tidy";
import { Words } from "./words";
import { DAY_END, hourAt, screensAt, TAU, World, ZOOM_END, type Spot } from "./world";

/** Where the dial goes when the day is over. */
export const DIAL: [says: string, hour: number][] = [
  ["Two in the morning", 2.02],
  ["Nine in the morning", 9.02],
  ["Seven past one", 13.03],
  ["Half past three", 15.45],
  ["Six in the evening", 18],
];
/** The things of the day that would stand in a new job's way: where they are, and how far aside it steps. */
const CROWDED: [hour: number, wide: number, narrow: number][] = [[9, -150, 0], [2, 260, 120], [13.1, -250, -120], [15.5, 330, 120], [18, 20, 20]];
const MOST = 6;

export interface Parts {
  day: HTMLElement;
  stage: HTMLElement;
  sky: HTMLCanvasElement;
  world: HTMLCanvasElement;
  say: HTMLElement;
  over: HTMLElement;
  hits: HTMLElement;
  disc: HTMLElement;
  ground: HTMLElement;
  clock: HTMLElement;
  /** Told what the sky says after a button was pressed. */
  heard: HTMLElement;
}

/**
 * One day, from midnight to midnight, on a planet that turns as the page scrolls. How far the page
 * is scrolled is the only truth: playing, dragging the sun and turning the planet all scroll it.
 */
export class Day {
  readonly world = new World();
  readonly tidy: Tidy;
  readonly paper: Letterbox;
  readonly stairs: Stairs;
  readonly line: Line;
  readonly nap: Nap;
  readonly owns: Owns;
  playing = false;
  private readonly words: Words;
  private readonly hands = makeHands();
  private made = 0;
  /** Somebody has done something, so the day never starts by itself again. */
  private touched = false;
  private until: number | null = null;
  /** Where playing has scrolled to, in fractions of a pixel. */
  private y = 0;
  private glide: { from: number; to: number; u: number; seconds: number; then?: () => void } | null = null;
  private heardUntil = 0;
  private ends: (() => void)[] = [];

  constructor(private readonly el: Parts, private readonly changed: () => void) {
    const crew = makeCrew();
    this.tidy = new Tidy(this.world, crew);
    this.paper = new Letterbox(this.world, crew);
    this.stairs = new Stairs(this.world, crew);
    this.line = new Line(this.world, crew, this.hands[0]);
    this.nap = new Nap(this.world, crew);
    this.owns = new Owns(this.world);
    this.words = new Words(this.world, el.say, el.over);
  }

  start() {
    const { stage } = this.el;
    const listen = new AbortController();
    const quiet = { passive: true, signal: listen.signal } as const;
    const isPlay = (e: Event) => e.target instanceof Element && e.target.closest("[data-play]") !== null;
    this.resize();
    window.addEventListener("wheel", this.letGo, quiet);
    window.addEventListener("touchmove", this.letGo, quiet);
    window.addEventListener("pointerdown", (e) => !isPlay(e) && this.letGo(), quiet);
    window.addEventListener("keydown", (e) => (e.key === "Tab" || !isPlay(e)) && this.letGo(), quiet);
    window.addEventListener("scroll", paint, quiet);
    stage.addEventListener("pointermove", paint, quiet);
    const size = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(() => this.resize());
    size?.observe(stage);
    this.ends = [() => listen.abort(), () => size?.disconnect(), play(stage, (_, dt) => this.frame(dt))];
  }
  stop() {
    for (const end of this.ends) end();
    this.ends = [];
  }

  private resize() {
    const { world: v } = this;
    const { clientWidth: w, clientHeight: h } = this.el.stage;
    if (!w || !h || (w === v.w && h === v.h)) return;
    const at = v.h && v.Z === 0 && this.scrolled > 0 ? v.T : null;
    v.resize(w, h);
    // The page is as long as the window is high: stay at the hour, not at the pixel.
    if (at !== null) this.setHour(at);
    paint();
  }

  // Moving through the day.

  private get top() {
    return this.el.day.getBoundingClientRect().top;
  }
  private get scrolled() {
    return Math.max(0, -this.top);
  }
  private goTo(y: number) {
    // Whole pixels: between two, a line of the page shows above the stage.
    window.scrollTo({ top: Math.round(y + this.top + window.scrollY), behavior: "instant" });
  }
  private setHour(hour: number) {
    this.goTo(screensAt(clamp(hour, 0, 24)) * this.world.h);
  }

  private letGo = () => {
    this.touched = true;
    this.glide = null;
    if (this.playing) this.setPlaying(false);
  };

  setPlaying(on: boolean, until: number | null = null) {
    this.until = until;
    this.y = this.scrolled;
    this.glide = null;
    if (this.playing === on) return;
    this.playing = on;
    this.changed();
    paint();
  }
  /** The button at the clock. */
  toggle() {
    this.touched = true;
    if (!this.playing && this.scrolled > (DAY_END - 0.02) * this.world.h) this.goTo(0);
    this.setPlaying(!this.playing);
  }

  glideTo(hour: number, then?: () => void) {
    this.touched = true;
    this.setPlaying(false);
    if (still()) {
      this.setHour(hour);
      then?.();
      return;
    }
    const from = this.scrolled;
    const to = screensAt(hour) * this.world.h;
    this.glide = { from, to, u: 0, seconds: clamp(Math.abs(to - from) / 3200, 0.7, 2.2), then };
  }

  private move(dt: number) {
    const { world: v, glide } = this;
    if (glide) {
      glide.u = Math.min(1, glide.u + dt / glide.seconds);
      this.goTo(lerp(glide.from, glide.to, smooth(glide.u)));
      if (glide.u === 1) {
        this.glide = null;
        glide.then?.();
      }
    }
    if (!this.touched && !this.playing && !v.still && v.now > 2.6 && window.scrollY < 4) this.setPlaying(true);
    if (!this.playing) return;
    if (Math.abs(this.scrolled - this.y) > 40) this.y = this.scrolled;
    this.y += dt * (this.until === null ? 72 : 95) * (v.h / 860);
    const end = this.until ?? (ZOOM_END + 0.1) * v.h;
    this.goTo(Math.min(this.y, end));
    if (this.y >= end) {
      this.touched = true;
      this.setPlaying(false);
    }
  }

  // What the page's buttons do.

  /** The button beside the words does what a click in the scene does. */
  act() {
    const id = this.words.shown?.id;
    if (id === "two") this.tidy.mess();
    if (id === "nine") this.paper.send();
    if (id === "steps") this.stairs.act();
    if (id === "line") this.line.more();
    if (id === "nap") this.nap.act();
    this.pressed();
  }
  pressStep(i: number) {
    this.stairs.toggle(i);
    this.pressed();
  }
  pressLetterbox() {
    this.paper.send();
    this.pressed();
  }
  pressCalendar() {
    this.nap.act();
    this.pressed();
  }
  private pressed() {
    this.letGo();
    this.heardUntil = this.world.now + 12;
    paint();
  }

  /** Drag the sun or the moon. */
  grabDisc(e: ReactPointerEvent<HTMLElement>) {
    const { world: v } = this;
    const el = e.currentTarget;
    e.preventDefault();
    el.focus({ preventScroll: true });
    this.letGo();
    el.setPointerCapture(e.pointerId);
    const angle = (ev: { clientX: number; clientY: number }) => Math.atan2((ev.clientX - v.cx) / v.rx, (v.oy - (ev.clientY - this.stageTop)) / v.ry);
    let last = angle(e);
    let hour = v.T;
    el.onpointermove = (ev) => {
      const a = angle(ev);
      let d = a - last;
      if (d > Math.PI) d -= TAU;
      if (d < -Math.PI) d += TAU;
      last = a;
      hour = clamp(hour + (d / Math.PI) * (v.day ? 13.6 : 10.4), 0, 24);
      v.T = hour;
      this.setHour(hour);
    };
    el.onpointerup = el.onpointercancel = () => (el.onpointermove = null);
  }
  discKey(e: ReactKeyboardEvent) {
    const by: Record<string, number | undefined> = { ArrowRight: 0.25, ArrowUp: 0.25, ArrowLeft: -0.25, ArrowDown: -0.25, PageUp: 1, PageDown: -1, Home: -24, End: 24 };
    const d = by[e.key];
    if (d === undefined) return;
    e.preventDefault();
    this.letGo();
    // From where it's going, so keys pressed quickly add up.
    this.setHour(hourAt(this.scrolled / this.world.h) + d);
  }

  /** Turn the planet by its ground, or drop some rubbish on it at night. */
  grabGround(e: ReactPointerEvent<HTMLElement>) {
    if (e.button) return;
    const { world: v } = this;
    const el = e.currentTarget;
    const x = e.clientX;
    const from = v.T;
    let turning = false;
    el.setPointerCapture(e.pointerId);
    el.onpointermove = (ev) => {
      if (!turning && Math.abs(ev.clientX - x) < 7) return;
      turning = true;
      el.dataset.turning = "";
      if (v.z >= 0.5) return;
      v.T = clamp(from - (ev.clientX - x) / v.hour, 0, 24);
      this.setHour(v.T);
    };
    const end = () => {
      el.onpointermove = el.onpointerup = el.onpointercancel = null;
      delete el.dataset.turning;
    };
    el.onpointercancel = end;
    el.onpointerup = (ev) => {
      end();
      const at = v.under(ev.clientX, ev.clientY - this.stageTop);
      if (!turning && v.T < 3 && v.z === 0 && at.up > 0) this.tidy.drop(at.hour, at.up);
      paint();
    };
  }

  // The visitor's own jobs.

  add(job: Job) {
    const { world: v, owns } = this;
    const interval = job.kind === "interval";
    const hour = interval ? v.T + owns.beside : job.min / 60;
    const crowd = CROWDED.map(([at, wide, narrow]) => [at, v.mob ? narrow : wide]);
    for (const o of owns.list) if (o.job.kind !== "interval") crowd.push([o.hour, v.mob ? clamp(o.aside + 170, -120, 120) : o.aside + 170]);
    const aside = interval ? 0 : (crowd.findLast(([at]) => Math.abs(at - hour) < 0.35)?.[1] ?? 0);
    const own: Own = { id: ++this.made, job, who: this.hands[(this.made - 1) % this.hands.length], hour, aside, drop: 0, held: false, fired: -9 };
    owns.list = [...owns.list, own].slice(-MOST);
    this.changed();
    if (interval) {
      if (v.Z > 0) this.glideTo(0.5, () => this.setPlaying(true));
      else this.setPlaying(!still());
      return own;
    }
    // Go to just before it, back through the day if need be, and let the clock reach it.
    this.glideTo(hourAt(Math.max(0, screensAt(hour) - 0.34)), () => {
      own.drop = 0;
      if (still()) this.setHour(hour + 0.02);
      else this.setPlaying(true, screensAt(Math.min(24, hour + 0.06)) * v.h);
    });
    return own;
  }
  remove(own: Own) {
    this.owns.list = this.owns.list.filter((o) => o !== own);
    this.changed();
    paint();
  }
  /** To another time of day. An interval has none. */
  retime(own: Own, min: number) {
    if (own.job.kind === "interval") return;
    own.job = retimed(own.job, min);
    own.hour = own.job.min / 60;
    this.changed();
    paint();
  }
  nudge(own: Own, by: number) {
    if (own.job.kind === "interval") return;
    this.retime(own, own.job.min + by);
    this.glideTo(Math.max(0, own.hour - 0.05));
  }
  grabOwn(own: Own, e: ReactPointerEvent<HTMLElement>) {
    const { world: v } = this;
    const el = e.currentTarget;
    e.preventDefault();
    el.focus({ preventScroll: true });
    if (v.z > 0.8) return this.glideTo(Math.max(0, own.hour - 0.1));
    if (own.job.kind === "interval") return;
    this.letGo();
    el.setPointerCapture(e.pointerId);
    const under = (ev: { clientX: number; clientY: number }) => v.under(ev.clientX, ev.clientY - this.stageTop).hour;
    const x = e.clientX;
    const off = under(e) - own.hour;
    el.onpointermove = (ev) => {
      if (!own.held && Math.abs(ev.clientX - x) < 5) return;
      if (!own.held) own.aside = 0;
      own.held = true;
      const hour = clamp(under(ev) - off, 0, 23.99);
      // To five minutes, but it's carried smoothly.
      this.retime(own, Math.round(hour * 12) * 5);
      own.hour = hour;
      if (ev.clientX > v.w - 60) this.setHour(v.T + 0.03);
      if (ev.clientX < 60) this.setHour(v.T - 0.03);
    };
    el.onpointerup = el.onpointercancel = () => {
      el.onpointermove = null;
      if (!own.held || own.job.kind === "interval") return;
      own.held = false;
      own.hour = own.job.min / 60;
      own.drop = 0.75;
      paint();
    };
  }

  // The clock.

  /** Where the stage is in the window: it moves up once the day is over. */
  private stageTop = 0;

  private frame(dt: number) {
    const { world: v, el } = this;
    v.still = still();
    v.now += dt;
    v.vis = v.still ? 2 : v.now;
    this.move(dt);
    this.stageTop = el.stage.getBoundingClientRect().top;
    const screens = (this.playing ? this.y : this.scrolled) / v.h;
    const was = v.T;
    const hour = hourAt(screens);
    const ease = v.still || this.playing ? 1 : 1 - Math.exp(-dt * 13);
    v.T = lerp(v.T, hour, ease);
    if (Math.abs(v.T - hour) < 0.0004) v.T = hour;
    v.Z = lerp(v.Z, clamp((screens - DAY_END) / (ZOOM_END - DAY_END), 0, 1), ease);
    if (v.Z < 0.0005) v.Z = 0;
    v.see();
    for (const scene of [this.tidy, this.paper, this.stairs, this.line, this.nap]) scene.step(dt);
    this.owns.step(dt, was);
    // A day torn off has moved the sky.
    v.see();
    this.draw(dt);
    const s = saying(this);
    if (this.words.set(s) && v.now < this.heardUntil) el.heard.textContent = `${s.a} ${s.b} ${s.sub}`;
    this.words.paint();
    this.place();
  }

  private draw(dt: number) {
    const { world: v, el } = this;
    const sky = fit(el.sky, v.w, v.h);
    const g = fit(el.world, v.w, v.h);
    if (!sky || !g) return;
    v.drawSky(sky);
    g.clearRect(0, 0, v.w, v.h);
    v.drawHouses(g);
    for (const scene of [this.tidy, this.paper, this.stairs, this.line, this.nap, this.owns]) scene.draw(g);
    v.drawPlanet(g);
    v.drawPlanes(g, dt);
  }

  /** The real buttons over the scene, so it can be clicked, touched and tabbed to, and the clock on the ground. */
  private place() {
    const { world: v, el, stairs, nap } = this;
    const flat = v.z < 0.01;
    const far = v.z > 0.8;
    const P = v.P;
    const put = (key: string, on: boolean, at: () => Spot, w: number, h: number) => {
      const b = el.hits.querySelector<HTMLElement>(`[data-hit="${key}"]`);
      if (!b) return;
      if (b.hidden === on) b.hidden = !on;
      if (!on) return;
      const p = at();
      b.style.width = `${w}px`;
      b.style.height = `${h}px`;
      b.style.transform = `translate(${p.x - w / 2}px,${p.y - h}px) rotate(${p.a}rad)`;
    };
    for (let i = 0; i < STEPS.length; i++) {
      put(`step${i}`, flat && v.near(12.8, 13.8), () => v.spot(stairs.hour, stairs.x0 + (i + 0.5) * stairs.width, -10), stairs.width * P, (stairs.top(i) + 10) * P);
    }
    put("letterbox", flat && v.near(8.7, 9.6), () => v.spot(this.paper.hour, this.paper.x), 208 * P * this.paper.k, 354 * P * this.paper.k);
    put("calendar", flat && v.near(v.mob ? 17.7 : 17.86, 18.7), () => v.spot(nap.hour, nap.x, 24), 236 * P * nap.k, 330 * P * nap.k);
    DIAL.forEach(([, hour], i) => put(`dial${i}`, far, () => v.spot(hour, 0, -4), v.mob ? 34 : 56, v.mob ? 40 : 58));
    for (const o of this.owns.list) put(`own${o.id}`, far || Math.abs(v.T - o.hour) * v.hour < v.w, () => v.spot(o.hour, o.aside + 20), far ? 44 : 150 * P, far ? 50 : 126 * P);

    const { disc, clock, ground } = el;
    disc.style.width = disc.style.height = `${v.dr * 2}px`;
    disc.style.transform = `translate(${v.dx - v.dr}px,${v.dy - v.dr}px)`;
    const min = Math.floor(v.T * 60 + 1e-3) % 1440;
    const later = 3 - nap.left;
    const label = nap.turn ? `+${later} day${later > 1 ? "s" : ""}` : hhmm(min);
    if (clock.textContent !== label) {
      clock.textContent = label;
      disc.setAttribute("aria-valuenow", String(min));
      disc.setAttribute("aria-valuetext", label);
    }
    ground.style.transform = `translate(-50%,${lerp(v.rim0 + (v.short ? 38 : v.mob ? 54 : 66), v.cy - (v.short ? 52 : v.mob ? 62 : 78), v.z)}px)`;
    ground.style.width = v.z > 0.5 ? `${Math.min(330, v.R * 1.62)}px` : "";
    ground.toggleAttribute("data-small", v.z > 0.5);
    ground.toggleAttribute("data-leaving", v.z > 0.3);
  }
}

/** The faces the canvas and the words are measured in. */
export const faces = () => Promise.all([`600 40px ${SANS}`, `600 20px ${MONO}`].map((f) => document.fonts?.load(f))).catch(() => {});
