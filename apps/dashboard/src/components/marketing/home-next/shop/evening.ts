import { APP_HOUR } from "@/lib/marketing";
import { EACH } from "../../plain/apps/visits";

/**
 * An evening at an example lamp shop, two minutes of it a second. What it does is how roll
 * apps work (docs/apps/README.md, "The runtime"): one more copy for every 50 people at once, one fewer
 * after a minute they weren't needed, a stop ten minutes after the last visitor, and about 25 seconds to
 * wake. What people buy, look for and what the bots write is made up.
 */

/** Minutes of the shop's evening that go by in a second. */
export const PACE = 2;
/** Minutes between two points of the graphs, and how many minutes they show. */
export const STEP = 0.25;
export const WINDOW = 90;
export const POINTS = WINDOW / STEP;

export const FULL = 300;
/** More than an app gets unless it's told otherwise (3, `max_instances`): this shop's owner said six. */
export const MOST = FULL / EACH;
const steps = (minutes: number) => Math.round(minutes / STEP);
const SLEEPS_AFTER = steps(10);
const FEWER_AFTER = steps(1);
const WAKES_IN = steps(0.5);

export const LAMPS = 200;
const DELIVERY_IN = steps(4);

/** What people look for, how often, and how they spell it. */
export const LOOKED_FOR: readonly { name: string; share: number; typed: readonly string[] }[] = [
  { name: "Desk lamp", share: 0.4, typed: ["dask lmap", "deks lamp", "desk lmp"] },
  { name: "Red lamp", share: 0.27, typed: ["red lapm", "rde lamp", "redd lamp"] },
  { name: "Floor lamp", share: 0.2, typed: ["flor lamp", "floor lmap", "flooor lamp"] },
  { name: "Night light", share: 0.13, typed: ["nihgt light", "night ligth", "nite light"] },
];

/** How many people there are by themselves: a rush, a lull, a bigger rush, and then nobody. It starts over. */
const RUSH: readonly (readonly [until: number, people: number])[] = [[7, 90], [17, 235], [24, 150], [37, 290], [45, 110], [80, 0]];
const ROUND = RUSH[RUSH.length - 1][0];
/** Where in it somebody first sees the shop: filling up again, with the rush and the quiet before still in the picture. */
const SEEN_AT = ROUND * 2 + 22;
const CLOSES = 21 * 60 + 5;

export type Point = {
  people: number;
  copies: number;
  /** Jobs waiting to be done in the back. */
  waiting: number;
  /** Changes each bot has put live today. */
  live: readonly number[];
  /** Searches since the last point, by what they were for. */
  found: readonly number[];
};

const sum = (of: readonly number[]) => of.reduce((a, b) => a + b, 0);

export class Evening {
  points: Point[] = [];
  /** Minutes since midnight. */
  clock = CLOSES;
  /** How far on the way to the next point it is, from 0 to 1. */
  part = 0;
  /** How many people somebody lets in, or null while they come and go by themselves. */
  wanted: number | null = null;
  /** Somebody held it. */
  paused = false;
  lamps = LAMPS;
  /** What was typed last, and which of `LOOKED_FOR` it found. */
  typed: { text: string; is: number } | null = null;
  /** Searches in the last hour, by what they were for. */
  searches: number[] = LOOKED_FOR.map(() => 0);
  /** What the copies in the picture cost together. */
  cost = 0;

  private at = 0;
  private coming = 0;
  private people = 0;
  private copies = 0;
  private short = 0;
  private spare = 0;
  private empty = 0;
  private toSell = 0;
  private toFind = 0;
  private delivery = 0;
  private waiting = 0;
  private live = [11, 6, 1];
  private next = [6, 13, 19];
  private seed = 7;
  private lastTyped = 0;
  readonly heard = new Set<() => void>();

  constructor() {
    this.replay();
  }

  /** The same every time, on the server too. */
  private random() {
    this.seed = (this.seed * 16807) % 2147483647;
    return this.seed / 2147483647;
  }

  /** The evening until now, all at once. */
  private replay() {
    this.clock = CLOSES - SEEN_AT;
    for (let i = steps(SEEN_AT); i > 0; i--) this.step();
  }

  /** For reduced motion: the same evening, and then this many people for long enough to see what it does. */
  settle(people: number) {
    const { heard: _, ...again } = new Evening();
    Object.assign(this, again, { wanted: people });
    for (let i = steps(26); i > 0; i--) this.step();
    this.tell();
  }

  /** Lets `seconds` go by. */
  go(seconds: number) {
    this.part += (seconds * PACE) / STEP;
    if (this.part < 1) return;
    for (; this.part >= 1; this.part--) this.step();
    this.tell();
  }

  hear(what: () => void) {
    this.heard.add(what);
    return () => void this.heard.delete(what);
  }
  tell() {
    for (const h of this.heard) h();
  }

  get now() {
    return this.points[this.points.length - 1];
  }
  /** Where the slider stands. */
  get let() {
    return this.wanted ?? this.now.people;
  }

  private step() {
    const t = (this.at += STEP);
    this.clock = (this.clock + STEP) % (24 * 60);

    const want = this.wanted ?? RUSH.find(([until]) => t % ROUND < until)![1];
    const swing = 1 + 0.05 * Math.sin(t / 1.7) + 0.035 * Math.sin(t / 0.63 + 2);
    this.coming += (want - this.coming) * (1 - Math.exp(-STEP / 1.2));
    this.people += (Math.min(FULL, this.coming * swing) - this.people) * (1 - Math.exp(-STEP / 1.2));
    if (want === 0) this.people = Math.max(0, this.people - 1);
    const people = Math.round(this.people);

    this.scale(people);
    const orders = this.sell(people);
    const found = this.look(people);
    this.waiting = Math.max(0, this.waiting + orders * 2 - (1.1 + this.waiting * 0.035) * STEP);

    this.next = this.next.map((minutes, bot) => {
      // They stay in a row, so their heads never cover each other.
      if (minutes > 0 || (bot && this.live[bot - 1] - this.live[bot] < 6) || this.live[bot] - (this.live[bot + 1] ?? Infinity) > 6) return minutes - STEP;
      this.live = this.live.map((n, i) => (i === bot ? n + 1 : n));
      return 13 + this.random() * 9;
    });

    this.points.push({ people, copies: this.copies, waiting: Math.ceil(this.waiting), live: this.live, found });
    // One more on either end, for what's coming in and going out of the picture.
    if (this.points.length > POINTS + 2) this.points.shift();
    const hour = this.points.slice(-steps(60));
    this.searches = LOOKED_FOR.map((_, i) => hour.reduce((n, p) => n + p.found[i], 0));
    this.cost = (sum(this.points.slice(-POINTS).map((p) => p.copies)) * STEP * APP_HOUR) / 60;
  }

  private scale(people: number) {
    const need = Math.min(MOST, Math.ceil(people / EACH));
    this.empty = people ? 0 : this.empty + 1;
    this.short = need > this.copies ? this.short + 1 : 0;
    this.spare = Math.max(1, need) < this.copies ? this.spare + 1 : 0;
    if (this.short >= WAKES_IN) this.copies = need;
    if (this.spare >= FEWER_AFTER) {
      this.copies--;
      this.spare = 0;
    }
    if (this.empty >= SLEEPS_AFTER) this.copies = 0;
  }

  private sell(people: number) {
    if (this.lamps === 0) {
      if (--this.delivery <= 0) this.lamps = LAMPS;
      return 0;
    }
    this.toSell += people * 0.0052 * STEP * (0.6 + this.random() * 0.8);
    const orders = Math.min(Math.floor(this.toSell), this.lamps);
    this.toSell -= Math.floor(this.toSell);
    this.lamps -= orders;
    if (this.lamps === 0) this.delivery = DELIVERY_IN;
    return orders;
  }

  private look(people: number) {
    this.toFind += people * 0.036 * STEP;
    const found = LOOKED_FOR.map(() => 0);
    for (; this.toFind >= 1; this.toFind--) {
      let r = this.random();
      const is = Math.max(0, LOOKED_FOR.findIndex(({ share }) => (r -= share) < 0));
      found[is]++;
      // Long enough to be read.
      if (this.at - this.lastTyped < 4.2) continue;
      this.lastTyped = this.at;
      const { typed } = LOOKED_FOR[is];
      this.typed = { text: typed[Math.floor(this.random() * typed.length * 0.999)], is };
    }
    if (!people && this.at - this.lastTyped > 5) this.typed = null;
    return found;
  }
}

export const time = (minutes: number) => `${String(Math.floor(minutes / 60) % 24).padStart(2, "0")}:${String(Math.floor(minutes) % 60).padStart(2, "0")}`;
