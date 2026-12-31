import { drawBot, type Bot, type Ctx } from "../bots";
import { INK, IRON, WHITE } from "../colours";
import type { Job } from "../job";
import { TAU, type World } from "../world";

/** A job somebody put in the day, and the bot that has it. */
export interface Own {
  id: number;
  job: Job;
  who: Bot;
  /** The hour it stands at, and a step aside where something of the day already does. */
  hour: number;
  aside: number;
  /** 0 to 1 while it comes down from the sky. */
  drop: number;
  held: boolean;
  /** When it last rang, in the page's seconds. */
  fired: number;
}

const between = (job: Job, hour: number, from: number, to: number) =>
  job.kind === "interval" ? Math.floor(to / job.hours + 1e-6) > Math.floor(from / job.hours + 1e-6) : from < hour && to >= hour;

/** Whatever the visitor puts in the day. */
export class Owns {
  list: Own[] = [];

  constructor(private readonly v: World) {}

  /** One that comes round again walks beside you through the day. */
  get beside() {
    return this.v.mob ? 0.5 : 0.62;
  }

  step(dt: number, was: number) {
    const { v } = this;
    for (const o of this.list) {
      if (o.job.kind === "interval") {
        const d = v.T + this.beside - o.hour;
        o.hour += v.still || Math.abs(d) > 3 ? d : d * (1 - Math.exp(-dt * 5));
      }
      if (v.T > was && v.T - was < 1 && !o.held && between(o.job, o.hour, was, v.T) && v.now - o.fired > 0.3) {
        o.fired = v.now;
        v.send(v.spot(o.hour, o.aside, 96));
      }
      o.drop = v.still ? 1 : Math.min(1, o.drop + dt * 1.25);
    }
  }

  draw(g: Ctx) {
    const { v } = this;
    for (const o of this.list) {
      v.at(g, o.hour, () => {
        const since = v.now - o.fired;
        const rings = since < 1.5 && !v.still;
        const fade = 1 - since / 1.5;
        const u = o.drop;
        const up = u < 0.6 ? (1 - (u / 0.6) ** 2) * 620 : Math.sin(((u - 0.6) / 0.4) * Math.PI) * 34;
        const hop = rings ? Math.abs(Math.sin(since * 8)) * 34 * fade : 0;
        const awake = rings || Math.abs(v.T - o.hour) < 0.5 || o.held;
        const step = o.job.kind === "interval" && Math.abs(v.T + this.beside - o.hour) > 0.03 ? Math.sin(v.vis * 13) : 0;
        g.translate(o.aside, o.held ? -26 : 0);
        this.clock(g, o.job.kind === "interval" ? v.T : o.hour, rings ? Math.sin(v.vis * 60) * 3 * fade : 0);
        drawBot(g, o.who, 0, 0, 116, {
          ...v.look(o.hour, o.aside, 60),
          lift: up + hop + Math.abs(step) * 7,
          tilt: step * 4 + (o.held ? Math.sin(v.vis * 9) * 5 : 0),
          open: awake ? v.lids(o.who.seed) : 0.18,
          hands: rings ? [[-0.52, -0.68], [0.52, -0.68]] : undefined,
        });
      });
    }
  }

  /** Its alarm clock, which shows its hour. */
  private clock(g: Ctx, hour: number, shake: number) {
    const disc = (x: number, y: number, r: number, colour: string) => {
      g.fillStyle = colour;
      g.beginPath();
      g.arc(x, y, r, 0, TAU);
      g.fill();
    };
    g.save();
    g.translate(68 + shake, -26);
    disc(-13, -20, 9, IRON);
    disc(13, -20, 9, IRON);
    disc(0, 0, 25, IRON);
    disc(0, 0, 18, WHITE);
    g.strokeStyle = INK;
    g.lineWidth = 3;
    g.lineCap = "round";
    for (const [a, r] of [[(hour / 12) * TAU, 9], [hour * TAU, 13]]) {
      g.beginPath();
      g.moveTo(0, 0);
      g.lineTo(Math.sin(a) * r, -Math.cos(a) * r);
      g.stroke();
    }
    g.restore();
  }
}
