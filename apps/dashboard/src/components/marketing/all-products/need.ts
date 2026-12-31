import { PRODUCTS } from "@/lib/marketing";

/** What each product is for, in the few words that hang under its name. */
export const FOR: Record<string, string> = {
  apps: "Put your website online",
  agents: "Coding agents, all at work",
  code: "Git that keeps up with agents",
  postgres: "A database for your app",
  redis: "Remember things, very fast",
  storage: "Somewhere to keep files",
  search: "Find it, typos and all",
  nosql: "One table, millions of rows",
  secrets: "Keep passwords and keys safe",
  tasks: "Do this every morning",
  queues: "Jobs that wait in line",
  streams: "Tell everyone what happened",
  previews: "See a change before it’s live",
  access: "Say what agents may do",
  gateway: "Your AI plans, taking turns",
};

/** The words people have for what they need. What a product replaces and is called comes from lib/marketing.ts. */
const WORDS: Record<string, string> = {
  apps: "run running host hosting deploy ship online website site page web server worker code app domain publish launch docker container shop blog",
  agents: "agent bot claude codex coding program work asleep sleep night laptop sandbox robot assistant helper",
  code: "git github gitlab repo repository code source merge review branch commit version push",
  postgres: "database db sql relational order customer account user data postgresql record",
  redis: "cache fast quick counter count session remember leaderboard score expire temporary moment minute",
  storage: "file photo picture image video upload download backup document pdf keep bucket trash deleted undo attachment music",
  search: "search find look typo spelling misspell autocomplete filter results box",
  nosql: "million billion huge big endless message click reading row table sensor history measurement",
  secrets: "secret password env key token credential rotate vault share safe hide",
  tasks: "every morning evening day daily hourly week weekly month monday weekday night cron schedule later remind reminder timer background retry newsletter",
  queues: "queue line wait waiting turn worker rabbit job parcel busy",
  streams: "event stream happen happened everybody everyone tell hear listen feed broadcast live history",
  previews: "preview try test change before see look staging client feedback approve note show",
  access: "permission allow may let access mcp connect control right limit restrict agent",
  gateway: "plan subscription model llm ai limit run out quota usage cost proxy",
};

/** Says nothing about what somebody needs. */
const SMALL = new Set("a an and any anything as at be can do does done for from get give go good has have how i in is it its live lot make me my need needs not of on one or our out people please so some something somewhere somehow stop that the their them there thing things this to up us want way we what when where which who whole will with without you your".split(" "));

const wordsOf = (text: string) => text.toLowerCase().normalize("NFKD").replace(/[\u0300-\u036f]/g, "").split(/[^a-z0-9]+/).filter(Boolean);

const KNOWN = PRODUCTS.map((p) => ({
  slug: p.slug,
  own: new Set(wordsOf(WORDS[p.slug] ?? "")),
  called: new Set(wordsOf(p.name)),
  names: new Set(wordsOf(`${p.insteadOf} ${p.compat}`).filter((w) => w.length > 1 && !SMALL.has(w))),
}));

/** One letter wrong, missing, too many, or two that changed places. */
function nearly(a: string, b: string): boolean {
  if (Math.abs(a.length - b.length) > 1) return false;
  let i = 0;
  while (i < a.length && a[i] === b[i]) i++;
  const [ra, rb] = [a.slice(i), b.slice(i)];
  return ra.slice(1) === rb.slice(1) || ra === rb.slice(1) || ra.slice(1) === rb || (ra[0] === rb[1] && ra[1] === rb[0] && ra.slice(2) === rb.slice(2));
}

/** How well a word somebody typed fits one of a product's: whole, as another form of it, or misspelt. */
function fits(typed: string, words: Set<string>): number {
  if (words.has(typed)) return 4;
  let best = 0;
  for (const w of words) {
    const [short, long] = typed.length < w.length ? [typed, w] : [w, typed];
    if (short.length >= 3 && long.startsWith(short) && (typed.length < w.length || long.length - short.length <= 3)) best = Math.max(best, 3);
    else if (typed.length >= 5 && nearly(typed, w)) best = Math.max(best, 2);
  }
  return best;
}

/** The product for a need said in anybody's words, or null where roll has nothing for it. A word few products share counts for more, and what comes after "for" for less: a database for a shop is a database. */
export function productFor(need: string): string | null {
  const score = new Map<string, number>();
  let weight = 1;
  for (const typed of wordsOf(need)) {
    if (typed === "for") weight = 0.25;
    if (SMALL.has(typed)) continue;
    const hits = KNOWN.map(({ slug, own, called, names }) => [slug, Math.max(fits(typed, own), names.has(typed) ? 4 : 0, called.has(typed) ? 8 : 0)] as const).filter(([, s]) => s);
    for (const [slug, s] of hits) score.set(slug, (score.get(slug) ?? 0) + (weight * s) / hits.length);
  }
  const best = [...score].sort((a, b) => b[1] - a[1])[0];
  return best ? best[0] : null;
}

/** What the page types by itself until somebody else does. They follow "I need". */
export const EXAMPLES = ["somewhere to keep files", "to run my code", "this done every morning", "to see it before it’s live", "to stop sending the .env around"];

/** What people come with, as one of them would say it: plain words, and the phrases that lead somewhere. */
export const SAID: (string | { slug: string; words: string })[][] = [
  ["I want to ", { slug: "apps", words: "put my website online" }, ", ", { slug: "previews", words: "see a change before it’s live" }, " and ", { slug: "code", words: "keep my code somewhere" }, " that doesn’t mind fifty agents pushing at once."],
  ["It needs ", { slug: "postgres", words: "a database" }, ", ", { slug: "redis", words: "something quick that counts" }, " and ", { slug: "nosql", words: "room for millions of messages" }, ". There are ", { slug: "storage", words: "photos to keep" }, ", and people should ", { slug: "search", words: "find things even when they can’t spell" }, "."],
  [{ slug: "tasks", words: "Every morning at seven" }, " the numbers go out. Orders ", { slug: "queues", words: "wait in line" }, " until somebody’s free, and when one is paid ", { slug: "streams", words: "everybody hears about it" }, "."],
  ["My ", { slug: "agents", words: "agents work while I’m asleep" }, ". They ", { slug: "access", words: "ask before they touch the big things" }, " and ", { slug: "gateway", words: "carry on when my plan runs out" }, ". And nobody ", { slug: "secrets", words: "sends the .env around" }, " again."],
];
