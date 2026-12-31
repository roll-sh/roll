import type { Bot } from "../bots";
import { BOTS as SITE } from "../bots";

/** The bots on this page, the same ones as on the other pages. */
export const BOTS = {
  juno: SITE.juno,
  kit: { name: "Kit", seed: "shape_lynx_dot", color: "violet" },
  nova: { name: "Nova", seed: "shape_screen_dot", color: "blue" },
  pip: { name: "Pip", seed: "shape_sprout_dot", color: "teal" },
} satisfies Record<string, Bot>;
