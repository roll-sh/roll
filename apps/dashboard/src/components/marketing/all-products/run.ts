/** The headline's full stop on its way down the shelves. In px of the stage. */

export interface Plank {
  /** Its two ends. */
  a: number;
  b: number;
  /** How high it is at `a`, and how much lower a px further on. */
  y: number;
  slope: number;
}

export interface Ball {
  x: number;
  y: number;
  vx: number;
  vy: number;
  /** The plank it rolls on, -1 in the air. */
  on: number;
  /** How far it has turned, in radians. */
  turn: number;
}

export interface Room {
  planks: Plank[];
  r: number;
  /** The window's sides, which it bounces off while it falls. */
  width: number;
  /** How fast it gets, px a second. */
  speed: number;
}

export const G = 1900;
export const heightAt = (p: Plank, x: number) => p.y + p.slope * (x - p.a);

/** A throw from one place that comes down on another `t` seconds later. */
export const thrown = (x: number, y: number, toX: number, toY: number, t: number) => ({ vx: (toX - x) / t, vy: (toY - y) / t - (G * t) / 2 });

export function step(ball: Ball, { planks, r, width, speed }: Room, dt: number) {
  const p = planks[ball.on];
  if (p) {
    ball.vx += (Math.sign(p.slope) * speed - ball.vx) * (1 - Math.exp(-1.7 * dt));
    ball.x += ball.vx * dt;
    ball.y = heightAt(p, ball.x) - r;
    ball.turn += (ball.vx * dt) / r;
    if (ball.x < p.a || ball.x > p.b) Object.assign(ball, { on: -1, vy: p.slope * ball.vx });
    return;
  }
  const was = ball.y + r;
  ball.vy += G * dt;
  ball.x += ball.vx * dt;
  ball.y += ball.vy * dt;
  ball.turn += (ball.vx * dt) / r;
  if ((ball.x < r && ball.vx < 0) || (ball.x > width - r && ball.vx > 0)) ball.vx *= -0.3;
  planks.forEach((plank, i) => {
    const y = heightAt(plank, ball.x);
    if (ball.on >= 0 || ball.vy <= 0 || ball.x < plank.a || ball.x > plank.b || was > y + 1 || ball.y + r < y) return;
    ball.y = y - r;
    if (ball.vy > 220) ball.vy *= -0.3;
    else Object.assign(ball, { on: i, vy: 0 });
  });
}
