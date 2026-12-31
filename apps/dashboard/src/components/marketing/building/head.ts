import { botFace, type BotFace } from "@/lib/bot-face";
import { hexPath } from "@/lib/bot-hex";
import {
  attend, attends, BLINK_SECONDS, blinkAt, blinks, CHANNELS, GESTURE_SECONDS, gestureOf, gesturePose, glances, loopPose, loops, pullOf, restPose, rigOf, temperament,
  type Behaviour, type Gesture, type Pose, type Pull, type Rig, type Temperament,
} from "@/lib/bot-motion";
import type { BotColor } from "@/lib/bot-color";
import { fillOf, inkOf } from "./palette";
import { clamp, still } from "./ticker";

/** How fast each part of a pose gets where it's going. */
const RATE: Record<(typeof CHANNELS)[number], number> = { tilt: 13, x: 14, y: 14, lean: 13, turn: 13, pitch: 13, eyeX: 24, eyeY: 24, open: 26 };

const NO_PULL: Pull = { x: 0, y: 0, w: 0 };

/**
 * A bot's head on a canvas: the dashboard's own faces and poses (lib/bot-face.ts, lib/bot-motion.ts),
 * drawn here instead of in a `BotAvatar`, since the building has some eighty of them at once.
 */
export class Head {
  /** What the pose is after this frame's gesture and blink. */
  shown: Pose;
  /** Follows the pointer across the whole page. */
  look = false;
  /** Looks there whatever the pointer does. */
  gaze: { x: number; y: number } | null = null;
  private pose: Pose;
  private vel: Pose = { tilt: 0, x: 0, y: 0, lean: 0, turn: 0, pitch: 0, eyeX: 0, eyeY: 0, open: 0 };
  private pull = NO_PULL;
  private gesture: { is: Gesture; at: number; keepEyes: boolean } | null = null;
  private blink: { at: number; next: number };
  private glance: { at: number; dir: number; next: number };
  private readonly face: BotFace;
  private readonly tm: Temperament;
  private readonly rig: Rig;
  private readonly shell: Path2D | null;
  private readonly body: Path2D | null;

  constructor(seed: string, readonly color: BotColor, public doing: Behaviour) {
    const id = `bot:${seed}`;
    this.face = botFace(id, 100);
    this.tm = temperament(id);
    this.rig = rigOf(this.face, 100);
    this.pose = this.shown = restPose(doing, this.tm);
    const now = performance.now();
    this.blink = { at: -1e9, next: now + 1000 + Math.random() * 4000 };
    this.glance = { at: -1e9, dir: 1, next: now + 3000 + Math.random() * 7000 };
    // jsdom has no Path2D, and draws nothing anyway.
    const paths = typeof Path2D !== "undefined";
    this.shell = paths ? new Path2D(hexPath(100, this.face.design.profile)) : null;
    this.body = paths && this.face.design.body ? new Path2D(this.face.design.body) : null;
  }

  set(doing: Behaviour) {
    if (doing === this.doing) return;
    const is = gestureOf(this.doing, doing);
    if (is) this.gesture = { is, at: performance.now(), keepEyes: false };
    this.doing = doing;
  }
  nod() {
    this.gesture = { is: "nod", at: performance.now(), keepEyes: false };
  }
  shake() {
    this.gesture = { is: "shake", at: performance.now(), keepEyes: true };
  }

  /** Where the pointer is from the middle of the head, or nowhere. */
  sense(dx: number | null, dy = 0, size = 0) {
    const mode = dx === null ? "none" : this.look ? "page" : attends(this.doing, false);
    this.pull = dx === null || mode === "none" ? NO_PULL : pullOf(dx, dy, size, mode);
  }

  step(now: number, dt: number) {
    const { doing, tm } = this;
    if (still()) {
      this.pose = this.shown = restPose(doing, tm);
      return;
    }
    if (now > this.blink.next) this.blink = { at: now, next: blinks(doing) ? now + tm.blinkEvery * (0.55 + Math.random() * 0.9) * 1000 : now + 2000 };
    if (now > this.glance.next) this.glance = { at: glances(doing) ? now : -1e9, dir: Math.random() < 0.5 ? -1 : 1, next: now + tm.glanceEvery * (0.6 + Math.random() * 0.8) * 1000 };
    let goal = loops(doing, 100) ? loopPose(doing, (now / 1000) * tm.tempo + tm.phase, tm, 100) : restPose(doing, tm);
    const since = (now - this.glance.at) / 1000;
    if (since >= 0 && since < 1.3) {
      const w = Math.min(1, since / 0.15) * (1 - Math.max(0, (since - 1) / 0.3));
      const l = this.glance.dir * w;
      goal = { ...goal, eyeX: 0.7 * l, eyeY: -0.22 * w, turn: 0.24 * l, tilt: 4 * l };
    }
    const pull = this.gaze ? { ...this.gaze, w: 1 } : this.pull;
    if (pull.w) goal = attend(goal, pull, doing);
    const pose = { ...this.pose };
    for (const k of CHANNELS) {
      const w = RATE[k];
      const x = pose[k] - goal[k];
      const v = this.vel[k];
      const e = Math.exp(-w * dt);
      pose[k] = goal[k] + (x + (v + w * x) * dt) * e;
      this.vel[k] = (v - w * (v + w * x) * dt) * e;
    }
    this.pose = pose;
    const p = { ...pose };
    if (this.gesture) {
      const s = (now - this.gesture.at) / 1000;
      if (s > GESTURE_SECONDS[this.gesture.is]) this.gesture = null;
      else {
        const d = gesturePose(this.gesture.is, s, tm);
        for (const k of CHANNELS) if (!(this.gesture.keepEyes && k === "open")) p[k] += d[k] ?? 0;
      }
    }
    const shut = (now - this.blink.at) / 1000;
    if (shut < BLINK_SECONDS && blinks(doing)) p.open *= 1 - blinkAt(shut);
    this.shown = p;
  }

  /** Draws it `size` wide around (x, y), with `frameOf`'s transforms (lib/bot-motion.ts). */
  draw(c: CanvasRenderingContext2D, x: number, y: number, size: number, alpha = 1) {
    if (!this.shell) return;
    const { shown: p, rig } = this;
    const m = Math.min(size, 96) / size;
    const amp = size < 32 ? 1.8 : size < 90 ? 1.2 : 1;
    const famp = amp * rig.faceScale;
    const open = clamp(p.open, 0, 1);
    const sy = Math.max(rig.shutY, open);
    const sx = 1 + (rig.shutX - 1) * (1 - open);
    const shellTilt = clamp(p.tilt * 0.7, -5, 5) * m;
    const lean = 1 + clamp(p.lean, -0.025, 0.025) * m;
    const travel = 100 * rig.gaze;
    const rad = Math.PI / 180;
    c.save();
    c.globalAlpha *= alpha;
    c.translate(x - size / 2, y - size / 2);
    c.scale(size / 100, size / 100);
    c.translate(p.x * amp * 100 * m, p.y * amp * 100 * m);
    c.translate(50, 50);
    c.rotate(shellTilt * rad);
    c.translate(0, 32);
    c.scale(lean, lean);
    c.translate(-50, -82);
    c.save();
    c.translate(p.turn * 1.4 * m + 50, p.pitch * m + 50);
    c.scale(1 - Math.abs(p.turn) * 0.035, 1 - Math.abs(p.pitch) * 0.025);
    c.translate(-50, -50);
    c.fillStyle = fillOf(this.color);
    if (this.body) c.fill(this.body);
    c.fill(this.shell);
    c.restore();
    c.translate(p.turn * 5 * famp, p.pitch * 4 * famp);
    c.translate(50, 100 * rig.pivotY);
    c.rotate((p.tilt - shellTilt) * rad);
    c.translate(-50, -100 * rig.pivotY);
    c.translate((p.eyeX * 0.048 * amp + p.turn * 0.016) * travel, (p.eyeY * 0.035 * amp + p.pitch * 0.012) * travel);
    c.fillStyle = inkOf(this.color);
    for (const e of this.face.eyes) {
      const w = e.w * 100 * sx;
      const h = e.h * 100 * sy;
      c.beginPath();
      c.roundRect((e.x + e.w / 2) * 100 - w / 2, (e.y + e.h / 2) * 100 - h / 2, w, h, Math.min(w, h) / 2);
      c.fill();
    }
    c.restore();
  }
}
