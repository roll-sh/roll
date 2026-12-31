import { clamp, fit, lerp, paint, play, pointer, smooth, still } from "../building/ticker";
import { Block, fallen } from "./block";
import { Body, World } from "./bodies";
import { CHANGES } from "./changes";
import { Clock } from "./clock";
import { tones, tune } from "./colors";
import { layOut, type Layout, type Slot } from "./layout";
import { Pusher } from "./pusher";

/** Who lands the changes: the queue, the visitor, or nobody, while the visitor pulls main apart. */
export type Mode = "queue" | "hand" | "loose";

const GRAVITY = 2400;
const STEP = 1 / 120;
/** The layers of main that show, the newest on top. */
const LAYER = 9;
/** Seconds a change that landed has its bot's colour. */
const GLOW = 2.2;
const names = (bots: Pusher[]) => bots.map((b) => b.name).join(", ").replace(/, ([^,]*)$/, " and $1");
const between = (a: number, b: number) => a + Math.random() * (b - a);
const back = (t: number) => (t < 0.5 ? 4 * t ** 3 : 1 - (2 - 2 * t) ** 3 / 2);

interface Layer {
  /** Which grey, and how wide. */
  parts: { grey: number; w: number }[];
}
interface Scan {
  from: number;
  to: number;
  blocks: Block[];
  seconds: number;
  t: number;
  done: () => void;
}
/** The visitor's go at it. */
interface Hand {
  dropped: number;
  landed: number;
  breaks: number;
  seconds: number;
  /** Seconds until a bot throws one in unasked. */
  lob: number;
  over: boolean;
}

/**
 * The first screen: the headline is main, and bots throw their changes on it. The queue tests them
 * in batches and only lands what passes; the visitor can try it without one, and whatever they drop
 * lands, broken or not. React shows what it says (`said`, `mode`, `red`) when `changed` is called.
 */
export class Stack {
  mode: Mode = "queue";
  said = "These agents send pull requests all day.";
  /** Main is broken. */
  red = false;
  over = false;
  private l: Layout | null = null;
  private c: CanvasRenderingContext2D | null = null;
  private readonly world = new World();
  private readonly clock = new Clock();
  private readonly ground = new Body(10, 10);
  private readonly walls = [new Body(10, 10), new Body(10, 10)];
  private bots: Pusher[] = [];
  private blocks: Block[] = [];
  /** Changes sinking into main. */
  private sinking: { block: Block; wait: number }[] = [];
  private layers: Layer[] = [];
  private rise = 0;
  private free: Slot[] = [];
  /** Counts up whenever somebody else takes over: what was waiting before then stops. */
  private run = 0;
  private turn = 0;
  private next = 0;
  private count = 0;
  private scan: Scan | null = null;
  /** The queue's line: how much it shows, and how far it has opened to let changes through. */
  private line = { on: 0, goal: 0, gap: 0, open: false };
  private hand: Hand | null = null;
  private quiet = 0;
  /** The change the visitor steers. */
  private steered: { block: Block; fast: boolean } | null = null;
  private steer: number | null = null;
  private readonly keys = new Set<string>();
  private grabbed: { block: Block; lx: number; ly: number; x: number; y: number } | null = null;
  private press: { x: number; y: number; from: number; moved: boolean } | null = null;
  private left = 0;
  private readonly stops: (() => void)[] = [];

  constructor(
    private readonly el: { screen: HTMLElement; ground: HTMLElement; canvas: HTMLCanvasElement },
    private readonly changed: () => void,
  ) {
    for (const b of [this.ground, ...this.walls]) b.fix();
  }

  start() {
    this.stops.push(tune(this.el.screen, paint));
    this.layers = [0, 1, 2, 3, 4].map((r) => ({ parts: [0, 1, 2].map((i) => ({ grey: (r + i * 2) % 3, w: between(0.6, 1.5) })) }));
    this.measure();
    if (!still()) this.arrive();
    this.stops.push(play(this.el.screen, (now, dt) => this.frame(now, dt)));
    const ro = new ResizeObserver(() => this.measure());
    ro.observe(this.el.screen);
    ro.observe(this.el.ground);
    this.stops.push(() => ro.disconnect());
  }
  stop() {
    this.run++;
    this.clock.clear();
    for (const stop of this.stops) stop();
  }

  private say(text: string) {
    if (this.said === text) return;
    this.said = text;
    this.changed();
  }

  // ── where everything is ──

  private measure() {
    const { screen, ground, canvas } = this.el;
    const w = screen.clientWidth;
    const h = screen.clientHeight - ground.offsetHeight + 2;
    // A phone's address bar coming and going moves a few pixels; that's no new screen.
    if (!w || (this.l && this.l.w === w && Math.abs(this.l.h - h) < 90)) return;
    this.c = fit(canvas, w, h);
    if (!this.c) return;
    canvas.style.width = `${w}px`;
    canvas.style.height = `${h}px`;
    const first = !this.l;
    const l = (this.l = layOut(this.c, w, h, h - LAYER * 5));
    this.bots = l.bots.map((seat) => Object.assign(this.bots.find((b) => b.id === seat.id) ?? new Pusher(seat.id), seat));
    this.ground.resize(w * 4, 600);
    Object.assign(this.ground, { x: w / 2, y: l.floor + 300 });
    this.walls.forEach((wall, i) => {
      wall.resize(400, 6000);
      Object.assign(wall, { x: i ? w + 190 : -190, y: l.floor - 2000 });
    });
    this.blocks = l.words.map((word) => {
      const b = new Block(word.w, l.wordHeight, word.text, "", word.color, null);
      b.home = word;
      Object.assign(b, { x: word.x, y: word.y });
      b.stand();
      return b;
    });
    this.free = [...l.slots];
    if (still()) this.pose(l);
    else if (!first) {
      this.restart("queue");
      void this.queue();
    }
    paint();
  }

  /** Without motion: two bots' changes landed, one broken and back with its bot. */
  private pose(l: Layout) {
    this.said = "Juno’s change broke the tests, so it went back to Juno. The others landed.";
    this.next = 0;
    const own = l.bots.map((b) => b.id).filter((id) => id !== "juno");
    l.slots.slice(0, l.wide ? 5 : 3).forEach((s, i) => {
      const b = this.make(s.w, s.h, this.bot(own[i % own.length]));
      Object.assign(b, { x: s.x, y: s.y, scale: 1 });
      b.stand();
      b.glow = +(i === 0);
    });
    const juno = this.bot("juno");
    const b = this.make(l.across * 0.3, l.changeHeight, juno);
    Object.assign(b, { ...this.handOf(juno), scale: 0.62, crack: 1, angle: -0.16, doing: "held" });
    juno.sulks = true;
    this.changed();
  }

  /** The words land first, from the bottom up. */
  private arrive() {
    const { l } = this;
    if (!l) return;
    const run = ++this.run;
    const words = [...this.blocks].sort((a, b) => a.home!.row - b.home!.row || a.x - b.x);
    words.forEach((b, i) => {
      b.y = -l.wordHeight * (1.5 + i * 1.25);
      b.angle = between(-0.05, 0.05);
      void b.go(b.home!, 0.62, { delay: 0.1 + i * 0.085, ease: (t) => t ** 1.9 }).then(() => this.thump(b));
    });
    void this.clock.wait(1.75).then(() => {
      if (run === this.run) void this.queue(true);
    });
  }

  private bot = (id: string) => this.bots.find((b) => b.id === id)!;
  private readonly handOf = (b: Pusher) => b.hand(this.l!.floor - this.l!.changeHeight * 0.75);
  private nextBot(not: Pusher[] = []): Pusher {
    const order = this.l!.wide ? ["juno", "rex", "bit", "pip", "nova", "kit"] : ["juno", "pip", "nova", "kit"];
    for (let i = 0; i < 8; i++) {
      const b = this.bot(order[this.turn++ % order.length]);
      if (!b.sulks && !not.includes(b)) return b;
    }
    return this.bot(order[this.turn++ % order.length]);
  }
  private make(w: number, h: number, bot: Pusher): Block {
    const [title, lines] = CHANGES[this.next++ % CHANGES.length];
    const b = new Block(w, h, title, lines, bot.color, bot.id);
    Object.assign(b, { ...this.handOf(bot), scale: 0.45 });
    this.blocks.push(b);
    return b;
  }
  private thump(b: Block, hard = 1) {
    b.stand();
    b.squash = hard;
    for (const o of this.blocks) if (o !== b && o.doing === "stands" && Math.abs(o.x - b.x) * 2 < o.w + b.w && o.y > b.y) o.squash = Math.max(o.squash, 0.35);
  }

  // ── the queue ──

  private async queue(first = false) {
    const run = ++this.run;
    const { clock } = this;
    const gone = () => run !== this.run;
    this.line.goal = 1;
    let retry: Block | null = null;
    if (first) this.say("The merge queue is on. Watch the line.");
    for (let n = 0; ; n++) {
      const l = this.l!;
      if (!this.free.length) {
        await clock.wait(1.5);
        if (gone()) return;
        this.settle();
        await clock.wait(1.9);
        if (gone()) return;
        this.free = [...l.slots];
        await clock.wait(1);
        if (gone()) return;
      }
      const spots = this.free.slice(0, l.wide ? 3 : 2);
      const batch: Block[] = [];
      const fixed = retry;
      retry = null;
      this.line.open = false;
      if (fixed) {
        const bot = this.bot(fixed.bot!);
        bot.does("fixes", clock.now);
        this.say(`${bot.name} fixed it and pushes again.`);
        await clock.wait(0.7);
        if (gone()) return;
        bot.sulks = false;
        fixed.resize(spots[0].w, spots[0].h);
        Object.assign(fixed, { again: true, cracking: false, failed: false, tested: 0 });
        batch.push(fixed);
      }
      while (batch.length < spots.length) {
        const b = this.make(spots[batch.length].w, spots[batch.length].h, this.nextBot(batch.map((o) => this.bot(o.bot!))));
        b.tested = 0;
        batch.push(b);
      }
      const row = this.lineUp(batch);
      const all = batch.length > 1;
      if (!fixed) this.say(all ? `${names(batch.map((b) => this.bot(b.bot!)))} push at the same time.` : `${this.bot(batch[0].bot!).name} pushes a change.`);
      await Promise.all(batch.map((b, i) => this.toss(b, i * 0.13)));
      if (gone()) return;
      this.say(all ? `The queue tests ${batch.length === 2 ? "both" : "all three"} together.` : "The queue tests it.");

      // Which one breaks the tests: never one that another of the batch would stand on.
      const alone = (i: number) => !spots.slice(i + 1).some((s) => Math.abs(s.x - spots[i].x) * 2 < s.w + spots[i].w);
      let bad = -1;
      if (all && !fixed && (n % 3 === 0 || n % 5 === 1)) bad = n % 2 && spots.every((s) => s.top) ? 1 : spots.findLastIndex((_, i) => alone(i));
      const stop = bad < 0 ? row.to : batch[bad].spot.x + batch[bad].w * batch[bad].spot.scale * 0.12;
      await this.test(batch, row.from, stop, 0.2 + (1.75 * (stop - row.from)) / (row.to - row.from));
      if (gone()) return;
      if (bad < 0) {
        this.say(!all ? "It passes, so it lands." : batch.length === 2 ? "Both pass, so both land." : "All three pass, so all three land.");
        await clock.wait(0.12);
        if (gone()) return;
        this.line.open = true;
        batch.forEach((b, i) => this.land(b, spots[i], i * 0.11));
        await clock.wait(1.7);
        if (gone()) return;
        continue;
      }

      // It goes back to its bot. What was in front of it lands, and what's behind it is tested again without it.
      const broken = batch[bad];
      const bot = this.bot(broken.bot!);
      broken.failed = true;
      this.scan = null;
      this.say(`${bot.name}’s change breaks the tests. It goes back to ${bot.name}.`);
      await this.breakUp(broken);
      if (gone()) return;
      this.giveBack(broken, bot, 120);
      const before = batch.slice(0, bad);
      const behind = batch.slice(bad + 1);
      const left = spots.filter((_, i) => i !== bad);
      this.line.open = before.length > 0;
      before.forEach((b, i) => this.land(b, left[i], i * 0.1));
      await clock.wait(1.1);
      if (gone()) return;
      if (behind.length) {
        this.line.open = false;
        for (const b of behind) b.tested = 0;
        await this.test(behind, behind[0].spot.x - (behind[0].w * behind[0].spot.scale) / 2, row.to, 0.8);
        if (gone()) return;
        this.line.open = true;
        behind.forEach((b, i) => this.land(b, left[before.length + i], i * 0.1));
      }
      this.say(left.length === 2 ? "The other two land. Nobody waits for the fix." : "The other one lands. Nobody waits for the fix.");
      retry = broken;
      await clock.wait(2.1);
      if (gone()) return;
    }
  }

  /** Gives a batch its places on the queue's line. Answers where the line's test starts and ends. */
  private lineUp(batch: Block[]) {
    const { left, across, line, wide } = this.l!;
    const gap = wide ? 10 : 6;
    const long = batch.reduce((sum, b) => sum + b.w, 0) + gap * (batch.length - 1);
    const scale = Math.min(1, across / long);
    const from = left + (across - long * scale) / 2;
    let x = from;
    for (const b of batch) {
      b.spot = { x: x + (b.w * scale) / 2, y: line - (b.h * scale) / 2 - 1, scale };
      x += (b.w + gap) * scale;
    }
    return { from: from - 8, to: x + 4 };
  }
  private async toss(b: Block, delay: number) {
    const run = this.run;
    const bot = this.bot(b.bot!);
    await this.clock.wait(delay);
    bot.does("winds up", this.clock.now);
    await this.clock.wait(0.32);
    if (run !== this.run) return;
    bot.does("throws", this.clock.now);
    await b.go(b.spot, 0.72, { arc: this.l!.wide ? 70 : 40, ease: (t) => 1 - (1 - t) ** 2.2 });
    b.squash = 0.5;
  }
  private test(blocks: Block[], from: number, to: number, seconds: number): Promise<void> {
    return new Promise((done) => (this.scan = { from, to, blocks, seconds, t: 0, done }));
  }
  private async breakUp(b: Block) {
    b.shake = 1;
    await this.clock.wait(0.28);
    b.cracking = true;
    await this.clock.wait(0.3);
  }
  private giveBack(b: Block, bot: Pusher, arc: number) {
    bot.does("catches", this.clock.now + 0.3);
    void b.go({ ...this.handOf(bot), angle: bot.right ? -0.16 : 0.16, scale: 0.62 }, 0.8, { arc }).then(() => {
      b.doing = "held";
      bot.sulks = true;
    });
  }
  private land(b: Block, s: Slot, delay: number) {
    this.scan = null;
    this.free = this.free.filter((o) => o !== s);
    void b.go(s, Math.sqrt((2 * Math.max(20, s.y - b.y)) / 3000), { ease: fallen, delay }).then(() => {
      b.tested = null;
      this.count++;
      b.glow = GLOW;
      this.thump(b);
    });
  }
  /** What landed sinks into main, a layer for every three. */
  private settle() {
    this.say(`${this.count} changes landed while you watched. main still works.`);
    const landed = this.blocks.filter((b) => b.bot && b.doing === "stands").sort((a, b) => b.y - a.y);
    this.blocks = this.blocks.filter((b) => !landed.includes(b));
    this.sinking.push(...landed.map((block, i) => ({ block: Object.assign(block, { vy: -120 }), wait: i * 0.045 })));
  }
  private sink(b: Block) {
    let top = this.layers[0];
    if (!top || top.parts.length >= 3) {
      this.layers.unshift((top = { parts: [] }));
      this.layers.length = Math.min(this.layers.length, 9);
      this.rise = 1;
      for (const o of this.blocks) if (o.home && o.doing === "stands") o.jump(14 - o.home.row * 1.5);
    }
    top.parts.push({ grey: (top.parts.length + this.layers.length + Math.round(b.w)) % 3, w: between(0.7, 1.5) });
  }

  // ── by hand ──

  /** Whatever was under way stops: the queue's changes go back to their bots. */
  private restart(mode: Mode) {
    this.run++;
    this.clock.clear();
    this.mode = mode;
    this.scan = this.steered = this.grabbed = this.hand = this.steer = null;
    this.red = this.over = false;
    for (const bot of this.bots) {
      bot.sulks = false;
      bot.does(null, 0);
    }
    this.changed();
  }
  private takeAway(b: Block) {
    const bot = this.bot(b.bot!);
    const h = this.handOf(bot);
    b.cracking = b.failed = false;
    void b.go({ x: h.x + (bot.right ? 320 : -320), y: h.y, scale: 0.35 }, between(0.5, 0.75), { arc: 60 }).then(() => (this.blocks = this.blocks.filter((o) => o !== b)));
  }
  private loosen(mode: Mode) {
    this.restart(mode);
    this.line.goal = 0;
    for (const b of this.blocks) {
      if (b.doing === "stands") b.fall();
      else if (b.bot) this.takeAway(b);
    }
  }

  /** The visitor lands them, without a queue. */
  byHand(how: "mouse" | "touch" | "keys") {
    this.loosen("hand");
    this.next = 0;
    this.hand = { dropped: 0, landed: 0, breaks: 0, seconds: 0, lob: 2.6, over: false };
    this.say({ mouse: "Move the mouse to steer. Click to drop.", touch: "Drag to steer, tap to drop.", keys: "The arrow keys steer, and Space drops it." }[how]);
    void this.nextChange(0.5);
  }
  /** The queue takes over again, from a main that works. */
  async byQueue() {
    this.restart("queue");
    const run = this.run;
    this.say("The queue starts from a main that works.");
    for (const bot of this.bots) bot.does("catches", this.clock.now + 0.2);
    for (const b of this.blocks) {
      if (!b.home) {
        this.takeAway(b);
        continue;
      }
      b.angle = Math.atan2(Math.sin(b.angle), Math.cos(b.angle));
      void b.go(b.home, 0.85, { delay: 0.12 + (b.home.x / this.l!.w) * 0.12 + b.home.row * 0.07, ease: back }).then(() => this.thump(b, 0.8));
    }
    await this.clock.wait(1.5);
    if (run !== this.run) return;
    this.free = [...this.l!.slots];
    this.next = 0;
    void this.queue();
  }

  private async nextChange(delay: number) {
    const { run, hand } = this;
    await this.clock.wait(delay);
    if (run !== this.run || !hand || hand.over) return;
    const { left, across, w, changeHeight } = this.l!;
    const bot = this.nextBot();
    bot.does("throws", this.clock.now);
    const block = this.make(across * between(0.24, 0.36), changeHeight, bot);
    Object.assign(block, { x: clamp(this.steer ?? w / 2, left, left + across), y: -changeHeight, scale: 1, broken: ++hand.dropped % 4 === 0 });
    block.fall();
    this.steered = { block, fast: false };
  }
  /** Another bot doesn't wait for the visitor. */
  private lob() {
    const { left, across, floor, wordHeight, changeHeight } = this.l!;
    const bot = this.nextBot();
    bot.does("throws", this.clock.now);
    const b = this.make(across * between(0.2, 0.3), changeHeight, bot);
    const t = 0.95;
    b.scale = 1;
    b.broken = Math.random() < 0.16;
    b.fall();
    b.vx = (left + across * between(0.15, 0.8) - b.x) / t;
    b.vy = (floor - 4 * wordHeight - 60 - b.y - 0.5 * GRAVITY * t * t) / t;
    b.spin = between(-1.6, 1.6);
  }
  private touched(b: Block) {
    const { hand } = this;
    const steered = b === this.steered?.block;
    if (!hand || b.landed || (!steered && b.y < 0)) return;
    b.landed = true;
    b.squash = 0.7;
    b.glow = GLOW;
    hand.landed++;
    if (steered) {
      this.steered = null;
      if (!hand.over) {
        if (hand.dropped === 3) this.say("The others don’t wait for you.");
        else if (!b.broken && this.clock.now > this.quiet) this.say(`${hand.landed} landed. Is main still standing?`);
        void this.nextChange(0.45);
      }
    }
    if (b.broken) void this.blow(b, hand);
  }
  /** A broken change that landed takes main with it. */
  private async blow(b: Block, hand: Hand) {
    const { run, clock } = this;
    const gone = () => run !== this.run;
    await clock.wait(0.75);
    if (gone() || !this.blocks.includes(b)) return;
    const bot = this.bot(b.bot!);
    Object.assign(b, { failed: true, cracking: true, shake: 1 });
    this.quiet = clock.now + 3;
    this.say(`${bot.name}’s change was broken, and now main is too.`);
    hand.landed--;
    hand.breaks++;
    await clock.wait(0.3);
    if (gone()) return;
    this.red = true;
    this.changed();
    const hard = hand.breaks > 1 ? 1.75 : 1;
    for (const o of this.blocks) {
      if (o === b || !o.im) continue;
      const [dx, dy] = [o.x - b.x, o.y - b.y - 10];
      const far = Math.hypot(dx, dy) || 1;
      const k = Math.max(0, 1 - far / (this.l!.across * 0.95)) * hard;
      o.vx += (dx / far) * 1150 * k;
      o.vy += ((dy / far) * 420 - 680) * k;
      o.spin += between(-4.2, 4.2) * k;
    }
    this.giveBack(b, bot, 150);
    await clock.wait(1.5);
    if (gone()) return;
    this.red = false;
    this.changed();
    if (hand.breaks >= 2) this.fellOver(hand);
  }
  private fellOver(hand: Hand) {
    if (hand.over) return;
    hand.over = this.over = true;
    this.steered = null;
    const n = Math.max(0, hand.landed);
    this.said = `${n} ${n === 1 ? "change" : "changes"} landed before main fell over. Now let the queue try.`;
    this.changed();
  }

  // ── the visitor's pointer and keys ──

  private at(e: { clientX: number; clientY: number }): [number, number] {
    const r = this.el.canvas.getBoundingClientRect();
    return [e.clientX - r.left, e.clientY - r.top];
  }
  private under(x: number, y: number) {
    return this.blocks.findLast((b) => (b.doing === "stands" || b.doing === "falls") && b.has(x, y));
  }
  down(e: PointerEvent) {
    if (still() || !this.l) return;
    const [x, y] = this.at(e);
    const { canvas } = this.el;
    this.press = { x, y, from: this.steered?.block.x ?? this.steer ?? this.l.w / 2, moved: false };
    if (this.hand && !this.hand.over) {
      canvas.setPointerCapture(e.pointerId);
      if (e.pointerType === "mouse") this.drop();
      return;
    }
    const block = this.under(x, y);
    if (!block) return;
    canvas.setPointerCapture(e.pointerId);
    if (this.mode === "queue") {
      this.loosen("loose");
      this.say("Go on, pull it apart. The queue will put it right.");
    }
    const [lx, ly] = block.local(x, y);
    this.grabbed = { block, lx, ly, x, y };
    canvas.style.cursor = "grabbing";
  }
  move(e: PointerEvent) {
    const [x, y] = this.at(e);
    const { press, grabbed } = this;
    const steering = this.hand && !this.hand.over;
    if (press && Math.hypot(x - press.x, y - press.y) > 6) press.moved = true;
    if (steering && e.pointerType === "mouse") this.steer = x;
    else if (steering && press) this.steer = clamp(press.from + (x - press.x) * 1.25, 0, this.l!.w);
    if (grabbed) Object.assign(grabbed, { x, y });
    else this.el.canvas.style.cursor = steering ? "ew-resize" : !still() && this.under(x, y) ? "grab" : "";
  }
  up(e: PointerEvent) {
    const { press, grabbed } = this;
    this.press = null;
    if (press && !press.moved && e.pointerType !== "mouse" && e.type === "pointerup") this.drop();
    if (!grabbed) return;
    this.grabbed = null;
    this.el.canvas.style.cursor = "";
    if (this.mode !== "loose") return;
    const run = ++this.run;
    void this.clock.wait(1.7).then(() => {
      if (run === this.run && !this.grabbed) void this.byQueue();
    });
  }
  private drop() {
    if (this.steered) this.steered.fast = true;
  }
  /** Whether the key was for steering. */
  key(key: string, down: boolean): boolean {
    if (!this.hand || !["ArrowLeft", "ArrowRight", "ArrowDown", " "].includes(key)) return false;
    if (down) this.keys.add(key);
    else this.keys.delete(key);
    if (down && (key === "ArrowDown" || key === " ")) this.drop();
    return true;
  }

  // ── one frame ──

  frame(now: number, dt: number) {
    if (!this.l) return;
    if (!still()) this.step(dt);
    this.look(now, dt);
    this.draw();
  }

  private step(dt: number) {
    const { clock, line, scan } = this;
    clock.step(dt);
    line.on = lerp(line.on, line.goal, 1 - Math.exp(-dt * 7));
    line.gap = lerp(line.gap, +line.open, 1 - Math.exp(-dt * (line.open ? 26 : 9)));
    if (scan && scan.t < 1) {
      scan.t = Math.min(1, scan.t + dt / scan.seconds);
      const x = lerp(scan.from, scan.to, scan.t);
      for (const b of scan.blocks) b.tested = clamp((x - b.spot.x) / (b.w * b.spot.scale) + 0.5, 0, 1);
      if (scan.t === 1) scan.done();
    }
    for (const b of this.blocks) b.step(dt);
    this.rise = Math.max(0, this.rise - dt * 4.5);
    this.sinking = this.sinking.filter((s) => {
      if ((s.wait -= dt) > 0) return true;
      s.block.vy += 2600 * dt;
      s.block.y += s.block.vy * dt;
      if (s.block.y - s.block.h / 2 <= this.l!.floor) return true;
      this.sink(s.block);
      return false;
    });
    this.simulate(dt);
  }

  private simulate(dt: number) {
    const { hand, steered, grabbed, l } = this;
    const loose = this.blocks.filter((b) => b.doing === "falls");
    if (!loose.length || !l) return void (this.left = 0);
    if (hand && !hand.over) {
      hand.seconds += dt;
      const turn = +this.keys.has("ArrowRight") - +this.keys.has("ArrowLeft");
      if (turn && steered) this.steer = clamp((this.steer ?? steered.block.x) + turn * dt * 620, 0, l.w);
      if (hand.landed >= 3 && (hand.lob -= dt) < 0) {
        hand.lob = Math.max(1.5, 3.1 - hand.dropped * 0.15);
        this.lob();
      }
      const fallen = this.blocks.filter((b) => b.home && (Math.abs(b.angle) > 0.5 || Math.abs(b.y - b.home.y) > l.wordHeight * 0.7));
      if (hand.seconds > 1 && fallen.length >= 3) this.fellOver(hand);
    }
    const all = [...this.blocks.filter((b) => b.doing === "falls" || b.doing === "stands"), this.ground, ...this.walls];
    this.left = Math.min(this.left + dt, STEP * 5);
    for (; this.left >= STEP; this.left -= STEP) {
      if (this.steered) {
        const { block, fast } = this.steered;
        block.vx = clamp(((this.steer ?? block.x) - block.x) * 16, -1500, 1500);
        block.vy = (fast ? 1500 : Math.min(330, 150 + (hand?.dropped ?? 0) * 13)) - GRAVITY * STEP;
        block.spin = -block.angle * 12;
      }
      if (grabbed) this.pull(grabbed);
      for (const { a, b } of this.world.step(all, STEP, GRAVITY)) for (const o of [a, b]) if (o instanceof Block && o.bot) this.touched(o);
    }
    this.blocks = this.blocks.filter((b) => b.home || b.doing !== "falls" || b.y < l.floor + 800);
  }
  /** A spring between the pointer and where it took hold. */
  private pull({ block: b, lx, ly, x, y }: { block: Block; lx: number; ly: number; x: number; y: number }) {
    const [c, s] = [Math.cos(b.angle), Math.sin(b.angle)];
    const [rx, ry] = [c * lx - s * ly, s * lx + c * ly];
    const pull = (far: number, v: number) => clamp(far * 170 - v * 24, -26000, 26000);
    const ix = pull(x - b.x - rx, b.vx - b.spin * ry) * STEP * b.mass;
    const iy = (pull(y - b.y - ry, b.vy + b.spin * rx) - GRAVITY) * STEP * b.mass;
    b.vx += ix * b.im;
    b.vy += iy * b.im;
    b.spin = (b.spin + (rx * iy - ry * ix) * b.ii * 0.7) * 0.97;
  }

  /** The bots watch the pointer while it moves, and what's going on when it doesn't. */
  private look(now: number, dt: number) {
    const l = this.l!;
    let at: { x: number; y: number } | null = null;
    if (pointer.x !== null && pointer.y !== null && now - pointer.moved < 2500) {
      const [x, y] = this.at({ clientX: pointer.x, clientY: pointer.y });
      if (y > 0 && y < l.floor) at = { x, y };
    }
    const { scan } = this;
    at ??= this.steered?.block ?? this.blocks.find((b) => b.bot && b.travelling) ?? (scan ? { x: lerp(scan.from, scan.to, scan.t), y: l.line } : null);
    const t = this.clock.now;
    this.bots.forEach((bot, i) => bot.step(now, dt, t, at ?? { x: l.w / 2 + Math.sin(t * 0.37 + i * 1.7) * l.w * 0.3, y: l.line + 120 + Math.cos(t * 0.5 + i * 1.7) * 120 }));
  }

  private draw() {
    const { c, l, line, scan, steered } = this;
    if (!c || !l) return;
    const t = this.clock.now;
    c.clearRect(0, 0, l.w, l.h);
    if (line.on > 0.01) {
      const half = line.gap > 0.02 ? (line.gap * l.across) / 2 : 0;
      c.globalAlpha = line.on;
      c.fillStyle = tones.line;
      c.fillRect(0, l.line, l.w / 2 - half, 2);
      c.fillRect(l.w / 2 + half, l.line, l.w / 2 - half, 2);
      if (scan) {
        const tall = Math.max(...scan.blocks.map((b) => b.h * b.spot.scale));
        c.fillStyle = tones.fg;
        c.fillRect(lerp(scan.from, scan.to, scan.t) - 1.5, l.line - tall - 14, 3, tall + 15);
      }
      c.globalAlpha = 1;
    }
    for (const bot of this.bots) bot.draw(c);
    c.save();
    c.beginPath();
    c.rect(0, 0, l.w, l.floor);
    c.clip();
    for (const s of this.sinking) s.block.draw(c, t);
    c.restore();
    if (steered && !steered.fast) {
      const { block } = steered;
      c.globalAlpha = 0.07;
      c.fillStyle = tones.fg;
      c.fillRect(block.x - block.w / 2, block.y, block.w, l.floor - block.y);
      c.globalAlpha = 1;
    }
    const stands = (b: Block) => b.doing === "stands" || b.doing === "falls";
    for (const b of this.blocks) if (stands(b)) b.draw(c, t);
    for (const b of this.blocks) if (!stands(b)) b.draw(c, t);
    for (const b of this.blocks) if (b.doing === "held") this.bot(b.bot!).drawHands(c, b);

    c.save();
    c.beginPath();
    c.rect(0, l.floor, l.w, l.h);
    c.clip();
    c.fillStyle = tones.bg;
    c.fillRect(0, l.floor, l.w, l.h);
    this.layers.forEach(({ parts }, i) => {
      const y = l.floor + (i - smooth(this.rise)) * LAYER;
      const all = parts.reduce((sum, p) => sum + p.w, 0);
      let x = 0;
      parts.forEach((p, j) => {
        const w = (p.w / all) * l.w;
        c.fillStyle = tones.specks[p.grey];
        c.fillRect(x, y, w - (j < parts.length - 1 ? 2 : 0), LAYER - 1.5);
        x += w;
      });
    });
    c.restore();
  }
}
