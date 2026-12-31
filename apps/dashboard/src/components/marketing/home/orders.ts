import type { Activity } from "@/lib/bot-activity";

// Rendered by scripts/marketing-shots/orders.mjs: each thing somebody can ask for, built a step at a
// time in the real dashboard. Where the pointer is and what a phone looks at are the live canvas's own at the
// end of that step (live-canvas/scene.ts), in its 1512 × 756 window.
const frames = import.meta.glob<string>("../../../assets/marketing/orders/*.webp", { eager: true, import: "default" });
export const frame = (scheme: "dark" | "light", order: OrderId, step: number) => frames[`../../../assets/marketing/orders/${scheme}-${order}-${step}.webp`];

export const VIEW = { width: 1512, height: 756 };

type Point = readonly [x: number, y: number];
type Step = { label: string; focus: Point; cursor: Point; /** What the bot that's asked does. */ doing: Activity | null };
export type OrderId = "list" | "shop" | "quiz";
export type Order = {
  id: OrderId;
  /** What the box says, and the same said to the bot. */
  ask: string;
  /** For the end's line, after "make me". */
  said: string;
  address: string;
  steps: readonly Step[];
};

/** The steps are the pictures' own: at work on four, then online, then asleep. */
export const LIVE = 4;
export const ASLEEP = 5;

/** In the order the bots sit: Pip's, Nova's and Kit's. */
export const ORDERS: readonly Order[] = [
  {
    id: "list", ask: "A waiting list", said: "a waiting list for my bakery", address: "web-bakery.up.roll.site",
    steps: [
      { label: "Pip writes the page.", focus: [438, 256], cursor: [558, 312], doing: "editing" },
      { label: "It needs somewhere to keep the names, so Pip adds a Redis.", focus: [960, 256], cursor: [1080, 312], doing: "writing" },
      { label: "Pip puts its own name on the list to see if it works.", focus: [438, 256], cursor: [558, 312], doing: "running" },
      { label: "It goes online with one command.", focus: [438, 256], cursor: [558, 312], doing: "writing" },
      { label: "The waiting list is open.", focus: [438, 256], cursor: [698, 586], doing: null },
      { label: "Nobody’s on it now. It’s asleep and costs nothing until the next visit.", focus: [438, 256], cursor: [698, 586], doing: null },
    ],
  },
  {
    id: "shop", ask: "A lamp shop", said: "a shop for my lamps", address: "web-shop.up.roll.site",
    steps: [
      { label: "Nova writes the shop.", focus: [698, 242], cursor: [792, 282], doing: "editing" },
      { label: "Nova adds a database for the orders, a search and a place for the photos.", focus: [383, 454], cursor: [477, 494], doing: "writing" },
      { label: "Nova buys a lamp to see if it works.", focus: [698, 242], cursor: [792, 282], doing: "running" },
      { label: "It goes online with one command.", focus: [698, 242], cursor: [792, 282], doing: "writing" },
      { label: "The shop is open.", focus: [698, 242], cursor: [958, 572], doing: null },
      { label: "Nobody’s shopping now. It’s asleep and costs nothing until the next visit.", focus: [698, 242], cursor: [958, 572], doing: null },
    ],
  },
  {
    id: "quiz", ask: "A quiz night", said: "a quiz for Friday night", address: "web-quiz.up.roll.site",
    steps: [
      { label: "Kit writes the quiz.", focus: [960, 361], cursor: [1090, 417], doing: "editing" },
      { label: "The scores have to be live, so Kit adds a Redis for them.", focus: [438, 491], cursor: [568, 547], doing: "writing" },
      { label: "Kit plays a round to see if it works.", focus: [960, 361], cursor: [1090, 417], doing: "running" },
      { label: "It goes online with one command.", focus: [960, 361], cursor: [1090, 417], doing: "writing" },
      { label: "The quiz is online.", focus: [960, 361], cursor: [660, 640], doing: null },
      { label: "Nobody’s playing now. It’s asleep and costs nothing until the next visit.", focus: [960, 361], cursor: [660, 640], doing: null },
    ],
  },
];
/** The shop goes first: it's what the rest of the page is about. */
export const FIRST = 1;
