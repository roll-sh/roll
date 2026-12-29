/**
 * Bots' heads in motion (docs/code/bots.md §10.1, "Cost"): one ticker for every avatar on the page.
 * A head that has settled and has nothing coming (no loop at its size, no blink due) leaves the
 * frame loop: a still avatar costs nothing. When none is moving there are no frames at all, only
 * one timer for the next blink. Offscreen heads (one shared IntersectionObserver) and a hidden tab
 * run nothing. The pointer is one listener; heads that turn toward it read where they are only
 * when it moves, all reads before any writes.
 */

import {
  attend,
  attends,
  beatLeft,
  BLINK_SECONDS,
  blinkAt,
  blinks,
  CHANNELS,
  type Behaviour,
  type Frame,
  frameOf,
  type Gesture,
  GESTURE_SECONDS,
  gestureOf,
  gesturePose,
  glances,
  keeps,
  loopPose,
  loops,
  type Pose,
  pullOf,
  type Pull,
  restPose,
  type Rig,
  type Temperament,
} from "./bot-motion";
import { heads } from "./heads-held";

interface Mover {
  el: Element;
  visible: boolean;
  /** Advance to `now` (ms); false once it has settled. */
  frame(now: number, dt: number): boolean;
  /** When it next moves by itself (a blink, a glance), in ms, or Infinity. */
  due(): number;
  /** How it reacts to the pointer. */
  attending(): "none" | "near" | "page";
  /** The pointer moved: true if that moves it. */
  sense(pointer: { x: number; y: number } | null, box: DOMRect | null): boolean;
  /** Came into view: drop to where it should be now (whatever happened offscreen happened). */
  show(now: number): void;
}

// ── the ticker ──

const movers = new Set<Mover>();
const moving = new Set<Mover>();
let raf = 0;
let timer: ReturnType<typeof setTimeout> | null = null;
let last = 0;
let pointer: { x: number; y: number } | null = null;
let pointerMoved = false;
let io: IntersectionObserver | null = null;
const byEl = new Map<Element, Mover>();
let listening = false;

const hidden = () => typeof document !== "undefined" && document.visibilityState === "hidden";
heads.free = () => {
  last = performance.now();
  schedule();
};

function tick(now: number) {
  raf = 0;
  if (heads.held) return;
  const dt = Math.min(0.05, Math.max(0, (now - last) / 1000));
  last = now;
  if (pointerMoved) {
    pointerMoved = false;
    // Reads first (every box), then writes (the frames below).
    const boxes: [Mover, DOMRect | null][] = [];
    for (const m of movers) if (m.visible && m.attending() !== "none") boxes.push([m, pointer ? m.el.getBoundingClientRect() : null]);
    for (const [m, box] of boxes) if (m.sense(pointer, box)) moving.add(m);
  }
  for (const m of movers) if (m.visible && !moving.has(m) && m.due() <= now) moving.add(m);
  for (const m of moving) if (!m.visible || !m.frame(now, dt)) moving.delete(m);
  schedule();
}

function schedule() {
  if (timer) clearTimeout(timer);
  timer = null;
  if (heads.held || hidden() || typeof requestAnimationFrame === "undefined") return;
  if (moving.size || pointerMoved) {
    if (!raf) {
      if (!last) last = performance.now();
      raf = requestAnimationFrame(tick);
    }
    return;
  }
  let next = Infinity;
  for (const m of movers) if (m.visible) next = Math.min(next, m.due());
  if (next === Infinity) return;
  timer = setTimeout(
    () => {
      timer = null;
      last = performance.now();
      if (!raf) raf = requestAnimationFrame(tick);
    },
    Math.max(0, next - performance.now()),
  );
}

function wake(m: Mover) {
  if (!m.visible) return;
  moving.add(m);
  if (!raf && !heads.held && !hidden() && typeof requestAnimationFrame !== "undefined") {
    last = performance.now();
    raf = requestAnimationFrame(tick);
  }
}

function onPointer(e: PointerEvent) {
  pointer = { x: e.clientX, y: e.clientY };
  pointerMoved = true;
  schedule();
}
function onLeave() {
  pointer = null;
  pointerMoved = true;
  schedule();
}
function onVisibility() {
  if (hidden()) {
    if (raf) cancelAnimationFrame(raf);
    raf = 0;
    if (timer) clearTimeout(timer);
    timer = null;
    return;
  }
  const now = performance.now();
  last = now;
  for (const m of movers) if (m.visible) m.show(now);
  schedule();
}

function join(m: Mover) {
  movers.add(m);
  byEl.set(m.el, m);
  if (!listening && typeof window !== "undefined") {
    listening = true;
    window.addEventListener("pointermove", onPointer, { passive: true });
    document.documentElement.addEventListener("pointerleave", onLeave);
    document.addEventListener("visibilitychange", onVisibility);
  }
  if (typeof IntersectionObserver === "undefined") {
    m.visible = true;
  } else {
    io ??= new IntersectionObserver(
      (entries) => {
        const now = performance.now();
        for (const e of entries) {
          const it = byEl.get(e.target);
          if (!it) continue;
          const was = it.visible;
          it.visible = e.isIntersecting;
          if (it.visible && !was) {
            if (!heads.held) it.show(now);
            wake(it);
          } else if (!it.visible) moving.delete(it);
        }
        schedule();
      },
      { rootMargin: "48px" },
    );
    io.observe(m.el);
  }
}

function leave(m: Mover) {
  movers.delete(m);
  moving.delete(m);
  byEl.delete(m.el);
  io?.unobserve(m.el);
  if (!movers.size && listening) {
    listening = false;
    window.removeEventListener("pointermove", onPointer);
    document.documentElement.removeEventListener("pointerleave", onLeave);
    document.removeEventListener("visibilitychange", onVisibility);
    io?.disconnect();
    io = null;
    if (raf) cancelAnimationFrame(raf);
    raf = 0;
  }
  schedule();
}

// ── a head ──

/** The elements a head moves; any may be missing (an uploaded image has no eyes). */
export interface Parts {
  root: Element;
  head: SVGElement | null;
  shell: SVGElement[];
  features: SVGElement | null;
  eyes: SVGElement | null;
  eye: SVGElement[];
}

export interface HeadSpec {
  behaviour: Behaviour;
  rig: Rig;
  temperament: Temperament;
  /** The eyes (and an idle head) follow the pointer wherever it is. */
  look: boolean;
  reduced: boolean;
}

/** Spring rates (rad/s), critically damped: no overshoot, ever. The head comes round in about 300 ms, the eyes faster. */
const RATE: Record<(typeof CHANNELS)[number], number> = { tilt: 13, x: 14, y: 14, lean: 13, turn: 13, pitch: 13, eyeX: 24, eyeY: 24, open: 26 };

function apply(parts: Parts, f: Frame, written: Map<Element, string>) {
  const set = (el: Element | null | undefined, v: string) => {
    if (!el || written.get(el) === v) return;
    written.set(el, v);
    if (v) el.setAttribute("transform", v);
    else el.removeAttribute("transform");
  };
  set(parts.head, f.head);
  for (const el of parts.shell) set(el, f.shell);
  set(parts.features, f.features);
  set(parts.eyes, f.eyes);
  parts.eye.forEach((el, i) => set(el, f.eye[i] ?? ""));
}

/**
 * One avatar's head: springs from where it is to where its behaviour, the pointer, a gesture and
 * a blink put it. Made on mount, told of every change with `set`, ended with `stop`.
 */
export class Head implements Mover {
  el: Element;
  visible = false;
  private parts: Parts;
  private spec: HeadSpec;
  private pose: Pose;
  private vel: Record<string, number> = {};
  private written = new Map<Element, string>();
  private pull: Pull = { x: 0, y: 0, w: 0 };
  private gesture: { g: Gesture; at: number } | null = null;
  /** A change waiting for the loop's gesture to finish. */
  private pending: { b: Behaviour; at: number } | null = null;
  private blink = { at: -Infinity, next: Infinity };
  private glance = { at: -Infinity, dir: 0, next: Infinity };
  private joined = false;
  private seen = false;

  constructor(parts: Parts, spec: HeadSpec) {
    this.parts = parts;
    this.el = parts.root;
    this.spec = spec;
    this.pose = restPose(spec.behaviour, spec.temperament);
    // The server drew the rest pose; this is the same, so nothing jumps.
    for (const el of [parts.head, ...parts.shell, parts.features, parts.eyes, ...parts.eye]) if (el) this.written.set(el, el.getAttribute("transform") ?? "");
    this.setup(performance.now());
  }

  set(spec: HeadSpec) {
    const now = performance.now();
    // What it's acting out now (a change may be waiting for a gesture to finish).
    const shown = this.spec.behaviour;
    const wasReduced = this.spec.reduced;
    this.spec = { ...spec, behaviour: shown };
    if (spec.reduced || wasReduced) {
      this.spec = spec;
      this.pending = null;
      this.gesture = null;
    } else if (spec.behaviour === shown) {
      this.pending = null;
    } else {
      const left = this.pending ? (this.pending.at - now) / 1000 : beatLeft(shown, this.loopT(now));
      if (left > 0) this.pending = { b: spec.behaviour, at: this.pending?.at ?? now + left * 1000 };
      else this.enter(shown, spec.behaviour, now);
    }
    this.setup(now);
  }

  stop() {
    if (this.joined) leave(this);
    this.joined = false;
  }

  private enter(from: Behaviour, to: Behaviour, now: number) {
    this.spec = { ...this.spec, behaviour: to };
    const g = gestureOf(from, to);
    this.gesture = g ? { g, at: now } : null;
    this.blink.next = this.nextBlink(now);
    this.glance.at = -Infinity;
    this.glance.next = this.nextGlance(now);
    if (this.attending() !== "none" && pointer) pointerMoved = true;
  }

  /** Joins or leaves the ticker as the spec asks, and wakes it. */
  private setup(now: number) {
    const { reduced } = this.spec;
    if (reduced) {
      if (this.joined) leave(this);
      this.joined = false;
      this.pose = restPose(this.spec.behaviour, this.spec.temperament);
      this.vel = {};
      apply(this.parts, frameOf(this.pose, this.spec.rig), this.written);
      return;
    }
    if (this.blink.next === Infinity) this.blink.next = this.nextBlink(now);
    if (this.glance.next === Infinity) this.glance.next = this.nextGlance(now);
    if (!this.joined) {
      this.joined = true;
      join(this);
    }
    wake(this);
  }

  private nextBlink(now: number) {
    const b = this.spec.behaviour;
    if (!blinks(b) || !keeps(this.spec.rig.size).blink) return Infinity;
    // Thinking blinks less; each bot on its own beat.
    const every = this.spec.temperament.blinkEvery * (b === "thinking" ? 1.6 : 1);
    return now + every * (0.55 + Math.random() * 0.9) * 1000;
  }

  private nextGlance(now: number) {
    if (!glances(this.spec.behaviour) || !keeps(this.spec.rig.size).glance) return Infinity;
    return now + this.spec.temperament.glanceEvery * (0.6 + Math.random() * 0.8) * 1000;
  }

  private loopT(now: number) {
    return (now / 1000) * this.spec.temperament.tempo + this.spec.temperament.phase;
  }

  attending() {
    return this.spec.reduced ? "none" : attends(this.spec.behaviour, this.spec.look);
  }

  sense(at: { x: number; y: number } | null, box: DOMRect | null): boolean {
    const mode = this.attending();
    const was = this.pull;
    if (!at || !box || mode === "none" || !box.width) this.pull = { x: 0, y: 0, w: 0 };
    else this.pull = pullOf(at.x - (box.left + box.width / 2), at.y - (box.top + box.height / 2), this.spec.rig.size, mode);
    return this.pull.w > 0.001 || was.w > 0.001;
  }

  due() {
    if (this.spec.reduced) return Infinity;
    return Math.min(this.blink.next, this.glance.next, this.pending?.at ?? Infinity);
  }

  show(now: number) {
    // Its first appearance starts from the pose the server drew, and glides.
    if (!this.seen) {
      this.seen = true;
      return;
    }
    if (this.pending) {
      const p = this.pending;
      this.pending = null;
      this.enter(this.spec.behaviour, p.b, now);
    }
    // Whatever it did offscreen is over: no gesture to catch up on, the pose where it should be.
    this.gesture = null;
    this.pose = this.target(now);
    this.vel = {};
    apply(this.parts, frameOf(this.pose, this.spec.rig), this.written);
  }

  private target(now: number): Pose {
    const { behaviour: b, temperament: tm, rig } = this.spec;
    let p = loops(b, rig.size) ? loopPose(b, this.loopT(now), tm, rig.size) : restPose(b, tm);
    // A rare glance at rest: the eyes go, the head a little after them, then back.
    const gs = (now - this.glance.at) / 1000;
    if (gs >= 0 && gs < 1.3) {
      const w = Math.min(1, gs / 0.15) * (1 - Math.max(0, (gs - 1) / 0.3));
      const look = this.glance.dir * w;
      p = { ...p, eyeX: 0.7 * look, eyeY: -0.22 * w, turn: 0.24 * look, tilt: 4 * look, y: p.y - 0.012 * w };
    }
    // A stationary pointer from before the turn mustn't pin a working bot's gaze.
    return this.attending() === "none" ? p : attend(p, this.pull, b);
  }

  frame(now: number, dt: number): boolean {
    if (this.pending && now >= this.pending.at) {
      const p = this.pending;
      this.pending = null;
      this.enter(this.spec.behaviour, p.b, now);
    }
    if (now >= this.glance.next) {
      this.glance = { at: now, dir: Math.random() < 0.5 ? -1 : 1, next: this.nextGlance(now + 1300) };
    }
    if (now >= this.blink.next) {
      this.blink.at = now;
      // Now and then a double blink.
      this.blink.next = Math.random() < 0.15 ? now + 320 : this.nextBlink(now);
    }
    const goal = this.target(now);
    let still = true;
    const pose = { ...this.pose };
    for (const k of CHANNELS) {
      const w = RATE[k];
      const x = this.pose[k] - goal[k];
      const v = this.vel[k] ?? 0;
      // Critically damped spring, exact for a step of `dt`.
      const e = Math.exp(-w * dt);
      const nx = (x + (v + w * x) * dt) * e;
      const nv = (v - w * (v + w * x) * dt) * e;
      pose[k] = goal[k] + nx;
      this.vel[k] = nv;
      if (Math.abs(nx) > 0.0004 || Math.abs(nv) > 0.004) still = false;
    }
    this.pose = pose;
    // Gestures and blinks go on top of the springs: they're quicker than the springs follow, and
    // each starts and ends at nothing, so nothing jumps.
    let shown = pose;
    if (this.gesture) {
      const s = (now - this.gesture.at) / 1000;
      if (s > GESTURE_SECONDS[this.gesture.g]) this.gesture = null;
      else {
        const d = gesturePose(this.gesture.g, s, this.spec.temperament);
        shown = { ...pose };
        for (const k of CHANNELS) if (d[k] != null) shown[k] = pose[k] + d[k]!;
      }
    }
    const bs = (now - this.blink.at) / 1000;
    if (bs < BLINK_SECONDS) shown = { ...shown, open: shown.open * (1 - blinkAt(bs)) };
    apply(this.parts, frameOf(shown, this.spec.rig), this.written);
    const busy = loops(this.spec.behaviour, this.spec.rig.size) || !!this.gesture || bs < BLINK_SECONDS || (now - this.glance.at) / 1000 < 1.3;
    return busy || !still;
  }
}

/** The rest pose's transforms: what the server draws, and what a head starts from. */
export const restFrame = (b: Behaviour, tm: Temperament, rig: Rig): Frame => frameOf(restPose(b, tm), rig);
