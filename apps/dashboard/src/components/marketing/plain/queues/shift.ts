import { BOTS, type Bot } from "../../bots";

/** What a shop's bots have to do, in the order it comes in. */
const JOBS = ["Send receipt", "Resize photo", "Print invoice", "Charge card", "Book courier", "Check order", "Make video", "Update stock"];

export type Parcel = { id: number; job: string; /** How often a bot has had it. */ tries: number };
export type Worker = {
  readonly bot: Bot;
  home: boolean;
  parcel: Parcel | null;
  /** From the belt's end (0) to where done jobs go (1). */
  x: number;
  /** Seconds it still needs to get the parcel on its head. */
  lifts: number;
};

/** Seconds between two parcels, for a walk with one and back without, and for picking one up. */
const EVERY = 2.6;
const THERE = 4.4;
const BACK = 2.6;
const LIFT = 0.45;
/** How far apart bots stand while they wait for work. */
const APART = 0.17;
/** The belt stops bringing more by itself here. */
const ENOUGH = 7;

/**
 * A queue and who works on it: parcels in a line, each handed to one bot, gone once it's done, and
 * back at the front of the line if its bot goes home before that.
 */
export class Shift {
  waiting: Parcel[] = [];
  done = 1284;
  readonly workers: readonly Worker[] = [BOTS.juno, BOTS.bit, BOTS.rex].map((bot) => ({ bot, home: false, parcel: null, x: 0, lifts: 0 }));
  /** Done in the last frame, for whoever draws it. */
  finished: Parcel[] = [];
  private made = 0;
  private more = 0;
  private next = EVERY;

  constructor() {
    for (let i = 0; i < 6; i++) this.waiting.push(this.make());
    for (const [i, x] of [[0, 0.62], [1, 0.16]]) {
      this.workers[i].x = x;
      this.take(this.workers[i], 0);
    }
  }
  private make(): Parcel {
    const id = this.made++;
    return { id, job: JOBS[id % JOBS.length], tries: 0 };
  }
  private take(w: Worker, lifts = LIFT) {
    const parcel = this.waiting.shift();
    if (!parcel) return;
    parcel.tries++;
    w.parcel = parcel;
    w.lifts = lifts;
  }

  add(n: number) {
    this.more += n;
  }
  /** Sends a bot home, whatever it's carrying, or calls it back. */
  send(i: number, home: boolean) {
    const w = this.workers[i];
    if (w.home === home) return;
    w.home = home;
    if (home && w.parcel) this.waiting.unshift(w.parcel);
    w.parcel = null;
    w.x = Math.max(w.x, 0.4);
  }

  step(dt: number) {
    this.finished = [];
    this.next -= dt * (this.more ? 14 : 1);
    if (this.next <= 0) {
      this.next = EVERY;
      if (this.more || this.waiting.length < ENOUGH) this.waiting.push(this.make());
      this.more = Math.max(0, this.more - 1);
    }
    for (const w of this.workers) {
      if (!w.parcel) continue;
      if (w.lifts > 0) w.lifts -= dt;
      else w.x += dt / THERE;
      if (w.x < 1) continue;
      this.finished.push(w.parcel);
      this.done++;
      w.parcel = null;
    }
    this.free().forEach((w, rank) => {
      const to = rank * APART;
      w.x = w.x > to ? Math.max(to, w.x - dt / BACK) : Math.min(to, w.x + dt / BACK);
      if (rank === 0 && w.x === 0) this.take(w);
    });
  }
  /** Those with nothing to do, the first in line first. */
  private free() {
    return this.workers.filter((w) => !w.home && !w.parcel).sort((a, b) => a.x - b.x);
  }
  /** Where all of it would be in a moment, for those who don't want anything to move. */
  settle() {
    for (; this.more; this.more--) this.waiting.push(this.make());
    for (const w of this.free()) this.take(w, 0);
    this.workers.forEach((w, i) => (w.x = [0.72, 0.42, 0.12][i]));
    this.free().forEach((w, rank) => (w.x = rank * APART));
  }
}
