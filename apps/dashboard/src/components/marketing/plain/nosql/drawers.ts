import { clamp, fit, play, smooth, still } from "../../building/ticker";

export const ROWS = 2400;
export const WAYS = ["who", "room", "day"] as const;
export type Way = (typeof WAYS)[number];
export const DRAWERS = 6;

/** Which of the six a row is in, whichever of the three it's kept by. Some have a lot more than others. */
const spread = (n: number) => [0, 0, 1, 1, 1, 2, 2, 3, 3, 3, 3, 4, 5, 5][n % 14];
const IN: Record<Way, Uint8Array> = {
  who: Uint8Array.from({ length: ROWS }, (_, i) => spread((i * 13 + (i >> 2)) % 31)),
  room: Uint8Array.from({ length: ROWS }, (_, i) => spread((i * 11 + ((i * i) >> 3)) % 29)),
  day: Uint8Array.from({ length: ROWS }, (_, i) => spread((i * 5 + (i >> 4)) % 23)),
};
export const held = (way: Way, drawer: number) => IN[way].reduce((n, d) => n + Number(d === drawer), 0);

/** How long a row takes to its new drawer, and to go through one drawer looking, in ms. */
const MOVE = 700;
const READ = 420;

/** The rows as dots in six drawers. They move when they're kept another way, and light up as they're read. */
export class Drawers {
  onRead: (read: number, found: number) => void = () => {};
  private readonly x = new Float32Array(ROWS);
  private readonly y = new Float32Array(ROWS);
  private readonly fromX = new Float32Array(ROWS);
  private readonly fromY = new Float32Array(ROWS);
  private readonly toX = new Float32Array(ROWS);
  private readonly toY = new Float32Array(ROWS);
  private kept: Way = "who";
  private asked: { way: Way; drawer: number } | null = null;
  private moved = -1;
  private read = 0;
  private w = 0;
  private h = 0;
  private stale = true;
  private readonly stopPlaying: () => void;

  constructor(private readonly el: HTMLElement, private readonly canvas: HTMLCanvasElement) {
    this.stopPlaying = play(el, (_, dt) => this.frame(dt * 1000));
  }
  stop() {
    this.stopPlaying();
  }
  again() {
    this.stale = true;
  }
  keep(way: Way) {
    if (way === this.kept) return;
    this.kept = way;
    this.fromX.set(this.x);
    this.fromY.set(this.y);
    this.moved = 0;
    this.place();
  }
  ask(way: Way, drawer: number) {
    this.asked = { way, drawer };
    this.read = 0;
    this.stale = true;
  }

  /** Every row's place: from the floor of its drawer up, a line at a time. */
  private place() {
    const { w, h, kept } = this;
    if (!w) return;
    const wide = w / DRAWERS;
    const pad = Math.max(3, wide * 0.07);
    const most = Math.max(...Array.from({ length: DRAWERS }, (_, d) => held(kept, d)));
    let across = Math.floor((wide - pad * 2) / Math.sqrt(((wide - pad * 2) * (h - pad * 2)) / most));
    while (Math.ceil(most / across) * ((wide - pad * 2) / across) > h - pad * 2) across++;
    this.pitch = (wide - pad * 2) / across;
    const seen = new Array<number>(DRAWERS).fill(0);
    for (let i = 0; i < ROWS; i++) {
      const d = IN[kept][i];
      const n = seen[d]++;
      this.toX[i] = d * wide + pad + (n % across) * this.pitch;
      this.toY[i] = h - pad - (Math.floor(n / across) + 1) * this.pitch;
    }
  }
  private pitch = 8;

  private frame(ms: number) {
    const w = this.el.clientWidth;
    const h = this.el.clientHeight;
    if (w !== this.w || h !== this.h) {
      Object.assign(this, { w, h });
      this.place();
      this.x.set(this.toX);
      this.y.set(this.toY);
      this.moved = -1;
      this.stale = true;
    }
    if (this.moved >= 0) {
      this.moved = still() ? 1e6 : this.moved + ms;
      let going = false;
      for (let i = 0; i < ROWS; i++) {
        const t = smooth((this.moved - ((i * 37) % 420)) / MOVE);
        if (t < 1) going = true;
        this.x[i] = this.fromX[i] + (this.toX[i] - this.fromX[i]) * t;
        this.y[i] = this.fromY[i] + (this.toY[i] - this.fromY[i]) * t - Math.sin(t * Math.PI) * 26;
      }
      if (!going) this.moved = -1;
      this.stale = true;
    }
    const { asked, kept } = this;
    // By the key it opens one drawer. By anything else it goes through all of them.
    const only = asked?.way === kept ? asked.drawer : -1;
    if (asked && this.moved < 0 && this.read < 1) {
      this.read = still() ? 1 : clamp(this.read + ms / (READ * (only < 0 ? DRAWERS * 1.4 : 1)), 0, 1);
      this.stale = true;
    }
    const c = this.stale && w && h ? fit(this.canvas, w, h) : null;
    if (asked && this.stale) this.tell(only);
    this.stale = false;
    if (!c) return;
    c.clearRect(0, 0, w, h);
    c.fillStyle = getComputedStyle(this.canvas).color;
    const size = Math.max(1.6, this.pitch * 0.6);
    const line = this.read * (only < 0 ? w : w / DRAWERS) + (only < 0 ? 0 : (only * w) / DRAWERS);
    const start = only < 0 ? 0 : (only * w) / DRAWERS;
    const alpha = (i: number) => {
      if (!asked || this.moved >= 0) return 0.45;
      if (this.x[i] < start || this.x[i] >= line) return 0.13;
      return IN[asked.way][i] === asked.drawer ? 1 : 0.36;
    };
    for (const a of [0.13, 0.36, 0.45, 1]) {
      c.globalAlpha = a;
      for (let i = 0; i < ROWS; i++) if (alpha(i) === a) c.fillRect(this.x[i], this.y[i], size, size);
    }
    if (asked && this.moved < 0 && this.read < 1) c.fillRect(line, 0, 1.5, h);
    c.globalAlpha = 1;
  }

  private tell(only: number) {
    const { asked, read, kept } = this;
    if (!asked) return;
    const all = held(asked.way, asked.drawer);
    this.onRead(Math.round((only < 0 ? ROWS : held(kept, only)) * read), Math.round(all * read));
  }
}
