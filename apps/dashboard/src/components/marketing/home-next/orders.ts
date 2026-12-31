import type { Activity } from "@/lib/bot-activity";

// Rendered by scripts/marketing-shots/orders.mjs: each thing somebody can ask for, built a step at a
// time in the real dashboard. Where the pointer is and what a phone looks at are the live canvas's own at the
// end of that step (live-canvas/scene.ts), in its 1512 × 756 window.
const frames = import.meta.glob<string>("../../../assets/marketing/next/*.webp", { eager: true, import: "default" });
export const frame = (scheme: "dark" | "light", order: OrderId, step: number) => frames[`../../../assets/marketing/next/${scheme}-${order}-${step}.webp`];

export const VIEW = { width: 1512, height: 756 };

type Point = readonly [x: number, y: number];
type Step = { label: string; focus: Point; cursor: Point; motion: readonly (Activity | null)[] };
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

/** In the order the bots sit: Pip's, Nova's and Kit's. The others lend a hand. */
export const ORDERS: readonly Order[] = [
  {
    id: "list", ask: "A waiting list", said: "a waiting list for my bakery", address: "web-bakery.up.roll.site",
    steps: [
      { label: "Pip writes the page.", focus: [256, 226], cursor: [1440, 612], motion: ["editing", "reading", null] },
      { label: "It needs somewhere to keep the names, so Pip adds a Redis.", focus: [908, 226], cursor: [1440, 612], motion: ["writing", "running", null] },
      { label: "Pip puts its own name on the list to see if it works.", focus: [1334, 560], cursor: [1440, 612], motion: ["running", null, "reading"] },
      { label: "It goes online with one command.", focus: [256, 226], cursor: [1440, 612], motion: ["writing", null, "running"] },
      { label: "It’s online. Go on, put your name down.", focus: [256, 226], cursor: [296, 236], motion: [null, null, null] },
      { label: "Nobody’s on it now. It’s asleep and costs nothing until the next visit.", focus: [256, 226], cursor: [516, 556], motion: [null, null, null] },
    ],
  },
  {
    id: "shop", ask: "A lamp shop", said: "a shop for my lamps", address: "web-shop.up.roll.site",
    steps: [
      { label: "Nova writes the shop.", focus: [582, 188], cursor: [1440, 612], motion: ["reading", "editing", null] },
      { label: "Nova adds a database for the orders, a search and a place for the photos.", focus: [964, 446], cursor: [1440, 612], motion: ["running", "writing", "reading"] },
      { label: "Nova buys a lamp to see if it works.", focus: [1334, 560], cursor: [1440, 612], motion: [null, "running", "editing"] },
      { label: "It goes online with one command.", focus: [582, 188], cursor: [1440, 612], motion: ["reading", "writing", null] },
      { label: "The shop is open. Go on, buy a lamp.", focus: [582, 188], cursor: [622, 198], motion: [null, null, null] },
      { label: "Nobody’s shopping now. It’s asleep and costs nothing until the next visit.", focus: [582, 188], cursor: [842, 518], motion: [null, null, null] },
    ],
  },
  {
    id: "quiz", ask: "A quiz night", said: "a quiz for Friday night", address: "web-quiz.up.roll.site",
    steps: [
      { label: "Kit writes the quiz.", focus: [267, 349], cursor: [1440, 612], motion: [null, "reading", "editing"] },
      { label: "The scores have to be live, so Kit adds a Redis for them.", focus: [897, 506], cursor: [1440, 612], motion: ["reading", null, "writing"] },
      { label: "Kit plays a round to see if it works.", focus: [1334, 560], cursor: [1440, 612], motion: ["running", null, "running"] },
      { label: "It goes online with one command.", focus: [267, 349], cursor: [1440, 612], motion: ["reading", null, "writing"] },
      { label: "It’s online. Go on, have a guess.", focus: [267, 349], cursor: [307, 359], motion: [null, null, null] },
      { label: "Nobody’s playing now. It’s asleep and costs nothing until the next visit.", focus: [267, 349], cursor: [527, 679], motion: [null, null, null] },
    ],
  },
];
/** The shop goes first: it's what the rest of the page is about. */
export const FIRST = 1;
