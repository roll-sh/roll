/**
 * A CSS colour as RGB, for the canvases (the marks, the dot field, the dashboard's own charts).
 * Its own module: the Horizon mark on every page needs this, not the globe's engine.
 */
export type RGB = [number, number, number];

let sampler: CanvasRenderingContext2D | null = null;

/** Resolve any CSS colour (including oklch from Tailwind v4) to RGB by painting one pixel. */
export function resolveColor(css: string): RGB {
  if (typeof document === "undefined") return [250, 250, 250];
  if (!sampler) {
    const c = document.createElement("canvas");
    c.width = c.height = 1;
    sampler = c.getContext("2d", { willReadFrequently: true });
  }
  if (!sampler) return [250, 250, 250];
  sampler.clearRect(0, 0, 1, 1);
  sampler.fillStyle = "#000";
  sampler.fillStyle = css;
  sampler.fillRect(0, 0, 1, 1);
  const d = sampler.getImageData(0, 0, 1, 1).data;
  return [d[0], d[1], d[2]];
}
