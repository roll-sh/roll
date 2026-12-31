import { DOCUMENTS } from "./documents";
import { grain, lg, MONO, txt, type Art, type Paint } from "./draw";
import { PHOTOS } from "./photos";

/** A photograph as a print: a white edge, grain, and its name under it. */
export function print(name: string, paint: Paint, w: number, h: number): Art {
  return {
    name,
    w,
    h,
    draw(g) {
      const edge = 8;
      const iw = w - edge * 2;
      const ih = h - edge - 24;
      g.fillStyle = "#fbfaf6";
      g.fillRect(0, 0, w, h);
      g.save();
      g.translate(edge, edge);
      g.beginPath();
      g.rect(0, 0, iw, ih);
      g.clip();
      paint(g, iw, ih);
      const rough = grain(g);
      if (rough) {
        g.fillStyle = rough;
        g.globalCompositeOperation = "overlay";
        g.fillRect(0, 0, iw, ih);
        g.globalCompositeOperation = "source-over";
      }
      g.fillStyle = lg(g, 0, 0, iw, ih, "rgba(255,255,255,.1)", "rgba(255,255,255,0)", "rgba(0,0,20,.12)");
      g.fillRect(0, 0, iw, ih);
      g.restore();
      txt(g, name, edge + 1, h - 8.5, 9.5, { f: MONO, c: "#5d5f5c" });
    },
  };
}

/** Every file in the bucket. */
export const FILES = {
  ...DOCUMENTS,
  lake: print("lake-6am.jpg", PHOTOS.lake, 300, 224),
  lemons: print("lemons.jpg", PHOTOS.lemons, 224, 270),
  beach: print("beach-drone.jpg", PHOTOS.beach, 280, 222),
  pool: print("pool.jpg", PHOTOS.pool, 222, 262),
  moon: print("moon.png", PHOTOS.moon, 208, 218),
  egg: print("breakfast.jpg", PHOTOS.egg, 226, 222),
  cat: print("cat.jpg", PHOTOS.cat, 210, 232),
} satisfies Record<string, Art>;
export type FileId = keyof typeof FILES;

/** Where a file lies: shares of the desk, and its turn. */
export type Spot = readonly [id: FileId, x: number, y: number, turn: number];
