import { clamp } from "../building/ticker";

/**
 * A small rigid body solver for the first screen's blocks: boxes only, contacts by clipping one
 * box's edge against the other's, and impulses that start from the last step's.
 */

export class Body {
  private static made = 0;
  readonly id = ++Body.made;
  x = 0;
  y = 0;
  angle = 0;
  vx = 0;
  vy = 0;
  spin = 0;
  w = 0;
  h = 0;
  mass = 0;
  /** One over the mass and over the moment of inertia: 0 for what nothing can move. */
  im = 0;
  ii = 0;

  constructor(w: number, h: number) {
    this.resize(w, h);
    this.loosen();
  }
  resize(w: number, h: number) {
    this.w = w;
    this.h = h;
    this.mass = (w * h) / 1e4;
  }
  loosen() {
    this.im = 1 / this.mass;
    this.ii = 12 / (this.mass * (this.w * this.w + this.h * this.h));
  }
  fix() {
    this.im = this.ii = this.vx = this.vy = this.spin = 0;
  }
  /** Where a point of the page is on this box, from its middle. */
  local(x: number, y: number): [number, number] {
    const c = Math.cos(this.angle);
    const s = Math.sin(this.angle);
    return [c * (x - this.x) + s * (y - this.y), -s * (x - this.x) + c * (y - this.y)];
  }
  has(x: number, y: number) {
    const [lx, ly] = this.local(x, y);
    return Math.abs(lx) < this.w / 2 && Math.abs(ly) < this.h / 2;
  }
}

interface Point {
  x: number;
  y: number;
  id: number;
}
interface Contact extends Point {
  nx: number;
  ny: number;
  depth: number;
  /** The impulses so far, along the normal and across it. */
  pn: number;
  pt: number;
  /** One over the mass the contact feels, along the normal and across it. */
  mn: number;
  mt: number;
  push: number;
}
interface Pair {
  a: Body;
  b: Body;
  contacts: Contact[];
}

/** The corners of `b`'s side that faces against the normal. */
function facing(b: Body, c: number, s: number, nx: number, ny: number): Point[] {
  const hx = b.w / 2;
  const hy = b.h / 2;
  const x = -(c * nx + s * ny);
  const y = -(-s * nx + c * ny);
  const side =
    Math.abs(x) > Math.abs(y)
      ? x > 0 ? [[hx, -hy, 1], [hx, hy, 2]] : [[-hx, hy, 3], [-hx, -hy, 4]]
      : y > 0 ? [[hx, hy, 2], [-hx, hy, 3]] : [[-hx, -hy, 4], [hx, -hy, 1]];
  return side.map(([px, py, id]) => ({ x: b.x + c * px - s * py, y: b.y + s * px + c * py, id }));
}

/** What's left of a side below a line. */
function clip([p, q]: Point[], nx: number, ny: number, offset: number, edge: number): Point[] {
  const dp = nx * p.x + ny * p.y - offset;
  const dq = nx * q.x + ny * q.y - offset;
  const left: Point[] = [];
  if (dp <= 0) left.push(p);
  if (dq <= 0) left.push(q);
  if (dp * dq < 0) {
    const t = dp / (dp - dq);
    left.push({ x: p.x + t * (q.x - p.x), y: p.y + t * (q.y - p.y), id: (dp > 0 ? p.id : q.id) + edge * 8 });
  }
  return left;
}

function touch(a: Body, b: Body): Contact[] {
  const [ca, sa, cb, sb] = [Math.cos(a.angle), Math.sin(a.angle), Math.cos(b.angle), Math.sin(b.angle)];
  const [ahx, ahy, bhx, bhy] = [a.w / 2, a.h / 2, b.w / 2, b.h / 2];
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const [dax, day, dbx, dby] = [ca * dx + sa * dy, -sa * dx + ca * dy, cb * dx + sb * dy, -sb * dx + cb * dy];
  const along = Math.abs(ca * cb + sa * sb);
  const across = Math.abs(sa * cb - ca * sb);
  // How far apart they are along each box's own two axes: apart on one is apart.
  const gaps = [
    Math.abs(dax) - ahx - (along * bhx + across * bhy),
    Math.abs(day) - ahy - (across * bhx + along * bhy),
    Math.abs(dbx) - bhx - (along * ahx + across * ahy),
    Math.abs(dby) - bhy - (across * ahx + along * ahy),
  ];
  if (gaps.some((g) => g > 0)) return [];
  const normals = [
    dax > 0 ? [ca, sa] : [-ca, -sa],
    day > 0 ? [-sa, ca] : [sa, -ca],
    dbx > 0 ? [cb, sb] : [-cb, -sb],
    dby > 0 ? [-sb, cb] : [sb, -cb],
  ];
  // The axis they overlap least on, staying with an earlier one unless the next is clearly better.
  let axis = 0;
  [0, ahy, bhx, bhy].forEach((size, i) => {
    if (i && gaps[i] > 0.95 * gaps[axis] + 0.01 * size) axis = i;
  });
  const [nx, ny] = normals[axis];
  const flip = axis > 1;
  const [ref, other] = flip ? [b, a] : [a, b];
  const [c, s] = flip ? [cb, sb] : [ca, sa];
  const [fx, fy] = flip ? [-nx, -ny] : [nx, ny];
  const ends = axis % 2 === 0;
  const front = ref.x * fx + ref.y * fy + (ends ? ref.w : ref.h) / 2;
  const [tx, ty] = ends ? [-s, c] : [c, s];
  const middle = ref.x * tx + ref.y * ty;
  const reach = (ends ? ref.h : ref.w) / 2;
  let side = facing(other, flip ? ca : cb, flip ? sa : sb, fx, fy);
  side = clip(side, -tx, -ty, reach - middle, 1);
  if (side.length < 2) return [];
  side = clip(side, tx, ty, reach + middle, 2);
  if (side.length < 2) return [];
  return side.flatMap((p) => {
    const depth = fx * p.x + fy * p.y - front;
    if (depth > 0) return [];
    return [{ x: p.x - (flip ? 0 : depth * fx), y: p.y - (flip ? 0 : depth * fy), id: p.id + axis * 64, nx, ny, depth, pn: 0, pt: 0, mn: 0, mt: 0, push: 0 }];
  });
}

/** `b`'s speed against `a`'s at a contact. */
function speed({ a, b }: Pair, p: Contact): [number, number] {
  return [b.vx - b.spin * (p.y - b.y) - a.vx + a.spin * (p.y - a.y), b.vy + b.spin * (p.x - b.x) - a.vy - a.spin * (p.x - a.x)];
}
function push({ a, b }: Pair, p: Contact, x: number, y: number) {
  a.vx -= a.im * x;
  a.vy -= a.im * y;
  a.spin -= a.ii * ((p.x - a.x) * y - (p.y - a.y) * x);
  b.vx += b.im * x;
  b.vy += b.im * y;
  b.spin += b.ii * ((p.x - b.x) * y - (p.y - b.y) * x);
}

const FRICTION = 0.62;
const ROUNDS = 14;

export class World {
  private pairs = new Map<string, Pair>();

  /** Moves everything on by `dt`, and answers who touches whom. */
  step(bodies: Body[], dt: number, gravity: number): Iterable<Pair> {
    const pairs = new Map<string, Pair>();
    bodies.forEach((a, i) => {
      for (const b of bodies.slice(i + 1)) {
        if (!a.im && !b.im) continue;
        const near = (a.w + a.h + b.w + b.h) / 2;
        if (Math.abs(a.x - b.x) > near || Math.abs(a.y - b.y) > near) continue;
        const contacts = touch(a, b);
        if (!contacts.length) continue;
        const key = `${a.id} ${b.id}`;
        const before = this.pairs.get(key);
        for (const p of contacts) {
          const same = before?.contacts.find((q) => q.id === p.id);
          if (same) Object.assign(p, { pn: same.pn, pt: same.pt });
        }
        pairs.set(key, { a, b, contacts });
      }
    });
    this.pairs = pairs;

    for (const b of bodies) if (b.im) b.vy += gravity * dt;
    for (const pair of pairs.values()) {
      const { a, b } = pair;
      for (const p of pair.contacts) {
        const [ax, ay, bx, by] = [p.x - a.x, p.y - a.y, p.x - b.x, p.y - b.y];
        const felt = (nx: number, ny: number) => 1 / (a.im + b.im + a.ii * (ax * ny - ay * nx) ** 2 + b.ii * (bx * ny - by * nx) ** 2);
        p.mn = felt(p.nx, p.ny);
        p.mt = felt(p.ny, -p.nx);
        p.push = (-0.18 / dt) * Math.min(0, p.depth + 0.6);
        push(pair, p, p.pn * p.nx + p.pt * p.ny, p.pn * p.ny - p.pt * p.nx);
      }
    }
    for (let i = 0; i < ROUNDS; i++) {
      for (const pair of pairs.values()) {
        for (const p of pair.contacts) {
          let [vx, vy] = speed(pair, p);
          const pn = Math.max(p.pn + p.mn * (p.push - vx * p.nx - vy * p.ny), 0);
          push(pair, p, (pn - p.pn) * p.nx, (pn - p.pn) * p.ny);
          p.pn = pn;
          [vx, vy] = speed(pair, p);
          const pt = clamp(p.pt - p.mt * (vx * p.ny - vy * p.nx), -FRICTION * pn, FRICTION * pn);
          push(pair, p, (pt - p.pt) * p.ny, -(pt - p.pt) * p.nx);
          p.pt = pt;
        }
      }
    }
    for (const b of bodies) {
      if (!b.im) continue;
      b.spin *= 0.999;
      b.x += b.vx * dt;
      b.y += b.vy * dt;
      b.angle += b.spin * dt;
    }
    return pairs.values();
  }
}
