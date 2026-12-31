import { clamp, paint, play, smooth, still } from "../building/ticker";
import { onSchemeChange } from "../in-view";
import { BACK, DEEP, renderer, type Renderer, type V3 } from "./gl";

/**
 * The plug: how it holds, lets go, swings and goes back in. It knows nothing of keys. It says when
 * the power goes and comes (`out`, `in`) and how much of it there is (`power`, 0 to 1).
 */
export interface PlugParts {
  /** The first screen's box, which everything is placed in. */
  stage: HTMLElement;
  canvas: HTMLCanvasElement;
  /** The real button, laid over the drawn plug. */
  hit: HTMLButtonElement;
  /** The real button the small one is drawn on. */
  bell: HTMLElement;
  /** The headline, and what's written under it: no shadow falls on them. */
  words: () => (Element | null)[];
}
export interface PlugEvents {
  out: () => void;
  in: () => void;
  power: (v: number) => void;
  /** Pressed, not pulled: it holds. */
  nudge: () => void;
  /** There's no drawing to be had here: the buttons show themselves instead. */
  flat: (on: boolean) => void;
}
export interface Plug {
  /** Pulls it out, or pushes it in, on its own: the keyboard's way, and the plain button's. */
  toggle: () => void;
  bell: (down: boolean) => void;
  stop: () => void;
}
type Pair = [number, number];
/** In the socket, in a hand, coming out by itself, hanging on its cable, or on its way back in. */
type State = "in" | "held" | "leaving" | "hang" | "going";

const add = (a: V3, b: V3, k = 1): V3 => [a[0] + b[0] * k, a[1] + b[1] * k, a[2] + b[2] * k];
const sub = (a: V3, b: V3): V3 => add(a, b, -1);
const len = (a: V3) => Math.hypot(a[0], a[1], a[2]);
const unit = (a: V3): V3 => {
  const l = len(a) || 1;
  return [a[0] / l, a[1] / l, a[2] / l];
};
const mix = (a: V3, b: V3, k: number): V3 => [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k, a[2] + (b[2] - a[2]) * k];

/** How the light goes and comes: moments in ms and how much there is. One stutter, never a strobe. */
const OFF: Pair[] = [[0, 1], [70, 0.3], [150, 0.42], [330, 0]];
const ON: Pair[] = [[0, 0], [110, 0.4], [260, 0.17], [520, 0.9], [760, 1]];
/** The cable's points. */
const N = 26;
/** From the socket's middle to its edge, as it looks on the screen. */
const PLATE = 2.15;
/** By then whatever was moving is where it was going, also when the page was scrolled away meanwhile. */
const DONE = 1500;

export function startPlug({ stage, canvas, hit, bell: bellEl, words }: PlugParts, on: PlugEvents): Plug {
  const pale = window.matchMedia("(prefers-color-scheme: light)");
  let gl: Renderer = null;
  let W = 0;
  let H = 0;
  let U = 84;
  let sock: Pair = [0, 0];
  let cam: V3 = [0, 0, 1];
  let anchor: V3 = [0, 0, 0];
  let clear: [number, number, number, number] = [0, 0, 0, 0];
  let bell = { x: 0, y: 0, scale: 0, down: 0, to: 0 };
  /** The cable's length, in and out. */
  let Lin = 700;
  let Lout = 560;
  let G = 2600;

  let state = "in" as State;
  let P: V3 = [0, 0, 0];
  let V: V3 = [0, 0, 0];
  let A: V3 = [0, 0, 1];
  let Av: V3 = [0, 0, 0];
  let d = 0;
  let dv = 0;
  let tilt: Pair = [0, 0];
  let L = 700;
  let rope: V3[] = [];
  let old: V3[] = [];
  let T: V3 = [0, 0, 0];
  let Told: V3 = [0, 0, 0];
  let drag: { id: number; x0: number; y0: number; x: number; y: number; far: number; was: State; off: Pair | null } | null = null;
  let armed = false;
  let going = { t: 0, P, A };
  let tug = 0;
  let jolt = 0;
  let joltV = 0;
  let lit = 1;
  let series: { keys: Pair[]; t: number } | null = null;
  /** Untouched for this long, and whether it may still show that it can be pulled. */
  let quiet = 0;
  let shy = true;
  let due: ReturnType<typeof setTimeout> | undefined;

  const seated = (): V3 => [sock[0], sock[1], -DEEP * U];
  /** Where a point of the scene falls on the page, and how much bigger it looks there. */
  const cast = (p: V3): V3 => {
    const w = (cam[2] - p[2]) / cam[2];
    return [cam[0] + (p[0] - cam[0]) / w, cam[1] + (p[1] - cam[1]) / w, 1 / w];
  };
  /** The point `z` out of the wall under a place on the page. */
  const under = (x: number, y: number, z: number): V3 => {
    const w = (cam[2] - z) / cam[2];
    return [cam[0] + (x - cam[0]) * w, cam[1] + (y - cam[1]) * w, z];
  };

  // ── Size ──
  let ratio = 1;
  let most = 2.5;
  function layout() {
    const r = stage.getBoundingClientRect();
    W = r.width;
    H = r.height;
    if (!W || !H) return;
    const wide = W >= 860;
    U = wide ? clamp(Math.min(W / 1440, H / 900) * 88, 52, 124) : clamp(Math.min(W * 0.122, H * (H < 700 ? 0.052 : 0.058)), 38, 62);
    sock = wide ? [W / 2 + Math.min(W, 1800) * 0.185 + clamp(W - 1440, 0, 480) * 0.09, H * 0.43] : [W * (W < 600 ? 0.56 : 0.64), H * (H < 700 ? 0.5 : 0.487)];
    if (W < 600) {
      // Under the headline's four lines (plug.css), and over the strips.
      const top = 78 + Math.min(W * 0.156, H * (H < 740 ? 0.07 : 0.081)) * 3.6 + 12;
      sock[1] = Math.min(Math.max(sock[1], top + PLATE * U), H - 216 - PLATE * U);
    }
    cam = [sock[0] - U * 7.6, sock[1] - U * 6.4, U * 14.5];
    anchor = [sock[0] + U * (wide ? 2.15 : 1.55), -U * 0.4, U * 1.5];
    const edge = under(W - U * 1.75, 0, U * 1.5)[0];
    if (anchor[0] > edge) anchor[0] = edge;
    const b = bellEl.getBoundingClientRect();
    bell = { ...bell, x: b.left - r.left + b.width / 2, y: b.top - r.top + b.height / 2, scale: b.width / 2.04 };
    spare();
    G = 31 * U;
    const chord = len(sub(anchor, add(seated(), [0, 0, 1], BACK * U)));
    Lin = chord * 1.42;
    Lout = clamp(under(0, H * (wide ? 0.93 : 0.8), U * 1.62)[1] - anchor[1] - (BACK + 1.3) * U, U * 1.6, chord * 1.2);
    if (state === "in") {
      P = seated();
      A = [0, 0, 1];
      L = Lin;
    }
    lay();
    settle(260);
    ratio = Math.min(window.devicePixelRatio || 1, wide ? 2 : 2.5, most);
    gl?.resize(W, H, ratio);
    paint();
  }
  /** Keeps the shadows off the words, wherever they are now, and off the wall above them. */
  let spared: (Element | null)[] = [];
  function spare() {
    spared = words();
    const r = stage.getBoundingClientRect();
    const boxes = spared.filter((w) => w !== null).map((w) => w.getBoundingClientRect());
    if (!boxes.length) return;
    clear = [-r.width, -r.height, Math.max(...boxes.map((b) => b.right)) - r.left, Math.max(...boxes.map((b) => b.bottom)) - r.top];
    // On a phone the words are right over the socket: none of the wall above it has a shadow.
    if (W < 600) clear = [clear[0], clear[1], W * 2, Math.max(clear[3], sock[1] - PLATE * U)];
  }
  function lay() {
    const B = add(P, A, BACK * U);
    rope = Array.from({ length: N }, (_, i) => {
      const t = i / (N - 1);
      return add(mix(anchor, B, t), [0, Math.sin(t * Math.PI) * U * 2, 0]);
    });
    old = rope.map((p) => [...p]);
    T = [...P];
    Told = [...P];
  }
  const settle = (n: number) => {
    for (let i = 0; i < n; i++) step(1 / 120, 0, 0.96);
  };

  // ── The cable ──
  /** Brings two points to `rest` apart, each giving way by its weight. */
  const pull = (a: V3, b: V3, rest: number, wa: number, wb: number) => {
    const v = sub(b, a);
    const l = len(v) || 1;
    const k = (l - rest) / l / (wa + wb);
    for (const q of [0, 1, 2] as const) {
      a[q] += v[q] * k * wa;
      b[q] -= v[q] * k * wb;
    }
  };
  /** One step of the cable, and of the plug on its end when nobody holds it. */
  function step(dt: number, wind: number, keep = 0.9965) {
    const seg = L / (N - 1);
    const free = state === "hang";
    const g = G * dt * dt;
    for (let i = 1; i < N - (free ? 0 : 1); i++) {
      const p = rope[i];
      const o = old[i];
      const k = i === N - 1 ? 0.9955 : keep;
      old[i] = p;
      rope[i] = [p[0] + (p[0] - o[0]) * k + wind * dt * dt * (i < N - 1 ? 1 : 0.12), p[1] + (p[1] - o[1]) * k + g, p[2] + (p[2] - o[2]) * k];
    }
    if (free) {
      const n: V3 = [T[0] + (T[0] - Told[0]) * 0.9955, T[1] + (T[1] - Told[1]) * 0.9955 + g, T[2] + (T[2] - Told[2]) * 0.985];
      Told = T;
      T = n;
    } else rope[N - 1] = add(P, A, BACK * U);
    for (let it = 0; it < (free ? 44 : 22); it++) {
      for (let i = 0; i < N - 1; i++) pull(rope[i], rope[i + 1], seg, i ? 1 : 0, i + 1 < N - 1 ? 1 : free ? 0.05 : 0);
      // A cable doesn't fold: two points apart keep nearly their full distance.
      if (it % 2) {
        for (let i = 0; i < N - 2; i++) {
          if (len(sub(rope[i + 2], rope[i])) < seg * 1.93) pull(rope[i], rope[i + 2], seg * 1.93, i ? 0.5 : 0, i + 2 < N - 1 ? 0.5 : free ? 0.02 : 0.0001);
        }
      }
      rope[0] = [...anchor];
      if (free) pull(rope[N - 1], T, BACK * U, 0.5, 0.5);
      else {
        rope[N - 1] = add(P, A, BACK * U);
        rope[N - 2] = add(rope[N - 1], A, seg);
        rope[N - 3] = mix(rope[N - 3], add(rope[N - 1], A, seg * 2), 0.3);
      }
      // It lies on the wall, and over the socket's plate.
      for (let i = 1; i < N; i++) {
        const p = rope[i];
        const plate = Math.abs(p[0] - sock[0]) < U * 2.3 && Math.abs(p[1] - sock[1]) < U * 2.3;
        p[2] = Math.max(p[2], (plate ? 0.44 : 0.2) * U);
      }
      if (free) {
        const v = sub(rope[N - 1], anchor);
        const l = len(v);
        if (l > L) rope[N - 1] = add(anchor, v, L / l);
        for (const q of [T, rope[N - 1]]) {
          const x = q[0] - anchor[0];
          const far = Math.abs(x) - U * 1.5;
          if (far > 0) q[0] -= Math.sign(x) * far * 0.012;
          q[2] = Math.max(q[2], U * 1.62);
        }
      }
    }
    // Nothing here moves faster than this, however the hand let go.
    const fast = U * 0.3;
    const tame = (p: V3, o: V3) => {
      const v = sub(p, o);
      const l = len(v);
      return l > fast ? add(p, v, -fast / l) : o;
    };
    for (let i = 1; i < N; i++) old[i] = tame(rope[i], old[i]);
    if (free) {
      Told = tame(T, Told);
      P = [...T];
      A = unit(sub(rope[N - 1], T));
    }
  }

  // ── The light ──
  const light = (v: number) => on.power((lit = v));
  /** Plays the light to its end; without motion it's there at once. */
  function flicker(keys: Pair[]) {
    if (still()) light(keys[keys.length - 1][1]);
    else series = { keys, t: 0 };
    clearTimeout(due);
    due = setTimeout(finish, DONE);
  }
  function power(ms: number) {
    if (!series) return;
    series.t += ms;
    const { keys, t } = series;
    const i = keys.findIndex((k) => t < k[0]);
    if (i < 0) {
      series = null;
      return light(keys[keys.length - 1][1]);
    }
    const [t0, v0] = keys[i - 1];
    light(v0 + (keys[i][1] - v0) * smooth((t - t0) / (keys[i][0] - t0)));
  }
  function finish() {
    if (state === "leaving") drop();
    if (state === "going") return land();
    if (series) light(series.keys[series.keys.length - 1][1]);
    series = null;
    paint();
  }

  // ── Out and in ──
  const outward = (): V3 => unit([sock[0] - cam[0], sock[1] - cam[1], 0]);
  function snap(held: boolean) {
    P = add(seated(), [0, 0, 1], d);
    V = add([0, 0, U * 30], outward(), U * 9);
    d = 0;
    dv = 0;
    tilt = [0, 0];
    joltV = -U * 4;
    armed = false;
    state = held ? "held" : "leaving";
    going = { t: 0, P: [...P], A };
    if (!held && still()) drop();
    for (let i = 1; i < N - 1; i++) old[i] = add(old[i], [-U * 0.05 * Math.sin((i / N) * 3), U * 0.05, -U * 0.08]);
    flicker(OFF);
    on.out();
  }
  /** Out of the socket and on its own: from here the cable has it. */
  function drop() {
    state = "hang";
    if (still()) L = Lout;
    P = [P[0], P[1], U * 1.7];
    T = [...P];
    Told = add(T, [-U * 0.012, U * 0.01, 0]);
    rope[N - 1] = add(P, A, BACK * U);
    old[N - 1] = [...rope[N - 1]];
  }
  function goIn() {
    if (state !== "hang" && state !== "held") return;
    state = "going";
    going = { t: 0, P: [...P], A: [...A] };
    clearTimeout(due);
    if (still()) land();
    else due = setTimeout(finish, DONE);
  }
  function land() {
    state = "in";
    P = seated();
    A = [0, 0, 1];
    V = [0, 0, 0];
    d = 0;
    dv = U * -2;
    L = Lin;
    joltV = U * 5;
    for (let i = 1; i < N - 1; i++) old[i] = add(old[i], [U * 0.03, -U * 0.04, U * 0.09]);
    flicker(ON);
    on.in();
    if (still()) settle(260);
    paint();
  }
  function toggle() {
    shy = false;
    // Still on its way out: it goes back from where it is.
    if (state === "leaving") drop();
    if (state === "in") {
      tug = 0;
      snap(false);
      if (still()) settle(600);
    } else goIn();
    paint();
  }

  // ── The hand ──
  const need = () => clamp(U * 1.75, 74, 170);
  const inStage = (x: number, y: number): Pair => {
    const o = stage.getBoundingClientRect();
    return [x - o.left, y - o.top];
  };
  /** What keeps the plug where it was under the finger that took it. It fades as the plug follows. */
  const offset = (): Pair => {
    const u = under(...inStage(drag!.x, drag!.y), U * 3.1);
    return [P[0] - u[0], P[1] - u[1]];
  };
  const letGo = () => {
    drag = null;
    delete hit.dataset.held;
  };
  function down(e: PointerEvent) {
    if (e.button) return;
    e.preventDefault();
    hit.focus({ preventScroll: true });
    drag = { id: e.pointerId, x0: e.clientX, y0: e.clientY, x: e.clientX, y: e.clientY, far: 0, was: state, off: null };
    hit.dataset.held = "";
    shy = false;
    if (state === "hang") {
      V = [0, 0, 0];
      state = "held";
      armed = true;
      drag.off = offset();
    }
    paint();
  }
  function move(e: PointerEvent) {
    if (!drag || e.pointerId !== drag.id) return;
    drag.x = e.clientX;
    drag.y = e.clientY;
    drag.far = Math.max(drag.far, Math.hypot(drag.x - drag.x0, drag.y - drag.y0));
    paint();
  }
  function up(e: PointerEvent) {
    if (!drag || e.pointerId !== drag.id) return;
    const small = drag.far < 6;
    const { was } = drag;
    letGo();
    if (state === "in" && small) {
      tug = 1;
      on.nudge();
    }
    if (state === "held") {
      if (small && was === "hang") return goIn();
      state = "hang";
      T = [...P];
      rope[N - 1] = add(P, A, BACK * U);
      L = clamp(len(sub(rope[N - 1], anchor)), Lout, Lout * 1.6);
      V = [V[0] * 0.6, Math.max(V[1] * 0.6, -U * 5), V[2] * 0.5];
      Told = add(T, V, -1 / 120);
      old[N - 1] = add(rope[N - 1], V, -1 / 120);
      if (still()) {
        L = Lout;
        settle(600);
      }
    }
    paint();
  }

  /** In the socket: it gives a little, holds, and gives a little more just before it lets go. */
  function holds(dt: number) {
    let want = 0;
    if (drag) {
      const x = drag.x - drag.x0;
      const y = drag.y - drag.y0;
      const dir = outward();
      const force = Math.hypot(x, y) * 0.62 + Math.max(0, x * dir[0] + y * dir[1]) * 0.38;
      const k = clamp(force / need(), 0, 1);
      want = U * (0.17 * (1 - Math.exp(-k * 5)) + 0.24 * Math.pow(k, 5));
      tilt = [tilt[0] + (clamp(x / need(), -1, 1) * 0.1 - tilt[0]) * 0.25, tilt[1] + (clamp(y / need(), -1, 1) * 0.1 - tilt[1]) * 0.25];
      const p = 1 - 0.3 * Math.pow(k, 3);
      if (!series && Math.abs(p - lit) > 0.004) light(p);
      if (force >= need()) {
        snap(true);
        drag.off = offset();
        return;
      }
    } else {
      tilt = [tilt[0] * 0.86, tilt[1] * 0.86];
      if (!series && lit !== 1) light(Math.min(1, lit + dt * 4));
      quiet += dt;
      if (shy && quiet > 5 && !still()) {
        shy = false;
        tug = 1;
      }
    }
    if (tug > 0 && !still()) {
      tug = Math.max(0, tug - dt / 1.1);
      want += U * 0.13 * Math.max(0, Math.sin((1 - tug) * Math.PI * 4)) * tug;
      tilt[0] += Math.sin((1 - tug) * 26) * 0.004 * tug;
    }
    dv += ((want - d) * 420 - dv * 30) * dt;
    d = still() ? want : Math.max(-U * 0.02, d + dv * dt);
    P = add(seated(), [0, 0, 1], d);
    A = unit([tilt[0], tilt[1], 1]);
  }
  /** In the hand: it follows, and the socket draws it in when it's near. */
  function follows(dt: number) {
    if (!drag) return;
    const z = U * 1.62;
    const fade = still() ? 1 : 1 - 5 * dt;
    if (drag.off) drag.off = [drag.off[0] * fade, drag.off[1] * fade];
    const at = under(...inStage(drag.x, drag.y), U * 3.1);
    let to: V3 = [at[0] + (drag.off?.[0] ?? 0), at[1] + (drag.off?.[1] ?? 0), z];
    const v = sub(to, anchor);
    const l = len(v);
    const reach = Lout * 1.2 + U * 2;
    if (l > reach) to = [anchor[0] + (v[0] * reach) / l, anchor[1] + (v[1] * reach) / l, z];
    const far = Math.hypot(to[0] - sock[0], to[1] - sock[1]) / U;
    if (far > 2.1) armed = true;
    if (armed && far < 1.7) {
      const k = smooth((1.7 - far) / 1.1);
      to[0] += (sock[0] - to[0]) * k;
      to[1] += (sock[1] - to[1]) * k;
    }
    if (armed && far < 0.95) {
      letGo();
      return goIn();
    }
    if (still()) {
      P = to;
      A = [0, 0, 1];
      L = Lout * 1.2;
      return settle(40);
    }
    V = add(add(V, sub(to, P), 260 * dt), V, -27 * dt);
    P = add(P, V, dt);
    P[2] = Math.max(P[2], z * 0.8);
    const away = clamp((far - 1.4) / 5, 0, 1);
    const want = unit([(-V[0] / U) * 0.02, -0.75 * away - (V[1] / U) * 0.012, 1]);
    Av = add(add(Av, sub(want, A), 130 * dt), Av, -15 * dt);
    A = unit(add(A, Av, dt));
    L += (Math.max(Lout * 1.2, len(sub(add(P, A, BACK * U), anchor)) * 1.05) - L) * Math.min(1, dt * 5);
  }
  function live(now: number, dt: number) {
    if (state === "in") holds(dt);
    else if (state === "held") follows(dt);
    else if (state === "leaving") {
      going.t += dt;
      const k = clamp(going.t / 0.3, 0, 1);
      P = mix(going.P, [sock[0] + U * 0.35, sock[1] - U * 0.1, U * 1.75], 1 - Math.pow(1 - k, 3));
      A = unit([0, -0.55 * smooth(k), 1]);
      if (k >= 1) drop();
    } else if (state === "going") {
      going.t += dt;
      const across = 0.42;
      const front: V3 = [sock[0], sock[1], U * 1.62];
      if (going.t < across) {
        const t = going.t / across;
        const k = smooth(t);
        P = add(mix(going.P, front, k), [0, 0, Math.sin(k * Math.PI) * U * 0.5]);
        A = unit(mix(going.A, [0, 0, 1], smooth(t * 1.25)));
      } else {
        const q = clamp((going.t - across) / 0.17, 0, 1);
        A = [0, 0, 1];
        P = mix(front, seated(), q < 0.45 ? q * 0.9 : 0.405 + Math.pow((q - 0.45) / 0.55, 2) * 0.595);
        if (q >= 1) land();
      }
      L += (Lin - L) * Math.min(1, dt * 7);
    } else L += (Lout - L) * Math.min(1, dt * 2.6);
    if (still()) return;
    const wind = Math.sin(now / 1700) * U * 0.55 + Math.sin(now / 630) * U * 0.2;
    step(dt / 2, wind);
    step(dt / 2, wind);
  }

  // ── The picture ──
  function draw() {
    if (!gl) return;
    const X = unit(add([1, 0, 0], A, -A[0]));
    const turn = [...X, A[1] * X[2] - A[2] * X[1], A[2] * X[0] - A[0] * X[2], A[0] * X[1] - A[1] * X[0], ...A];
    gl.cable(rope, U * 0.165);
    const s: V3 = [sock[0] + jolt * 0.06, sock[1] + jolt * 0.05, 0];
    gl.draw({
      cam,
      unit: U,
      power: lit,
      room: pale.matches ? "light" : "dark",
      clear,
      things: [
        { mesh: "plate", material: "plate", at: s, scale: U },
        { mesh: "holes", material: "holes", at: s, scale: U },
        { mesh: "clips", material: "metal", at: s, scale: U },
        { mesh: "pins", material: "metal", turn, at: P, scale: U },
        { mesh: "body", material: "plug", turn, at: P, scale: U },
        { mesh: "cable", material: "cable", at: [0, 0, 0], scale: 1 },
        { mesh: "bell", material: "bell", at: [bell.x, bell.y, 0], scale: bell.scale },
        { mesh: "cap", material: "cap", at: [bell.x, bell.y, -bell.down * bell.scale * 0.27], scale: bell.scale },
      ],
    });
  }
  /** Lays the real button over the drawn plug, so a finger, a mouse and the keyboard find it. */
  function place() {
    let [x0, y0, x1, y1] = [1e9, 1e9, -1e9, -1e9];
    for (const [z, r] of [[state === "in" ? 0.9 : -0.9, 0.9], [1.25, 1.45], [2.9, 1]]) {
      const [x, y, s] = cast(add(P, A, z * U));
      const q = r * U * s;
      x0 = Math.min(x0, x - q);
      y0 = Math.min(y0, y - q);
      x1 = Math.max(x1, x + q);
      y1 = Math.max(y1, y + q);
    }
    // Its focus ring stays on the screen.
    x0 = clamp(x0, 8, W - 60);
    x1 = clamp(x1, x0 + 44, W - 8);
    y0 = Math.max(y0, 8);
    y1 = clamp(y1, y0 + 44, H - 8);
    Object.assign(hit.style, { transform: `translate(${x0.toFixed(1)}px,${y0.toFixed(1)}px)`, width: `${(x1 - x0).toFixed(1)}px`, height: `${(y1 - y0).toFixed(1)}px` });
  }
  /** A machine that can't keep up gets fewer pixels, not fewer frames. */
  let late = 0;
  let count = 0;
  function pace(dt: number) {
    if (dt >= 0.05 || still()) return;
    count++;
    if (dt > 0.021) late++;
    if (count < 90) return;
    if (late > 40 && ratio > 1) {
      ratio = most = Math.max(1, ratio - 0.5);
      gl?.resize(W, H, ratio);
    }
    count = late = 0;
  }

  const build = () => {
    try {
      gl = renderer(canvas);
    } catch (e) {
      console.warn(e);
      gl = null;
    }
    on.flat(!gl);
  };
  build();
  // There's a cable even while the page has no size.
  lay();
  layout();
  const off = new AbortController();
  const { signal } = off;
  const sized = new ResizeObserver(layout);
  sized.observe(stage);
  sized.observe(bellEl);
  void document.fonts?.ready.then(() => !signal.aborted && layout());
  hit.addEventListener("pointerdown", down, { signal });
  window.addEventListener("pointermove", move, { signal });
  window.addEventListener("pointerup", up, { signal });
  window.addEventListener("pointercancel", up, { signal });
  // A click with no pointer behind it: the keyboard, or a screen reader.
  hit.addEventListener("click", (e) => e.detail === 0 && toggle(), { signal });
  canvas.addEventListener("webglcontextlost", (e) => {
    e.preventDefault();
    gl = null;
    on.flat(true);
  }, { signal });
  canvas.addEventListener("webglcontextrestored", () => {
    build();
    layout();
  }, { signal });

  const themed = onSchemeChange(paint);
  const stop = play(stage, (now, dt) => {
    const s = Math.min(dt, 0.034);
    if (words().some((w, i) => w !== spared[i])) spare();
    power(dt * 1000);
    live(now, s);
    if (still()) {
      jolt = 0;
      bell.down = bell.to;
    } else {
      joltV += (-jolt * 900 - joltV * 26) * s;
      jolt += joltV * s;
      bell.down += (bell.to - bell.down) * Math.min(1, s * 30);
    }
    draw();
    place();
    pace(dt);
  });

  return {
    toggle,
    bell: (v) => {
      bell.to = v ? 1 : 0;
      paint();
    },
    stop: () => {
      stop();
      themed();
      clearTimeout(due);
      off.abort();
      sized.disconnect();
      gl?.free();
      gl = null;
    },
  };
}
