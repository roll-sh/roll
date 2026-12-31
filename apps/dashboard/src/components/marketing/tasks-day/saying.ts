import type { Day } from "./day";
import { cap, hourName, inWords } from "./job";
import { COUNT } from "./scenes/stairs";

/** What the sky says: two lines, a sentence under them, and what the button beside them does. */
export interface Saying {
  id: "midnight" | "two" | "nine" | "steps" | "line" | "nap" | "late" | "end" | "hour" | "own";
  a: string;
  b: string;
  sub: string;
  act?: string;
  /** Left, middle, right, or one line on each side of the planet. */
  at: "l" | "c" | "r" | "split";
  /** Its size as a share of the width. */
  k: number;
  /** How much of the width it may take, where something tall stands beside it. */
  room?: number;
}

/** The first thing it says, which the page has before anything runs. */
export const MIDNIGHT: Saying = {
  id: "midnight",
  a: "It’s midnight.",
  b: "You can go to bed.",
  sub: "Tasks does the work you’d otherwise stay up for. Tell roll what to call and when. Scroll, or drag the moon, and the day goes by.",
  at: "c",
  k: 0.094,
};

const EVENTS = [
  { hour: 2, says: "a bot tidies up at two" },
  { hour: 9, says: "the paper comes at nine" },
  { hour: 13.12, says: "a long job starts at seven past one" },
  { hour: 15.5, says: "ten things at once at half past three" },
  { hour: 18, says: "somebody lies down at six" },
];

/** The next thing in the day, the visitor's own ones too. */
function upNext({ world: v, owns }: Day) {
  const own = owns.list.flatMap((o) => (o.job.kind === "interval" ? [] : [{ hour: o.hour, says: `yours, at ${inWords(o.job.min)}` }]));
  const next = [...EVENTS, ...own].filter((e) => e.hour > v.T + 0.05).sort((a, b) => a.hour - b.hour)[0];
  return next ? `Next: ${next.says}.` : "Nothing else today.";
}

function ownNow({ world: v, owns }: Day) {
  const { list } = owns;
  return (
    list.find((o) => o.held) ??
    list.findLast((o) => o.job.kind !== "interval" && v.T > o.hour - 0.12 && v.T < o.hour + 0.4) ??
    list.findLast((o) => o.job.kind === "interval" && v.now - o.fired < 1.6)
  );
}

/** Where the visitor's own words go while something tall is in view: [from, to, side, room]. */
const BESIDE: [from: number, to: number, at: "l" | "r", room: number][] = [
  [7.9, 8.6, "l", 0.74],
  [8.6, 9.76, "l", 0.56],
  [12.2, 12.8, "l", 0.74],
  [12.8, 14.16, "l", 0.48],
  [17.62, 18.9, "r", 0.56],
];

function steps({ world: v, stairs: s }: Day): Saying {
  const said = v.told("steps");
  const taken = s.gone.includes(true);
  const act = taken ? "Put the step back" : v.still ? "Take step four away" : s.mode === "done" ? "Start it over" : s.pos < 3 ? `Take step ${COUNT[s.target + 1]} away` : undefined;
  const base = { id: "steps", at: "l", k: v.mob ? 0.13 : 0.084, act } as const;
  if (s.mode === "aside") return { ...base, a: "It’s waiting", b: "for you.", sub: said ?? "After a few tries roll puts it aside so you can take a look. Put the step back and it goes on from there." };
  if (s.mode === "fall" || s.mode === "dazed") return { ...base, a: "It trips", b: `on step ${COUNT[s.pos + 2]}.`, sub: said ?? "Something on the other end didn’t answer. It waits a moment, then tries that step again." };
  if (s.mode === "done") {
    const tripped = s.tries.some((n) => n > 1);
    return { ...base, a: "Made it", b: "to the top.", sub: said ?? (tripped ? "Only the step that failed was tried again. The finished ones ran once." : "Every step ran once.") };
  }
  const tried = s.tries[s.pos + 1];
  if (tried > 1 || (tried === 1 && s.mode === "wait")) return { ...base, a: "Up again,", b: "same step.", sub: said ?? "It doesn’t start from the bottom." };
  return { ...base, a: "A long job,", b: "step by step.", sub: said ?? "Each finished step is kept. Click one to take it away and see what happens." };
}

function nap({ nap: n }: Day): Saying {
  const base = { id: "nap", at: "r", k: 0.105 } as const;
  if (n.left === 0 && !n.turn) return { ...base, a: "Good morning.", b: "Where was I?", sub: "Three days later it carries on with the next step, as if it had never stopped.", act: "Do that again" };
  const [a, b] = [["Nearly", "there."], ["One more", "day."], ["Two more", "days."], ["Now wait", "three days."]][n.left];
  return { ...base, a, b, sub: "A job can stop in the middle and wait for days. None of your code runs while it sleeps.", act: n.left ? "Tear off a day" : undefined };
}

export function saying(day: Day): Saying {
  const { world: v, owns, tidy } = day;
  if (v.Z > 0.45) {
    return { id: "end", a: "That was", b: "one day.", sub: `Everything ran at its hour${owns.list.length ? ", yours too" : ""}. Pick a spot on the dial to go back to it.`, at: "split", k: 0.09 };
  }
  const own = ownNow(day);
  if (own) {
    const sub = own.held ? "Put it down wherever you like." : v.T >= own.hour || own.job.kind === "interval" ? "It’s time, so roll calls the address you gave. If nobody answers, it tries again later." : "Here it comes.";
    const [, , at, room] = BESIDE.find(([from, to]) => v.near(from, to)) ?? [0, 0, "c", 1];
    return { id: "own", a: own.job.a, b: own.job.b, sub, at, room, k: 0.1 };
  }
  if (v.T < 0.42) return MIDNIGHT;
  if (v.near(1.62, 2.75)) {
    const clean = tidy.count > 6 && !tidy.scraps.length;
    const sub = clean ? "All clean, and nobody had to get up. It comes back tomorrow at the same time." : "Old files, empty carts, yesterday’s logs. Set the hour once and it happens every night.";
    return { id: "two", a: "Every night", b: "at two.", sub, at: "l", k: 0.105, act: "Make a mess" };
  }
  if (v.near(8.6, 9.75)) {
    return { id: "nine", a: "Every morning", b: "at nine.", sub: "Nine o’clock where your readers are. You pick the time zone, and it’s still nine when the clocks change.", at: "l", k: 0.096, act: "Send another one now" };
  }
  if (v.near(12.8, 14.15)) return steps(day);
  if (v.near(15, 16)) {
    return { id: "line", a: "One at a time,", b: "please.", sub: "Some services only take so many calls. roll keeps the rest in line and lets them through at the pace you set.", at: "r", k: 0.094, act: "Send ten more" };
  }
  if (v.near(17.62, 18.9)) return nap(day);
  if (v.T > 23.55) return { id: "late", a: "Midnight again.", b: "Nobody got up.", sub: "", at: "c", k: 0.094 };
  const half = Math.round(v.T * 2);
  const hour = Math.floor(half / 2) % 24;
  const [a, b] = half % 2 ? ["Half past", `${hourName(hour)}.`] : hour === 12 ? ["High", "noon."] : [cap(hourName(hour)), "o’clock."];
  return { id: "hour", a, b, sub: upNext(day), at: "c", k: 0.125 };
}
