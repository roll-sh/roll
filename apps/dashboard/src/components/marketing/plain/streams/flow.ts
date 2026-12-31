import { clamp } from "../../building/ticker";
import { BOTS, type Bot } from "../../bots";

/** What goes on in a shop, in the order it does, over and over. */
const HAPPENS = ["Socks sold", "Mia signed up", "Card paid", "Parcel sent", "Five stars", "Hat sold", "Refund asked", "Card paid", "Leo signed up", "Mug sold", "Parcel sent", "Basket left", "Scarf sold", "Card paid", "Price changed", "Parcel lost", "Ana signed up", "Two stars"];
export const happened = (i: number) => HAPPENS[((i % HAPPENS.length) + HAPPENS.length) % HAPPENS.length];
export const SOLD = "Socks sold";

/** Events a second, and how many are in the river when it starts. */
const RATE = 0.5;
export const START = 4000;

/** A bot that reads along: what for, how close behind the newest event it stays, and how many it reads in a second. */
export type Job = { bot: Bot; does: string; keeps: number; reads: number; from: number };
export const JOBS: readonly Job[] = [
  { bot: BOTS.clam, does: "is new, and began with the oldest", keeps: 6.1, reads: 1.3, from: START - 21 },
  { bot: BOTS.zed, does: "adds up the sales", keeps: 3.7, reads: 4, from: -Infinity },
  { bot: BOTS.otto, does: "sends the receipts", keeps: 1.3, reads: 5, from: -Infinity },
];

/**
 * A stream and who reads it: events that only ever get more, and for every reader the place it has
 * got to. Reading takes nothing out, and a reader that stops stays where it is while they go on.
 */
export class Flow {
  /** The newest event, and how far the next one is on its way. */
  head = START;
  readonly at = JOBS.map((j) => Math.max(j.from, START - j.keeps));
  readonly stopped = JOBS.map(() => false);
  /** Events somebody here made happen. */
  readonly made = new Set<number>();
  private extra = 0;

  /** One more, on top of those that come by themselves. */
  happen() {
    this.made.add(Math.floor(this.head + this.extra) + 1);
    this.extra++;
  }
  step(dt: number) {
    const more = Math.min(this.extra, dt * 2.6);
    this.extra -= more;
    this.head += dt * RATE + more;
    JOBS.forEach(({ keeps, reads }, i) => {
      const to = this.head - keeps;
      if (!this.stopped[i]) this.at[i] = Math.max(this.at[i], Math.min(to, this.at[i] + dt * reads * clamp((to - this.at[i]) * 1.5, 0.12, 1)));
    });
  }
  /** Straight to where it would be in a while, for those who don't want anything to move. */
  skip() {
    this.head = Math.floor(this.head + this.extra) + 0.6;
    this.extra = 0;
    JOBS.forEach(({ keeps }, i) => {
      if (!this.stopped[i]) this.at[i] = this.head - keeps;
    });
  }
  behind(i: number) {
    return Math.max(0, Math.floor(this.head - JOBS[i].keeps - this.at[i] + 0.25));
  }
  /** Whether reader `i` has read `event`. */
  read(i: number, event: number) {
    return event >= JOBS[i].from && event <= this.at[i] + 0.35;
  }
}
