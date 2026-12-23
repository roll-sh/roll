import type { BotColor } from "@/lib/bot-color";

export type Bot = { name: string; seed: string; color: BotColor };

/** The bots below the hero, which has three of its own. */
export const BOTS = {
  juno: { name: "Juno", seed: "shape_rabbit_tall", color: "pink" },
  bit: { name: "Bit", seed: "shape_pixel_round", color: "green" },
  otto: { name: "Otto", seed: "shape_jelly_round", color: "sky" },
  rex: { name: "Rex", seed: "shape_crown_tall", color: "yellow" },
  zed: { name: "Zed", seed: "shape_saucer_tall", color: "violet" },
  clam: { name: "Clam", seed: "shape_crab_round", color: "red" },
} satisfies Record<string, Bot>;
