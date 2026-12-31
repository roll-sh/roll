import type { BotColor } from "@/lib/bot-color";

/**
 * The building's colours. It's night there in both themes, so they're its own, not the page's: a
 * room is its bot's hue at the lightness its lamp gives, which takes numbers and not a token. The
 * hues are the bots' (`--bot-*` in globals.css), and building.css has the same black and yellow.
 */
export const HUE: Record<BotColor, readonly [l: number, c: number, h: number]> = {
  blue: [0.76, 0.12, 255],
  sky: [0.78, 0.1, 225],
  teal: [0.76, 0.095, 188],
  green: [0.76, 0.13, 152],
  lime: [0.79, 0.15, 128],
  yellow: [0.84, 0.145, 100],
  red: [0.71, 0.16, 20],
  pink: [0.76, 0.13, 345],
  violet: [0.76, 0.13, 298],
  slate: [0.76, 0.025, 255],
};

export const oklch = (l: number, c: number, h: number) => `oklch(${l.toFixed(3)} ${c.toFixed(3)} ${h})`;
export const fillOf = (color: BotColor) => oklch(...HUE[color]);
export const inkOf = (color: BotColor) => oklch(0.25, HUE[color][1] * 0.45, HUE[color][2]);

/** Someone's asking. */
export const YELLOW = "oklch(0.88 0.175 98)";
export const WALL = "oklch(0.155 0.015 275)";
export const FLOOR = "oklch(0.195 0.021 275)";
export const FAN = "oklch(0.235 0.031 276)";
export const EDGE = "oklch(0.24 0.035 276)";
export const SILL = "oklch(0.29 0.045 276)";
export const SANS = '"Geist Variable", system-ui, sans-serif';
