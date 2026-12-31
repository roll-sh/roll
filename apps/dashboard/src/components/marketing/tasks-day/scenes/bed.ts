import { box, drawBot, type Bot, type Ctx } from "../bots";
import { IRON, SHEET, WHITE, WOOL } from "../colours";
import type { World } from "../world";

/** A bed from the side, `width` long, with a bot asleep in it, or made when it's `empty`. */
export function drawBed(g: Ctx, v: World, who: Bot, width: number, { empty = false, blanket = WOOL } = {}) {
  const breath = Math.sin(v.vis * 1.5 + who.seed) * 1.6;
  g.save();
  g.scale(width / 150, width / 150);
  box(g, -75, -74, 9, 74, 4, IRON);
  box(g, 67, -44, 8, 44, 4, IRON);
  box(g, -72, -32, 143, 15, 5, SHEET);
  g.save();
  g.translate(-46, -37);
  g.rotate(-0.12);
  box(g, -21, -9, 44, 17, 8, WHITE);
  g.restore();
  if (empty) {
    box(g, -16, -42, 83, 16, 6, blanket);
    g.restore();
    return;
  }
  drawBot(g, who, -40, -30, 56, { roll: -1.18, open: 0, lift: 4 });
  g.fillStyle = blanket;
  g.beginPath();
  g.moveTo(-15, -28);
  g.bezierCurveTo(-18, -58 - breath, 2, -66 - breath, 20, -60 - breath);
  g.bezierCurveTo(44, -54 - breath, 60, -50, 67, -42);
  g.lineTo(67, -26);
  g.lineTo(-15, -26);
  g.fill();
  if (!v.still) {
    v.font(g, 600, 15);
    g.textAlign = "center";
    g.textBaseline = "alphabetic";
    g.fillStyle = WHITE;
    for (let i = 0; i < 2; i++) {
      const u = (v.vis * 0.3 + who.seed + i * 0.5) % 1;
      g.save();
      g.globalAlpha = Math.sin(u * Math.PI) * 0.85;
      g.translate(-30 + u * 20 + Math.sin(u * 7) * 4, -84 - u * 44);
      g.scale(0.6 + u * 0.7, 0.6 + u * 0.7);
      g.fillText("z", 0, 0);
      g.restore();
    }
  }
  g.restore();
}
