import { horizonBands } from "@roll/brand";
import type { BotColor } from "@/lib/bot-color";
import type { Behaviour } from "@/lib/bot-motion";
import { SHAPE_KINDS } from "@/lib/bot-shapes";
import { Head } from "./head";
import { fillOf, HUE, oklch, SANS, WALL, YELLOW } from "./palette";
import { lerp, smooth, still } from "./ticker";

/** One window of the building: an agent, what it's doing, and the room it does it in. */

export const WHERE = ["laptop", "build server", "sandbox"] as const;
type Kind = "type" | "test" | "search" | "read" | "think" | "build" | "wait" | "ask" | "sleep" | "stop";
type Job = readonly [title: string, kind: Kind, agent: string, lines: readonly string[]];

const CC = "Claude Code";
const CX = "Codex";
/** A line that starts with "$ " is a command it runs. */
export const JOBS: readonly Job[] = [
  ["Fix the login test", "type", CC, ["Reading login.test.ts", "$ pnpm test login", "3 passed, 1 failed", "Editing src/login.ts"]],
  ["Run every test", "test", CX, ["$ pnpm test", "212 passed so far", "cart.test.ts passed", "search.test.ts passed"]],
  ["Find where prices round", "search", CC, ['Searching for "round("', "4 places in src/", "Reading total.ts", "Reading invoice.ts"]],
  ["Read the payment docs", "read", CC, ["Reading webhooks.md", "Reading refunds.md", "Writing down what to change"]],
  ["Plan the new search page", "think", CX, ["Looking at the old page", "It loads every product at once", "Thinking of a smaller first load"]],
  ["Build the Docker image", "build", CX, ["$ docker build .", "Step 6 of 9", "Copying node_modules", "Step 7 of 9"]],
  ["Translate the emails", "type", CC, ["Editing welcome.de.html", "Editing receipt.de.html", "Editing welcome.fr.html"]],
  ["Waiting for the tests", "wait", CC, ["Pushed the branch", "The tests are running", "Nothing to do until they finish"]],
  ["Update the packages", "build", CX, ["$ pnpm update", "14 packages changed", "$ pnpm test", "Still passing"]],
  ["Write the help page", "type", CX, ["Reading the settings page", "Editing docs/settings.md", "Adding a screenshot"]],
  ["Look for the slow query", "search", CC, ["Reading the logs", "orders by customer takes 900 ms", "There is no index on it"]],
  ["Dark mode for the cart", "type", CC, ["Editing cart.css", "Editing cart.tsx", "Taking a screenshot", "The button is hard to see"]],
  ["Review the checkout change", "read", CX, ["Reading 6 files", "checkout.ts looks right", "total.ts has no test yet"]],
  ["Move images to the bucket", "build", CX, ["Reading upload.ts", "Copying a few to try it", "They open fine", "Copying the rest"]],
  ["Why did the build fail?", "think", CC, ["Reading the build log", "It ran out of memory", "Looking at what changed"]],
  ["Check the phone layout", "test", CC, ["Opening the shop at 390 px", "The menu fits", "The footer fits", "Opening the cart"]],
];

export interface Question {
  title: string;
  /** What it wants to run, to approve or decline. */
  code?: string;
  /** Or two answers to pick from. */
  pick?: readonly [string, string];
  agent: string;
  where: number;
  seed: string;
  color: BotColor;
  name: string;
  /** What it does after the first answer and after the second, and what it's then busy with. */
  yes: readonly string[];
  no: readonly string[];
  next: string;
}

export const ASKS: readonly Question[] = [
  {
    title: "May I run the migration on staging?", code: "pnpm db:migrate --env staging", agent: CC, where: 1, seed: "shape_screen_dot", color: "blue", name: "Nova",
    yes: ["$ pnpm db:migrate --env staging", "2 migrations applied", "Running the tests again"], no: ["Not running it.", "The migration file is still there."], next: "Migrating staging",
  },
  {
    title: "Date picker, or a plain text field?", pick: ["Date picker", "Text field"], agent: CX, where: 0, seed: "shape_lynx_dot", color: "violet", name: "Kit",
    yes: ["Going with the date picker.", "Editing booking.tsx", "$ pnpm test booking"], no: ["Going with a text field.", "Editing booking.tsx", "$ pnpm test booking"], next: "Building the booking form",
  },
  {
    title: "Can I delete the old upload folder?", code: "rm -r public/uploads-old", agent: CC, where: 2, seed: "shape_rabbit_tall", color: "pink", name: "Juno",
    yes: ["$ rm -r public/uploads-old", "It's gone.", "Checking nothing linked to it"], no: ["Leaving the folder alone.", "Stopped here."], next: "Cleaning up uploads",
  },
];
export const answersOf = (q: Question) => q.pick ?? (["Approve", "Decline"] as const);

export const NAMES = "Pip Otto Bit Rex Zed Clam Otis Zip Moss Iris Ada Finn Lou Max Uma Gus Ivy Ned Fern Olle Tess Bo Mika Hal Suki Remy Dot Abe Lark Vic Nell Bram Esme Jory Kaz Lute Mim Nix Oona Pax Quill Rue Sol Tove Una Wren Yuri Zola Arlo Bea Cleo Dex Edie Flo Gil Hana".split(" ");
export const COLORS: readonly BotColor[] = ["teal", "pink", "sky", "violet", "green", "red", "blue", "lime", "slate"];
export const EYES = ["dot", "round", "tall"] as const;

const DOING: Record<Kind, Behaviour> = { type: "editing", test: "running", search: "searching", read: "reading", think: "thinking", build: "busy", wait: "idle", ask: "asking", sleep: "asleep", stop: "stopped" };
/** How lit a room is. */
const LIT = { ask: 1, work: 1, stop: 0.42, sleep: 0.1, empty: 0 } as const;

export class Win {
  state: keyof typeof LIT = "empty";
  kind: Kind = "wait";
  title = "";
  agent = "";
  lines: readonly string[] = [];
  question: Question | null = null;
  /** What it was told, once it was. */
  said: string | null = null;
  name: string;
  where: number;
  color: BotColor;
  seed: string;
  head: Head | null = null;
  /** 0 to 1: its light, its yellow, how far it's opened, and the pointer on it. */
  light = 0;
  alarm = 0;
  open = 0;
  openSpeed = 0;
  hover = 0;
  hovered = false;
  /** The knock last heard from it. */
  heard = 0;
  /** Where it opens to, kept while it swings shut. */
  to: { x: number; y: number; w: number; h: number } | null = null;
  /** Where its head was last drawn, for the pointer. */
  at: { x: number; y: number; size: number } | null = null;
  readonly deco: number;
  readonly deco2: number;
  readonly phase: number;
  private blind: number;

  constructor(rnd: () => number, readonly i: number) {
    this.deco = rnd();
    this.deco2 = rnd();
    this.phase = rnd() * 10;
    this.blind = rnd() < 0.16 ? 0.2 + rnd() * 0.3 : 0;
    this.color = COLORS[(i * 4 + Math.floor(rnd() * 3)) % COLORS.length];
    this.seed = `shape_${SHAPE_KINDS[(i * 7 + 3) % SHAPE_KINDS.length]}_${EYES[Math.floor(rnd() * 3)]}`;
    this.name = NAMES[i % NAMES.length];
    this.where = Math.floor(rnd() * 3);
  }

  job([title, kind, agent, lines]: Job) {
    Object.assign(this, { title, agent, lines });
    this.turn("work", kind);
  }
  ask(q: Question) {
    Object.assign(this, { question: q, said: null, title: q.title, agent: q.agent, where: q.where, color: q.color, seed: q.seed, name: q.name });
    this.blind = 0;
    this.head = null;
    this.turn("ask", "ask");
  }
  sleep() {
    this.turn("sleep", "sleep");
  }
  answer(first: boolean) {
    const q = this.question;
    if (!q || this.state !== "ask") return;
    this.said = q.pick ? q.pick[first ? 0 : 1] : first ? "Approved" : "Declined";
    this.lines = first ? q.yes : q.no;
    if (first || q.pick) {
      this.title = q.next;
      this.turn("work", "type");
      this.head?.nod();
    } else {
      this.title = "Stopped";
      this.turn("stop", "stop");
      this.head?.shake();
    }
  }
  private turn(state: Win["state"], kind: Kind) {
    this.state = state;
    this.kind = kind;
    if (this.head) this.head.set(DOING[kind]);
    else this.head = new Head(this.seed, this.color, DOING[kind]);
    this.head.look = kind === "wait" || kind === "stop";
  }

  /** Two knocks every three seconds: seconds since the last, how close the hand is to the glass, and which knock it is. */
  knock(now: number) {
    const every = 3.1;
    const t = (now / 1000 + this.phase) % every;
    const hits = [0.5, 0.74];
    const done = hits.filter((h) => t >= h);
    const near = Math.max(...hits.map((h) => smooth(t < h ? 1 - (h - t) / 0.14 : 1 - (t - h) / 0.1)));
    return { since: done.length ? t - done[done.length - 1] : 9, near, id: done.length && Math.floor((now / 1000 + this.phase) / every) * 2 + done.length };
  }

  step(now: number, dt: number, dim = 1) {
    const goal = LIT[this.state];
    const light = Math.max(
      this.state === "ask" ? 1 : goal * dim * (this.kind === "search" ? 0.45 : 1),
      this.hover * (this.state === "empty" ? 0.55 : goal),
      this.open * 0.9 * (goal > 0.2 ? 1 : 0.5),
    );
    const k = still() ? 1 : 1 - Math.exp(-dt * 7);
    this.light += (light - this.light) * k;
    this.alarm += ((this.state === "ask" ? 1 : 0) - this.alarm) * k;
    this.head?.step(now, dt);
  }

  /** Draws the room into (x, y, W, H). `o` is how far the window's been opened, 0 to 1. */
  draw(c: CanvasRenderingContext2D, x: number, y: number, W: number, H: number, o: number, now: number) {
    const { kind, light: L, alarm: A, head } = this;
    const calm = still();
    const hue = HUE[this.color][2];
    const grey = this.color === "slate" ? 0.25 : 1;
    const u = H / 100;
    const t = calm ? 2.2 + this.phase : now / 1000 + this.phase;
    const q = 1 - o;
    const wall = oklch(lerp(0.12, 0.43, L), lerp(0.012, 0.115, L) * grey, hue);
    const up = oklch(lerp(0.14, 0.52, L), lerp(0.014, 0.12, L) * grey, hue);
    const low = oklch(lerp(0.08, 0.27, L), lerp(0.01, 0.075, L) * grey, hue);
    const side = this.deco < 0.5 ? -1 : 1;
    const X = (v: number) => x + W / 2 + v * u;
    const cx = x + W * lerp(0.5, 0.765, o);
    const dot = (px: number, py: number, rx: number, ry = rx) => {
      c.beginPath();
      c.ellipse(px, py, rx, ry, 0, 0, Math.PI * 2);
      c.fill();
    };
    c.save();
    c.beginPath();
    c.rect(x, y, W, H);
    c.clip();
    c.fillStyle = wall;
    c.fillRect(x, y, W, H);
    if (q > 0.02 && this.state !== "empty" && kind !== "ask" && kind !== "search") {
      c.globalAlpha = q;
      this.onTheWall(c, y, u, t, q, up, side, X, dot);
      c.globalAlpha = 1;
    }
    if (A > 0.01) {
      c.globalAlpha = A;
      c.fillStyle = YELLOW;
      c.fillRect(x, y, W, H);
      c.globalAlpha = 1;
    }
    if (kind === "search" && head) {
      // Looking around with a torch.
      const px = cx + head.shown.turn * 93 * u;
      c.fillStyle = oklch(0.62, 0.12 * grey, hue);
      c.globalAlpha = q * 0.9;
      c.beginPath();
      c.moveTo(cx, y + 72 * u);
      c.lineTo(px - 24 * u, y);
      c.lineTo(px + 24 * u, y);
      c.fill();
      c.globalAlpha = 1;
    }
    if (head) this.inTheRoom(c, head, { x, y, W, u, o, q, t, now, cx, hue, low, up, calm, dot });
    if (this.blind && q > 0.02) {
      c.fillStyle = oklch(lerp(0.17, 0.5, L), 0.02, hue);
      for (let i = 0; i < Math.round(this.blind * 14); i++) c.fillRect(x, y + i * 7 * u - o * H * 0.5, W, 5.4 * u);
    }
    c.restore();
  }

  private onTheWall(c: CanvasRenderingContext2D, y: number, u: number, t: number, q: number, up: string, side: number, X: (v: number) => number, dot: (x: number, y: number, rx: number, ry?: number) => void) {
    c.fillStyle = c.strokeStyle = up;
    c.lineWidth = 2 * u;
    if (this.kind === "test") {
      const lit = Math.floor((t * 2.6) % 20);
      for (let i = 0; i < 15; i++) {
        c.fillStyle = i < lit ? fillOf("green") : up;
        dot(X(side * 34 - 12 + (i % 3) * 11), y + (12 + Math.floor(i / 3) * 11) * u, 3.4 * u);
      }
    } else if (this.kind === "build") {
      const n = Math.floor((t * 0.9) % 7);
      for (let i = 0; i < n; i++) {
        const landed = i === n - 1 ? smooth(((t * 0.9) % 1) * 4) : 1;
        c.fillStyle = i % 2 ? up : fillOf(this.color);
        c.globalAlpha = q * (i % 2 ? 1 : 0.55);
        c.fillRect(X(side * 38 - 9 + (i % 2)), y + (70 - i * 13 - (1 - landed) * 20) * u, 18 * u, 12 * u);
      }
    } else if (this.deco2 < 0.3) {
      // A lamp.
      c.beginPath();
      c.moveTo(X(side * 32), y);
      c.lineTo(X(side * 32), y + 16 * u);
      c.stroke();
      c.fillStyle = fillOf(this.color);
      c.globalAlpha = q * this.light;
      c.beginPath();
      c.arc(X(side * 32), y + 26 * u, 10 * u, Math.PI, 0);
      c.fill();
    } else if (this.deco2 < 0.55) {
      // A shelf with books.
      c.fillRect(X(side * 34 - 16), y + 30 * u, 32 * u, 3 * u);
      for (let i = 0; i < 4; i++) {
        const h = 10 + ((i * 7 + this.i) % 5) * 1.6;
        c.fillRect(X(side * 34 - 13 + i * 6.5), y + (30 - h) * u, 4.6 * u, h * u);
      }
    } else if (this.deco2 < 0.8) {
      // A picture.
      c.strokeRect(X(side * 34 - 11), y + 14 * u, 22 * u, 26 * u);
      dot(X(side * 34), y + 26 * u, 5 * u);
    } else {
      // A plant.
      c.save();
      c.translate(X(side * 38), y + 78 * u);
      c.rotate(still() ? 0 : Math.sin(t * 0.8) * 0.06);
      for (const r of [-0.7, -0.2, 0.3, 0.8]) {
        c.save();
        c.rotate(r);
        dot(0, -20 * u, 5 * u, 20 * u);
        c.restore();
      }
      c.restore();
    }
  }

  private inTheRoom(
    c: CanvasRenderingContext2D,
    head: Head,
    r: { x: number; y: number; W: number; u: number; o: number; q: number; t: number; now: number; cx: number; hue: number; low: string; up: string; calm: boolean; dot: (x: number, y: number, rx: number, ry?: number) => void },
  ) {
    const { x, y, W, u, o, t, calm, dot } = r;
    const { kind } = this;
    const near = Math.max(this.alarm, o);
    let size = lerp(kind === "sleep" ? 58 : 68, lerp(82, 78, o), near) * u;
    const by = y + lerp(kind === "sleep" ? 65 : 46, lerp(58, kind === "ask" ? 57 : 48, o), near) * u;
    let bx = r.cx;
    if (o > 0.01) {
      const most = lerp(9999, W * 0.53, o);
      if (size > most) {
        size = most;
        bx += W * 0.035 * o;
      }
    }
    if (kind === "think" && !calm) bx += Math.sin(t * 0.7) * 17 * u * r.q;
    const kn = this.state === "ask" ? this.knock(r.now) : null;
    const lean = kn && !calm ? kn.near : 0;
    this.at = { x: bx, y: by, size };
    head.draw(c, bx, by - lean * 1.5 * u, size * (1 + lean * 0.03), kind === "sleep" ? 0.5 : kind === "stop" ? 0.75 : 1);
    const hand = oklch(HUE[this.color][0] - 0.09, HUE[this.color][1], r.hue);
    const desk = (top: number) => {
      c.fillStyle = r.low;
      c.fillRect(x, y + top * u, W, (100 - top) * u);
    };

    if (kn && this.alarm > 0.5) {
      // Knocking on the glass.
      const hx = bx - size * 0.47;
      const hy = by - size * 0.06 - lean * 5 * u;
      if (kn.since < 0.32 && !calm && o < 0.5) {
        const f = kn.since / 0.32;
        c.strokeStyle = WALL;
        c.lineWidth = 2 * u;
        c.lineCap = "round";
        c.globalAlpha = 1 - f;
        for (const a of [-2.5, -1.9, -1.3, 2.6]) {
          c.beginPath();
          c.moveTo(hx + Math.cos(a) * (12 + f * 7) * u, hy + Math.sin(a) * (12 + f * 7) * u);
          c.lineTo(hx + Math.cos(a) * (17 + f * 11) * u, hy + Math.sin(a) * (17 + f * 11) * u);
          c.stroke();
        }
        c.globalAlpha = 1;
      }
      c.fillStyle = hand;
      const size2 = (7 + lean * 3) * u;
      dot(hx, hy, size2, size2 * 0.92);
      dot(bx + size * 0.4, y + 97 * u, 8 * u, 6 * u);
    }
    if (kind === "read") {
      c.save();
      c.translate(bx, y + 82 * u);
      c.rotate(calm ? 0 : Math.sin(t * 0.9) * 0.03);
      c.fillStyle = oklch(0.93, 0.02, r.hue);
      c.fillRect(-21 * u, -13 * u, 42 * u, 34 * u);
      c.fillStyle = oklch(0.72, 0.05, r.hue);
      for (let i = 0; i < 4; i++) c.fillRect(-15 * u, (-7 + i * 6) * u, (i === 3 ? 16 : 30) * u, 2.2 * u);
      c.fillStyle = hand;
      for (const d of [-1, 1]) dot(d * 21 * u, 4 * u, 6.5 * u, 5.5 * u);
      c.restore();
    } else if (kind === "wait" || kind === "stop") {
      desk(88);
      if (kind === "wait") {
        // Coffee.
        const lift = calm ? 0 : smooth(Math.sin(t * 0.5) * 3 - 2) * 8;
        c.fillStyle = "white";
        c.fillRect(bx + 27 * u, y + (74 - lift) * u, 13 * u, 14 * u);
        c.fillStyle = hand;
        dot(bx + 27 * u, y + (83 - lift) * u, 6 * u, 5.4 * u);
      }
    } else if (kind === "sleep") {
      desk(87);
      if (!calm) {
        c.fillStyle = r.up;
        c.font = `600 ${11 * u}px ${SANS}`;
        for (const from of [0, 0.5]) {
          const f = (t * 0.22 + from) % 1;
          c.globalAlpha = Math.sin(f * Math.PI) * 0.9;
          c.fillText("z", bx + (22 + f * 12) * u, y + (46 - f * 30) * u);
        }
        c.globalAlpha = 1;
      }
    } else if (kind !== "search" && kind !== "ask") {
      // At the laptop.
      desk(87);
      const lw = lerp(40, 50, o) * u;
      const lh = lerp(25, 29, o) * u;
      const ly = y + 88 * u - lh;
      c.fillStyle = oklch(lerp(0.16, 0.2, this.light), 0.015, r.hue);
      c.beginPath();
      c.roundRect(bx - lw / 2, ly, lw, lh + 6 * u, 3 * u);
      c.fill();
      const g = (15 * u) / 100;
      c.save();
      c.translate(bx - 50 * g, ly + lh / 2 - 46 * g);
      c.scale(g, g);
      c.fillStyle = "white";
      for (const band of lid()) c.fill(band);
      c.restore();
      c.fillStyle = hand;
      for (const d of [-1, 1]) {
        const tap = calm || Math.sin(t * 1.3) <= -0.55 ? 0 : Math.max(0, Math.sin(t * 9 + (d > 0 ? 1.7 : 0)));
        dot(bx + d * (lw / 2 + 2.5 * u), y + (87.5 - tap * 3) * u, 6.5 * u, 5.2 * u);
      }
    }
  }
}

let bands: Path2D[] | null = null;
/** Horizon, on a laptop's lid. */
const lid = () => (bands ??= horizonBands().map((b) => new Path2D(b.d)));
