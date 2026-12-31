/** How long a plan that ran out rests here before its limit resets, in seconds. The real one is hours. */
const REST = 9;
/** What's left of a plan that somebody works off it in a second. */
const PACE = 0.2;
/** How long the bots take to get to the next one. */
const HOP = 0.75;

export type State = "used" | "ready" | "resting" | "paused";
export interface Plan {
  /** What's left of it, from 1 to 0. */
  left: number;
  /** Paid by use, so it never runs out. */
  endless: boolean;
  /** Seconds until its limit resets. */
  rest: number;
  /** It ran out, and isn't full again yet. */
  filling: boolean;
  paused: boolean;
}

/**
 * Plans in the order their owner put them, and work that goes to the first that has something left.
 * It stays on that one until it runs out or is paused, as the gateway keeps a session where it began.
 */
export class Supply {
  readonly plans: Plan[];
  /** The plan at work, or -1 with none to go to. */
  at = 0;
  work = 0;
  private hop = 0;

  constructor(left: readonly number[]) {
    this.plans = left.map((l) => ({ left: l, endless: l === Infinity, rest: 0, filling: false, paused: false }));
    this.at = this.next();
  }
  give(work: number) {
    this.work = Math.min(this.work + work, 1.5);
  }
  pause(i: number) {
    this.plans[i].paused = !this.plans[i].paused;
    this.move();
  }
  state(i: number): State {
    const p = this.plans[i];
    return p.paused ? "paused" : p.filling ? "resting" : i === this.at ? "used" : "ready";
  }
  step(dt: number) {
    for (const p of this.plans) {
      if (p.rest > 0) p.rest = Math.max(0, p.rest - dt);
      else if (p.filling) {
        p.left = Math.min(1, p.left + dt * 0.8);
        p.filling = p.left < 1;
      }
    }
    if (this.at < 0) this.move();
    this.hop = Math.max(0, this.hop - dt);
    const p = this.plans[this.at];
    if (!p || this.hop || this.work <= 0) return;
    const used = Math.min(PACE * dt, this.work, p.left);
    this.work = Math.max(0, this.work - used);
    if (p.endless) return;
    p.left -= used;
    if (p.left > 0.0005) return;
    p.left = 0;
    p.rest = REST;
    p.filling = true;
    this.move();
  }
  private next() {
    return this.plans.findIndex((p) => !p.paused && !p.filling);
  }
  private move() {
    const now = this.plans[this.at];
    if (now && !now.paused && !now.filling) return;
    const to = this.next();
    if (to !== this.at) this.hop = HOP;
    this.at = to;
  }
}
