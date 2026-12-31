import { clamp, still } from "../building/ticker";
import { grain, sheetOf, txt, type Art, type G } from "./draw";
import { carry } from "./desk";
import { FILES, type FileId, type Spot } from "./files";
import { covers, drawShadow, drawSprite, mat, onto, sprite, type Placed, type Sprite } from "./sprite";
import { Stage, type Listen } from "./stage";

const WIDE: Spot[] = [
  ["logo", 0.63, 0.2, -0.07], ["poster", 0.88, 0.3, 0.06], ["cat", 0.735, 0.44, 0.05], ["invoice", 0.56, 0.72, -0.05],
  ["lemons", 0.9, 0.79, -0.08], ["pool", 0.725, 0.84, 0.05],
];
const TALL: Spot[] = [
  ["logo", 0.27, 0.49, -0.07], ["poster", 0.77, 0.53, 0.06], ["cat", 0.29, 0.69, 0.05], ["invoice", 0.75, 0.8, -0.05],
  ["lemons", 0.27, 0.89, -0.08],
];

const washed = (g: G, color: string, inside: () => void) => {
  g.save();
  g.beginPath();
  inside();
  g.clip();
  g.globalCompositeOperation = "hue";
  g.fillStyle = color;
  g.fillRect(0, 0, 400, 400);
  g.restore();
};
/** A file with something done to it. */
const changed = (id: FileId, then: Art["draw"]): Art => ({
  ...FILES[id],
  draw: (g, w, h) => {
    FILES[id].draw(g, w, h);
    then(g, w, h);
  },
});
/** What changing a file does to it. */
const CHANGED: Partial<Record<FileId, Art>> = {
  logo: { ...FILES.logo, draw: (g, w, h) => FILES.logo.draw(g, w, h, "#6a45d6") },
  poster: { ...FILES.poster, draw: (g, w, h) => FILES.poster.draw(g, w, h, "#ffd43b") },
  cat: changed("cat", (g, w, h) => {
    g.translate(w * 0.5, h * 0.55);
    g.fillStyle = "#0b0a0e";
    g.strokeStyle = "#fff";
    g.lineWidth = 2;
    g.fillRect(-10, -14, 20, 6);
    for (const x of [-61, 7]) {
      g.beginPath();
      g.roundRect(x, -18, 54, 36, [6, 6, 18, 18]);
      g.fill();
      g.stroke();
    }
    g.fillStyle = "rgba(255,255,255,.75)";
    for (const x of [-34, 34]) {
      g.beginPath();
      for (const [a, b] of [[-14, -12], [-4, -12], [-14, 8], [-20, 2]]) g.lineTo(x + a, b);
      g.fill();
    }
  }),
  invoice: changed("invoice", (g, w, h) => {
    g.translate(w * 0.5, h * 0.52);
    g.rotate(-0.28);
    g.strokeStyle = "#0f9a6e";
    g.lineWidth = 5;
    g.strokeRect(-62, -28, 124, 54);
    txt(g, "PAID", 0, 14, 42, { w: 750, c: "#0f9a6e", a: "center" });
  }),
  lemons: changed("lemons", (g, w, h) => washed(g, "#4fbf2b", () => g.rect(8, 8, w - 16, h - 32))),
  pool: changed("pool", (g, w, h) => washed(g, "#b14be0", () => g.rect(8, 8, w - 16, h - 32))),
};

/** A file that's been taken up onto the sheet. */
interface Lifted extends Placed {
  sp: Sprite;
  vx: number;
  vy: number;
  vr: number;
  z: number;
  up: number;
  pop: number;
  alt: boolean;
  moved: boolean;
}
interface Shared extends Placed {
  id: FileId;
  sp: Sprite;
  alt: Sprite;
  on: Lifted | null;
}

/** A bucket and a branch of it: tracing paper over a desk. What you change is on the paper, and the desk stays as it was. */
export class Branch extends Stage {
  private tall = false;
  private files: Shared[] = [];
  private desk: HTMLCanvasElement | null = null;
  /** The desk as it looks through the paper. */
  private mist: HTMLCanvasElement | null = null;
  private paper: HTMLCanvasElement | null = null;
  private box = { x: 0, y: 0, w: 1, h: 1 };
  /** Where the sheet is, against lying straight. */
  private readonly shift = { x: 0, y: 0, r: 0, vx: 0, vy: 0, toX: 0, toY: 0 };
  private away = false;
  private arrived = false;
  private pull: { x: number; y: number; sx: number; sy: number; last: number; v: number } | null = null;
  private held: { f: Shared; hand: { x: number; y: number; gx: number; gy: number } } | null = null;
  private press: { f: Shared; x: number; y: number; id: number } | null = null;
  private hot: Shared | null = null;
  private z = 0;
  private step = 0;
  private aloneAt = 3;

  constructor(
    canvas: HTMLCanvasElement,
    /** How many files there are, and how many of them the branch changed. */
    private readonly count: (all: number, changed: number) => void,
    private readonly gone: (away: boolean) => void,
  ) {
    super(canvas, 1.75);
  }

  protected build() {
    const { W, H, D, look } = this;
    const tall = (this.tall = W < 820);
    const S = tall ? clamp(W / 390, 0.8, 1.7) * 0.6 : clamp(Math.sqrt((W * H) / (1440 * 836)), 0.62, 1.6);
    const was = new Map(this.files.map((f) => [f.id, f.on]));
    this.files = (tall ? TALL : WIDE).map(([id, u, v, r]) => {
      const x = u * W;
      const y = v * H;
      const sp = sprite(FILES[id], S, D);
      const on = was.get(id);
      return { id, x, y, r, sp, alt: sprite(CHANGED[id] ?? FILES[id], S, D), on: on ? { ...on, sp, x: x + 14, y: y + 10, r: r + 0.05 } : null };
    });
    this.held = this.pull = this.press = this.hot = null;
    const box = (this.box = tall ? { x: 12, y: 14, w: W - 24, h: H - 28 } : { x: W * 0.03, y: H * 0.055, w: W * 0.94, h: H * 0.89 });

    const px = tall ? Math.min(W * 0.106, 66) : Math.min(W * 0.062, H * 0.115);
    const tx = tall ? Math.max(32, W * 0.07) : W * 0.075;
    const ty = tall ? 48 + (W - 390) * 0.07 + px * 0.76 : H * 0.23;
    const [desk, d] = sheetOf(W * D, H * D);
    this.desk = desk;
    if (d) {
      d.scale(D, D);
      d.drawImage(mat(W, H, D, tall ? S * 1.4 : S, look), 0, 0, W, H);
      for (const f of this.files) {
        drawShadow(d, f.sp, f.x, f.y, f.r, 1, 0, 0.42);
        drawSprite(d, f.sp, f.x, f.y, f.r, 1);
      }
      // Halved until it's soft.
      this.mist = desk;
      for (let w = W * D; w > W / 3.2; ) {
        w /= 2;
        const [half, q] = sheetOf(w, (w * H) / W);
        if (!q) break;
        q.imageSmoothingQuality = "high";
        q.drawImage(this.mist, 0, 0, half.width, half.height);
        this.mist = half;
      }
      // Only seen once the sheet is out of the way.
      ["Nobody touched", "anything down", "here."].forEach((s, i) => txt(d, s, tx, ty + i * px * 0.98, px, { w: 680, c: look.fg, ls: -0.055 }));
    }
    const [sheet, g] = sheetOf(box.w * D, box.h * D);
    this.paper = sheet;
    if (g) {
      g.scale(D, D);
      g.fillStyle = look.dark ? "rgba(34,34,34,.76)" : "rgba(255,255,255,.76)";
      g.fillRect(0, 0, box.w, box.h);
      const rough = grain(g);
      if (rough) {
        g.globalAlpha = 0.3;
        g.fillStyle = rough;
        g.fillRect(0, 0, box.w, box.h);
        g.globalAlpha = 1;
      }
      const x = tx - box.x;
      const y = ty - box.y;
      ["This sheet is", "a branch. Change", "what you like."].forEach((s, i) => txt(g, s, x, y + i * px * 0.98, px, { w: 680, c: look.fg, ls: -0.055 }));
      const small = tall ? clamp(W * 0.023, 14.5, 17) : clamp(W * 0.0125, 15, 18);
      const says = tall
        ? ["Drag a file, or tap one to change it.", "The bucket underneath stays as it is,", "and nothing was copied to make this."]
        : ["Drag a file, or click one to change it. The bucket", "underneath stays as it is, and nothing was copied", "to make this one."];
      says.forEach((s, i) => txt(g, s, x + 2, y + px * 2.08 + small * 1.9 + i * small * 1.45, small, { w: 450, c: look.fg, ls: -0.012 }));
    }
    const { shift } = this;
    if (still()) this.arrived = true;
    if (!this.arrived) Object.assign(shift, { x: W * 1.05, y: -30, r: 0.08, toX: W * 1.05, toY: -30 });
    if (this.away) shift.toX = this.awayX;
  }

  protected ready() {
    // A still has some of it changed already.
    if (still()) for (const f of [this.files[0], this.files[2]]) this.edit(f);
    this.tally();
  }

  private get awayX() {
    return this.W * (this.tall ? 0.86 : 0.83);
  }
  private tally() {
    this.count(this.files.length, this.files.filter((f) => f.on).length);
  }

  // ── the sheet and what's on it ──

  private get middle() {
    const { box } = this;
    return { x: box.x + box.w / 2, y: box.y + box.h / 2 };
  }
  private toSheet(x: number, y: number): [number, number] {
    const { shift, middle } = this;
    const [a, b] = onto({ x: middle.x + shift.x, y: middle.y + shift.y, r: shift.r }, x, y);
    return [a + middle.x, b + middle.y];
  }
  private onSheet(x: number, y: number) {
    const { box } = this;
    const [a, b] = this.toSheet(x, y);
    return a > box.x && a < box.x + box.w && b > box.y && b < box.y + box.h;
  }
  private pick(x: number, y: number): Shared | null {
    if (!this.onSheet(x, y)) return null;
    const [a, b] = this.toSheet(x, y);
    const lifted = this.files.filter((f) => f.on).sort((p, q) => q.on!.z - p.on!.z);
    for (const f of lifted) if (covers(f.on!.alt ? f.alt : f.sp, f.on!, a, b)) return f;
    if (Math.hypot(this.shift.x, this.shift.y) > 40) return null;
    return [...this.files].reverse().find((f) => !f.on && covers(f.sp, f, a, b)) ?? null;
  }
  private lift(f: Shared): Lifted {
    f.on ??= { x: f.x, y: f.y, r: f.r, sp: f.sp, vx: 0, vy: 0, vr: 0, z: 0, up: 0, pop: 0, alt: false, moved: false };
    f.on.z = ++this.z;
    this.tally();
    this.change();
    return f.on;
  }
  private edit(f: Shared) {
    const o = this.lift(f);
    o.alt = !o.alt;
    if (still()) {
      if (!o.moved) Object.assign(o, { x: o.x + 16, y: o.y + 12, r: o.r + 0.05 });
    } else {
      o.pop = 1;
      if (!o.moved) Object.assign(o, { vx: 60, vy: 44, vr: 0.35 });
    }
    o.moved = true;
  }
  private slide(away: boolean) {
    this.away = away;
    this.shift.toX = away ? this.awayX : 0;
    this.shift.toY = away ? -this.H * 0.03 : 0;
    this.gone(away);
    this.change();
  }

  // ── what the page's own buttons do ──

  toggle() {
    if (!this.open) return;
    this.touched = this.arrived = true;
    this.slide(!this.away);
  }
  changeOne() {
    if (!this.open) return;
    this.touched = this.arrived = true;
    this.slide(false);
    this.edit(this.files.find((f) => !f.on) ?? this.files[this.z % this.files.length]);
  }

  // ── frames ──

  protected tick(dt: number) {
    const { W, shift, box, held } = this;
    if (!this.arrived && this.full) {
      this.arrived = true;
      this.slide(false);
    }
    if (!this.pull) {
      if (still()) Object.assign(shift, { x: shift.toX, y: shift.toY, vx: 0, vy: 0 });
      shift.vx += ((shift.toX - shift.x) * 46 - shift.vx * 12.5) * dt;
      shift.vy += ((shift.toY - shift.y) * 46 - shift.vy * 12.5) * dt;
      shift.x += shift.vx * dt;
      shift.y += shift.vy * dt;
    }
    const lean = (shift.x / W) * 0.045 - shift.r;
    if (Math.abs(lean) > 0.0002) {
      shift.r += still() ? lean : lean * Math.min(1, dt * 8);
      this.dirty = true;
    }
    if (Math.abs(shift.vx) + Math.abs(shift.vy) > 0.6 || this.pull) this.dirty = true;
    for (const f of this.files) {
      const o = f.on;
      if (!o) continue;
      if (held?.f === f) {
        carry(o, held.hand, dt, 0.5);
        this.dirty = true;
      } else {
        const v = Math.hypot(o.vx, o.vy);
        if (v > 2 || Math.abs(o.vr) > 0.02) {
          const slow = Math.max(0, v - (950 * Math.min(1, v / 200 + 0.12) + v * 1.7) * dt);
          if (v) {
            o.vx *= slow / v;
            o.vy *= slow / v;
          }
          o.vr *= 1 - Math.min(1, dt * 6);
          o.x = clamp(o.x + o.vx * dt, box.x + 20, box.x + box.w - 20);
          o.y = clamp(o.y + o.vy * dt, box.y + 20, box.y + box.h - 20);
          o.r += o.vr * dt;
          this.dirty = true;
        }
      }
      const up = held?.f === f ? 1 : 0;
      if (Math.abs(o.up - up) > 0.01) {
        o.up = still() ? up : o.up + (up - o.up) * Math.min(1, dt * 16);
        this.dirty = true;
      }
      if (o.pop > 0) {
        o.pop = Math.max(0, o.pop - dt * 3.4);
        this.dirty = true;
      }
    }
    this.playAlone();
  }
  /** Changes two files, then slides the sheet away to show what's under it, and back. */
  private playAlone() {
    const { clock } = this;
    if (!this.alone) this.aloneAt = Math.max(this.aloneAt, clock + 2.4);
    if (clock < this.aloneAt || this.step > 4 || this.pull || this.held) return;
    const of = (id: FileId) => this.files.find((f) => f.id === id)!;
    [() => this.edit(of("logo")), () => this.edit(of("cat")), () => this.slide(true), () => this.slide(false), () => this.edit(of("invoice"))][this.step]();
    this.aloneAt = clock + (this.step === 2 ? 3.4 : 2);
    this.step++;
  }

  protected draw(g: G) {
    const { W, H, D, box, shift, middle, tall, hot } = this;
    g.setTransform(D, 0, 0, D, 0, 0);
    if (this.desk) g.drawImage(this.desk, 0, 0, W, H);
    const cx = middle.x + shift.x;
    const cy = middle.y + shift.y;
    const { w, h } = box;
    g.save();
    g.translate(cx, cy);
    g.rotate(shift.r);
    // The sheet's shadow, around it only: you see through the sheet itself.
    g.save();
    g.beginPath();
    g.rect(-W * 3, -H * 3, W * 6, H * 6);
    g.rect(-w / 2, -h / 2, w, h);
    g.clip("evenodd");
    g.shadowColor = "rgba(0,0,0,.3)";
    g.shadowBlur = 34 * D;
    g.shadowOffsetY = 12 * D;
    g.fillStyle = "#fff";
    g.fillRect(-w / 2, -h / 2, w, h);
    g.restore();
    g.beginPath();
    g.rect(-w / 2, -h / 2, w, h);
    g.clip();
    g.save();
    g.rotate(-shift.r);
    g.translate(-cx, -cy);
    g.imageSmoothingQuality = "high";
    if (this.mist) g.drawImage(this.mist, 0, 0, W, H);
    g.restore();
    if (this.paper) g.drawImage(this.paper, -w / 2, -h / 2, w, h);
    g.lineWidth = 1;
    g.strokeStyle = this.look.line2;
    g.strokeRect(-w / 2 + 0.5, -h / 2 + 0.5, w - 1, h - 1);
    g.translate(-middle.x, -middle.y);
    if (hot && !hot.on && !this.held) {
      g.save();
      g.translate(hot.x, hot.y);
      g.rotate(hot.r);
      g.lineWidth = 2;
      g.strokeStyle = this.look.fg;
      g.setLineDash([5, 5]);
      g.strokeRect(-hot.sp.w / 2, -hot.sp.h / 2, hot.sp.w, hot.sp.h);
      g.restore();
    }
    for (const f of this.files.filter((f) => f.on).sort((a, b) => a.on!.z - b.on!.z)) {
      const o = f.on!;
      const sp = o.alt ? f.alt : f.sp;
      drawShadow(g, sp, o.x, o.y, o.r, 1, o.up, 0.46);
      drawSprite(g, sp, o.x, o.y, o.r, 1 + o.up * 0.045 + Math.sin(o.pop * Math.PI) * 0.07);
    }
    g.restore();
    // Two bits of tape hold it at the top.
    const [tw, th] = tall ? [52, 18] : [92, 28];
    for (const side of [-1, 1]) {
      g.save();
      g.translate(cx, cy);
      g.rotate(shift.r);
      g.translate(side * (w / 2 - (tall ? 46 : 90)), -h / 2);
      g.rotate(side * 0.06);
      g.fillStyle = this.look.dark ? "rgba(120,120,120,.55)" : "rgba(160,160,160,.55)";
      g.fillRect(-tw / 2, -th / 2, tw, th);
      g.restore();
    }
  }

  // ── input ──

  protected listen(on: Listen) {
    const { canvas, shift } = this;
    const take = (p: { f: Shared; x: number; y: number }) => {
      const [x, y] = this.toSheet(p.x, p.y);
      const [gx, gy] = onto(p.f.on ?? p.f, x, y);
      this.lift(p.f).moved = true;
      this.held = { f: p.f, hand: { x, y, gx, gy } };
    };
    on("pointerdown", (e) => {
      if (e.button) return;
      const [x, y] = this.at(e);
      this.touched = true;
      const f = this.pick(x, y);
      if (f) this.press = { f, x, y, id: e.pointerId };
      else if (this.onSheet(x, y)) this.pull = { x, y, sx: shift.x, sy: shift.y, last: x, v: 0 };
      else return;
      if (e.pointerType === "touch" && f) return;
      canvas.setPointerCapture(e.pointerId);
      canvas.style.cursor = "grabbing";
    });
    on("pointermove", (e) => {
      const [x, y] = this.at(e);
      const { press, pull } = this;
      if (press && !this.held && Math.hypot(x - press.x, y - press.y) > 5) {
        take(press);
        canvas.setPointerCapture(press.id);
      }
      if (this.held) {
        [this.held.hand.x, this.held.hand.y] = this.toSheet(x, y);
        this.change();
      } else if (pull) {
        pull.v = pull.v * 0.6 + (x - pull.last) * 0.4;
        pull.last = x;
        Object.assign(shift, { x: pull.sx + x - pull.x, y: pull.sy + (y - pull.y) * 0.5, vx: pull.v * 60 });
        this.change();
      } else if (e.pointerType === "mouse" && !press) {
        const hot = this.pick(x, y);
        canvas.style.cursor = hot ? "pointer" : this.onSheet(x, y) ? "grab" : "default";
        if (hot === this.hot) return;
        this.hot = hot;
        this.change();
      }
    });
    const up = (e: PointerEvent) => {
      const { press, pull, held } = this;
      this.press = this.pull = this.held = null;
      canvas.style.cursor = "grab";
      if (press && !held && e.type === "pointerup") this.edit(press.f);
      if (pull) {
        const { W } = this;
        this.slide(this.away ? shift.x > W * 0.6 && pull.v > -4 : Math.abs(shift.x) > W * 0.28 || pull.v > 12);
      }
      this.change();
    };
    on("pointerup", up);
    on("pointercancel", up);
    on("pointerleave", () => {
      this.hot = null;
      this.change();
    });
  }
}
