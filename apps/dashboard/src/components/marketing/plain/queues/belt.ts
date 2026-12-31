import { Head } from "../../building/head";
import { clamp, fit, lerp, play, pointer, still } from "../../building/ticker";
import { Shift, type Parcel } from "./shift";

const INKS = ["--fg", "--bg", "--muted", "--subtle", "--line-2", "--panel", "--panel-2"] as const;
type Ink = Record<(typeof INKS)[number], string>;
/** Where something is drawn, and how high it's still flying. */
type Spot = { x: number; y: number; hop: number };

/** The columns the bots' places and their buttons share: this wide together (queues.css). */
const PLACES = 900;
/** The room under the floor and the belt's height over it, in heads. The count sits between the two (queues.css). */
const PLACE = 1.16;
const HIGH = 0.95;

/** The belt with what's waiting, the bots carrying it off one by one, and under the floor the places of those gone home. */
export class Belt {
  readonly shift = new Shift();
  tell: () => void = () => {};
  private readonly heads = this.shift.workers.map(({ bot }) => new Head(bot.seed, bot.color, "done"));
  private readonly bots: Spot[] = [];
  private readonly parcels = new Map<Parcel, Spot>();
  private gone: { parcel: Parcel; spot: Spot }[] = [];
  private inks: Ink | null = null;
  private font = "";
  private ran = 0;
  private width = 0;
  private size = 0;
  private readonly stopPlaying: () => void;

  constructor(private readonly el: HTMLElement, private readonly canvas: HTMLCanvasElement) {
    if (still()) this.shift.settle();
    this.stopPlaying = play(el, (now, dt) => this.frame(now, dt));
  }
  stop() {
    this.stopPlaying();
  }
  recolour() {
    this.inks = null;
  }
  hit(clientX: number, clientY: number) {
    const r = this.canvas.getBoundingClientRect();
    return this.bots.findIndex(({ x, y }) => Math.hypot(clientX - r.left - x, clientY - r.top - y) < this.size * 0.6);
  }

  private box(c: CanvasRenderingContext2D, ink: Ink, { job, tries, id }: Parcel, x: number, y: number, w: number, tilt = 0) {
    const h = w * 0.7;
    const d = w * 0.16;
    c.save();
    c.translate(x, y - h / 2);
    c.rotate(tilt + ((id % 3) - 1) * 0.012);
    c.lineJoin = "round";
    c.lineWidth = 1.5;
    c.strokeStyle = ink["--bg"];
    const face = (points: number[], alpha: number) => {
      c.beginPath();
      for (let i = 0; i < points.length; i += 2) c.lineTo(points[i], points[i + 1]);
      c.closePath();
      c.fillStyle = ink["--bg"];
      c.fill();
      c.globalAlpha = alpha;
      c.fillStyle = ink["--fg"];
      c.fill();
      c.globalAlpha = 1;
      c.stroke();
    };
    const [l, r, t, b] = [-w / 2, w / 2, -h / 2, h / 2];
    face([l, t, l + d, t - d * 0.8, r + d, t - d * 0.8, r, t], 0.72);
    face([r, t, r + d, t - d * 0.8, r + d, b - d * 0.8, r, b], 0.5);
    face([l, t, r, t, r, b, l, b], 1);
    // The tape, over the top and a little down the front.
    c.globalAlpha = 0.16;
    c.fillStyle = ink["--bg"];
    c.fillRect(-w * (tries > 1 ? 0.34 : 0.08), t, w * 0.16, h * 0.2);
    c.globalAlpha = 1;
    const px = clamp(w * 0.15, 10.5, 17);
    c.font = `600 ${px}px ${this.font}`;
    c.textAlign = "left";
    c.textBaseline = "alphabetic";
    const [first, second] = job.split(" ");
    c.fillText(first, l + w * 0.09, b - w * 0.1 - px * 1.1);
    c.fillText(second, l + w * 0.09, b - w * 0.1);
    if (tries > 1) {
      c.font = `600 ${px}px ${this.font}`;
      c.textAlign = "right";
      c.fillText(tries === 2 ? "2nd try" : tries === 3 ? "3rd try" : `${tries}th try`, r - w * 0.09, t + w * 0.1 + px * 0.8);
    }
    c.restore();
  }

  private frame(now: number, dt: number) {
    const w = this.el.clientWidth;
    const h = this.el.clientHeight;
    const c = w && h ? fit(this.canvas, w, h) : null;
    const { shift } = this;
    const calm = still();
    if (!calm) shift.step(dt);
    this.tell();
    if (!c) return;
    if (!this.inks) {
      const style = getComputedStyle(this.canvas);
      this.inks = Object.fromEntries(INKS.map((k) => [k, style.getPropertyValue(k)])) as Ink;
      this.font = style.fontFamily;
    }
    const ink = this.inks;
    const moved = this.width !== w;
    this.width = w;
    const small = w < 640;
    const size = (this.size = small ? 62 : clamp(w * 0.083, 80, 132));
    const pw = small ? 66 : clamp(w * 0.088, 88, 142);
    const place = size * PLACE;
    const floor = h - place;
    const end = w * (small ? 0.42 : 0.4);
    const wall = w * (small ? 0.8 : 0.86);
    const top = floor - size * HIGH;
    const near = 1 - Math.exp(-dt * 9);
    const ease = (s: Spot, x: number, y: number, by = near) => {
      const k = calm || moved ? 1 : by;
      s.x = lerp(s.x, x, k);
      s.y = lerp(s.y, y, k);
      s.hop = calm ? 0 : Math.max(0, s.hop - dt * 1.7);
    };
    c.clearRect(0, 0, w, h);

    // The floor, and under it a place for everybody who's home.
    c.fillStyle = ink["--line-2"];
    c.fillRect(0, floor, w, 1);
    const wide = Math.min(w - 40, PLACES) / 3;
    const home = (i: number) => w / 2 + (i - 1) * wide;
    shift.workers.forEach((_, i) => {
      c.fillStyle = ink["--panel-2"];
      c.strokeStyle = ink["--line-2"];
      c.beginPath();
      c.ellipse(home(i), h - size * 0.17, size * 0.72, size * 0.14, 0, 0, 7);
      c.fill();
      c.stroke();
    });

    // Where everybody is. Parcels follow whoever carries them.
    shift.workers.forEach((one, i) => {
      const x = one.home ? home(i) : end + size * 0.62 + one.x * (wall - end - size * 1.12);
      const walks = !one.home && !calm && (one.parcel ? one.lifts <= 0 : one.x % 0.17 > 0.002);
      const y = one.home ? h - size * 0.58 : floor - size * 0.48 - (walks ? Math.abs(Math.sin(now / 130 + i)) * size * 0.07 : 0);
      const s = (this.bots[i] ??= { x, y, hop: 0 });
      ease(s, x, y, one.home || Math.abs(s.y - y) > size * 0.3 ? near : 1 - Math.exp(-dt * 26));
    });
    const put = (p: Parcel, x: number, y: number, by?: number) => {
      let s = this.parcels.get(p);
      if (!s) this.parcels.set(p, (s = { x: moved || calm ? x : Math.min(x, -pw), y, hop: 0 }));
      ease(s, x, y, by);
    };
    let slides = 0;
    shift.waiting.forEach((p, i) => {
      const x = end - pw * 0.62 - i * pw * 1.2;
      const was = this.parcels.get(p)?.x ?? x;
      put(p, x, top, 1 - Math.exp(-dt * 6));
      if (!i || p.tries === 0) slides = Math.max(slides, (this.parcels.get(p)!.x - was) / pw);
    });
    this.ran += calm ? 0 : slides;
    for (const [i, one] of shift.workers.entries()) if (one.parcel) put(one.parcel, this.bots[i].x, this.bots[i].y - size * 0.46, 1 - Math.exp(-dt * (one.lifts > 0 ? 13 : 40)));
    for (const p of shift.finished) this.gone.push({ parcel: p, spot: this.parcels.get(p)! });
    this.gone = this.gone.filter(({ spot }) => spot && spot.x < wall + pw);

    // The belt.
    const r = size * 0.13;
    c.strokeStyle = ink["--subtle"];
    c.lineWidth = 1.5;
    c.beginPath();
    c.moveTo(0, top + 1);
    c.lineTo(end - r, top + 1);
    c.arc(end - r, top + 1 + r, r, -Math.PI / 2, Math.PI / 2);
    c.lineTo(0, top + 1 + r * 2);
    c.stroke();
    for (let x = end - r; x > -r; x -= r * 2.9) {
      const a = this.ran * 4.6;
      c.beginPath();
      c.arc(x, top + 1 + r, r * 0.68, 0, 7);
      c.moveTo(x - Math.cos(a) * r * 0.6, top + 1 + r - Math.sin(a) * r * 0.6);
      c.lineTo(x + Math.cos(a) * r * 0.6, top + 1 + r + Math.sin(a) * r * 0.6);
      c.stroke();
    }
    c.fillStyle = ink["--line-2"];
    c.fillRect(end - r * 2, top + r * 2 + 2, 2, floor - top - r * 2 - 2);

    for (let i = shift.waiting.length - 1; i >= 0; i--) {
      const s = this.parcels.get(shift.waiting[i])!;
      if (s.x > -pw && s.x <= end) this.box(c, ink, shift.waiting[i], s.x, s.y, pw);
    }
    for (const g of this.gone) {
      g.spot.x += dt * w * 0.32;
      this.box(c, ink, g.parcel, g.spot.x, g.spot.y, pw);
    }

    const frame = this.canvas.getBoundingClientRect();
    // Those walking back go behind those with something on their head.
    const order = [...shift.workers.keys()].sort((a, b) => Number(!!shift.workers[a].parcel) - Number(!!shift.workers[b].parcel));
    for (const i of order) {
      const one = shift.workers[i];
      const s = this.bots[i];
      const head = this.heads[i];
      head.set(one.home ? "asleep" : one.parcel ? "running" : "done");
      if (pointer.x !== null && pointer.y !== null) head.sense(pointer.x - frame.left - s.x, pointer.y - frame.top - s.y, size);
      else head.sense(null);
      head.step(now, dt);
      const lean = one.home || calm ? 0 : Math.sin(now / 130 + i) * 0.045;
      if (one.parcel) {
        const at = this.parcels.get(one.parcel)!;
        this.box(c, ink, one.parcel, at.x, at.y, pw * 0.94, lean * 0.7);
      }
      c.save();
      c.translate(s.x, s.y);
      c.rotate(lean);
      head.draw(c, 0, 0, size);
      c.restore();
      if (!one.home || s.y < floor) continue;
      c.fillStyle = ink["--fg"];
      c.textAlign = "left";
      for (let k = 0; k < 3; k++) {
        const t = calm ? 0.3 + k * 0.2 : (now / 2400 + k / 3) % 1;
        c.globalAlpha = Math.sin(t * Math.PI);
        c.font = `${size * (0.15 + k * 0.035)}px ${this.font}`;
        c.fillText("z", s.x + size * (0.45 + t * 0.35), s.y - size * (0.1 + t * 0.4));
      }
      c.globalAlpha = 1;
    }
    // One that came back lies over everybody until it's on the belt again.
    for (const p of shift.waiting) {
      const s = this.parcels.get(p)!;
      if (s.x > end) this.box(c, ink, p, s.x, s.y, pw, clamp((s.x - end) / w, 0, 0.3));
    }

    // The wall that done jobs go behind.
    c.fillStyle = ink["--panel"];
    c.fillRect(wall, 0, w - wall, floor);
    c.fillStyle = ink["--line-2"];
    c.fillRect(wall, 0, 1, floor);

    for (const p of this.parcels.keys()) if (!shift.waiting.includes(p) && !shift.workers.some((o) => o.parcel === p) && !this.gone.some((g) => g.parcel === p)) this.parcels.delete(p);
  }
}
