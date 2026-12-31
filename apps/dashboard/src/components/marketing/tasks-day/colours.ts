import { clamp, lerp } from "../building/ticker";

/**
 * The day's greys. The sky goes from black at night to a dark grey at noon and back, the ground the
 * other way, and the sun and the moon say the hour. The bots are the colour, with the green of a
 * finished step, the red of one that failed and of a closed barrier, and the blue of the door's
 * knob. A grey is its lightness in oklab, from 0 to 1, so it changes as evenly as it looks.
 */
export function css(l: number): string {
  const v = l ** 3;
  const c = Math.round(clamp(v <= 0.0031308 ? 12.92 * v : 1.055 * v ** (1 / 2.4) - 0.055, 0, 1) * 255);
  return `rgb(${c},${c},${c})`;
}

/** How light it is at every hour, from the hours that say so. */
const ramp = (stops: [hour: number, light: number][]) => (t: number) => {
  for (let i = 1; i < stops.length; i++) {
    const [from, a] = stops[i - 1];
    const [to, b] = stops[i];
    if (t <= to) return lerp(a, b, clamp((t - from) / (to - from), 0, 1));
  }
  return stops[stops.length - 1][1];
};

export const skyAt = ramp([[0, 0], [4.2, 0], [6, 0.16], [8.5, 0.24], [12, 0.28], [15.5, 0.27], [18, 0.21], [20, 0.12], [22, 0], [24, 0]]);
export const sunAt = ramp([[5, 0.6], [7, 0.86], [9, 0.94], [15.5, 0.94], [17.5, 0.84], [20, 0.6]]);
export const groundAt = ramp([[0, 0.2], [5, 0.2], [6.2, 0.08], [7.5, 0], [17, 0], [20, 0.2], [24, 0.2]]);

/** The rings of first and last light: how much lighter than the sky each one is, from the ground up. */
export const RINGS = [0.13, 0.08, 0.04];

export const INK = "#0a0a0a";
export const WHITE = "#ffffff";
/** What's made of iron, linen, wool, print. */
export const IRON = "#a3a3a3";
export const SHEET = "#ededed";
export const WOOL = "#6e6e6e";
export const PRINT = "#c4c4c4";
/** A lit window, and one that isn't. */
export const LIT = "#d9d9d9";
export const UNLIT = "#2b2b2b";
export const MOON = "#d4d4d4";
export const CRATER = "#bababa";
/** Something failed, or has to wait. */
export const RED = "#ff3b30";
export const GREEN = "#3ddc84";
export const BLUE = "#4c8dff";
export const MONO = '"Geist Mono Variable", ui-monospace, monospace';
