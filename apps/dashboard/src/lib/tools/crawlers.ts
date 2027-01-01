/**
 * The crawlers of AI companies, each as its owner's own page describes it, and robots.txt read as RFC 9309
 * says (https://www.rfc-editor.org/rfc/rfc9309.html). A crawler with no page of its owner isn't listed.
 */
export const READ = "1 January 2027";

/** Finding pages for AI search, opening a page because a person asked, or collecting text to train models. */
export type Job = "search" | "answers" | "training";
export interface Crawler {
  token: string;
  owner: string;
  job: Job;
  does: string;
  /** `maybe`: its owner says a page a person asked for may be opened whatever robots.txt says. */
  obeys: "yes" | "maybe";
  /** Not a crawler of its own: a name the owner's other crawlers look up in robots.txt. */
  signal?: boolean;
  /** The group its owner says it follows when it isn't named. */
  follows?: string;
  source: string;
}

const OPENAI = "https://developers.openai.com/api/docs/bots";
const ANTHROPIC = "https://support.claude.com/en/articles/8896518-does-anthropic-crawl-data-from-the-web-and-how-can-site-owners-block-the-crawler";
const PERPLEXITY = "https://docs.perplexity.ai/docs/resources/perplexity-crawlers";
const AMAZON = "https://developer.amazon.com/docs/amazonbot/amazonbot";
const META = "https://developers.facebook.com/documentation/sharing/webmasters/web-crawlers";
const MISTRAL = "https://docs.mistral.ai/robots";
const APPLE = "https://support.apple.com/en-us/119829";

export const CRAWLERS: readonly Crawler[] = [
  { token: "OAI-SearchBot", owner: "OpenAI", job: "search", does: "Finds pages for ChatGPT’s search.", obeys: "yes", source: OPENAI },
  { token: "Claude-SearchBot", owner: "Anthropic", job: "search", does: "Finds pages for Claude’s search.", obeys: "yes", source: ANTHROPIC },
  { token: "PerplexityBot", owner: "Perplexity", job: "search", does: "Finds and links pages in Perplexity. It doesn’t train models.", obeys: "yes", source: PERPLEXITY },
  { token: "meta-webindexer", owner: "Meta", job: "search", does: "Finds pages for Meta AI’s answers.", obeys: "yes", source: META },
  { token: "MistralAI-Index", owner: "Mistral", job: "search", does: "Finds pages for Mistral’s search.", obeys: "yes", source: MISTRAL },
  { token: "Amzn-SearchBot", owner: "Amazon", job: "search", does: "Finds pages for search in products like Alexa.", obeys: "yes", source: AMAZON },
  { token: "ChatGPT-User", owner: "OpenAI", job: "answers", does: "Opens a page when somebody in ChatGPT asks about it.", obeys: "maybe", source: OPENAI },
  { token: "Claude-User", owner: "Anthropic", job: "answers", does: "Opens a page when somebody asks Claude about it.", obeys: "yes", source: ANTHROPIC },
  { token: "Perplexity-User", owner: "Perplexity", job: "answers", does: "Opens a page to answer a person’s question.", obeys: "maybe", source: PERPLEXITY },
  { token: "MistralAI-User", owner: "Mistral", job: "answers", does: "Opens a page when somebody in Mistral’s assistant asks.", obeys: "yes", source: MISTRAL },
  { token: "DuckAssistBot", owner: "DuckDuckGo", job: "answers", does: "Reads pages for DuckDuckGo’s AI answers. It doesn’t train models.", obeys: "yes", source: "https://duckduckgo.com/duckduckgo-help-pages/results/duckassistbot" },
  { token: "meta-externalfetcher", owner: "Meta", job: "answers", does: "Opens a link somebody gave to Meta AI.", obeys: "maybe", source: META },
  { token: "Amzn-User", owner: "Amazon", job: "answers", does: "Opens a page to answer a question, in Alexa for example.", obeys: "maybe", source: AMAZON },
  { token: "GPTBot", owner: "OpenAI", job: "training", does: "Collects pages to train OpenAI’s models.", obeys: "yes", source: OPENAI },
  { token: "ClaudeBot", owner: "Anthropic", job: "training", does: "Collects pages to train Claude.", obeys: "yes", source: ANTHROPIC },
  { token: "Google-Extended", owner: "Google", job: "training", does: "Says whether Googlebot’s pages may train Gemini. Google Search ignores it.", obeys: "yes", signal: true, source: "https://developers.google.com/crawling/docs/google-extended" },
  { token: "Applebot-Extended", owner: "Apple", job: "training", does: "Says whether Applebot’s pages may train Apple’s models.", obeys: "yes", signal: true, source: APPLE },
  { token: "meta-externalagent", owner: "Meta", job: "training", does: "Collects pages to train Meta’s models and for its products.", obeys: "yes", source: META },
  { token: "Amazonbot", owner: "Amazon", job: "training", does: "Collects pages for Amazon’s products, and may train its models on them.", obeys: "yes", source: AMAZON },
  { token: "MistralAI-Training", owner: "Mistral", job: "training", does: "Collects pages to train Mistral’s models.", obeys: "yes", source: MISTRAL },
  { token: "CCBot", owner: "Common Crawl", job: "training", does: "Builds an open copy of the web that many models were trained on.", obeys: "yes", source: "https://commoncrawl.org/ccbot" },
];

/** Crawlers that feed ordinary search and AI answers alike. Shutting them out takes the site out of search. */
export const BOTH: readonly { token: string; owner: string; does: string; source: string }[] = [
  { token: "Googlebot", owner: "Google", does: "Google Search, AI Overviews and AI Mode. Whether AI answers may use your pages is a switch in Search Console.", source: "https://developers.google.com/crawling/docs/google-extended" },
  { token: "Bingbot", owner: "Microsoft", does: "Bing and Copilot. Answers are turned off on the page itself, with a robots meta tag.", source: "https://blogs.bing.com/search/2026/10/your-content-your-choice-clearer-preferences-for-training-and-grounding/" },
  { token: "Applebot", owner: "Apple", does: "Siri, Spotlight and Safari’s suggestions. It follows Googlebot’s rules when it isn’t named.", source: APPLE },
];
/** One line for every company that honours it: Microsoft from 1 February 2027, and Google says it intends to. */
export const SIGNAL = "__usage_ai-training";

// Reading

interface Rule {
  allow: boolean;
  path: string;
  line: number;
}
interface Group {
  agents: { name: string; line: number }[];
  rules: Rule[];
}
export interface Robots {
  groups: Group[];
  sitemaps: string[];
  problems: { line: number; text: string }[];
}

export function parseRobots(text: string): Robots {
  const out: Robots = { groups: [], sitemaps: [], problems: [] };
  let group: Group | null = null;
  let open = false;
  const lines = text.replace(/^\uFEFF/, "").split(/\r\n?|\n/);
  for (const [i, raw] of lines.entries()) {
    const line = i + 1;
    const s = raw.replace(/#.*/, "").trim();
    if (!s) continue;
    const at = s.indexOf(":");
    if (at < 0) {
      out.problems.push({ line, text: "There’s no colon, so crawlers skip this line." });
      continue;
    }
    const key = s.slice(0, at).trim().toLowerCase();
    const value = s.slice(at + 1).trim();
    if (key === "user-agent") {
      if (!open) out.groups.push((group = { agents: [], rules: [] }));
      group!.agents.push({ name: value, line });
      open = true;
      if (/[,\s]/.test(value)) out.problems.push({ line, text: "One name a line. Crawlers read this as a single name and it matches nobody." });
    } else if (key === "allow" || key === "disallow") {
      open = false;
      if (!group) out.problems.push({ line, text: "This rule stands before any User-agent line, so it’s for nobody." });
      else {
        if (value && !/^[/*]/.test(value)) out.problems.push({ line, text: "A path starts with a slash. Crawlers may skip this one." });
        // An empty Disallow forbids nothing.
        if (value) group.rules.push({ allow: key === "allow", path: value, line });
      }
    } else if (key === "sitemap") out.sitemaps.push(value);
    else if (key === "noindex") out.problems.push({ line, text: "Google stopped reading noindex in robots.txt in 2019. Use a robots meta tag on the page." });
    else if (!["crawl-delay", "host", "content-signal", "clean-param", "request-rate", "visit-time"].includes(key)) out.problems.push({ line, text: `“${s.slice(0, at).trim()}” isn’t a rule crawlers know.` });
    if (key === "crawl-delay") open = false;
  }
  return out;
}

/** `*` is any text and a last `$` the end. Matched by hand: a pasted file mustn't be able to stall the page. */
function matches(path: string, pattern: string): boolean {
  const end = pattern.endsWith("$");
  const parts = (end ? pattern.slice(0, -1) : pattern).split("*");
  let at = 0;
  for (const [i, part] of parts.entries()) {
    if (i === 0) {
      if (!path.startsWith(part)) return false;
      at = part.length;
    } else if (end && i === parts.length - 1) {
      return path.length - part.length >= at && path.endsWith(part);
    } else {
      const found = path.indexOf(part, at);
      if (found < 0) return false;
      at = found + part.length;
    }
  }
  return !end || at === path.length;
}

export interface Verdict {
  allowed: boolean;
  /** The group that decided: its own name, another's it follows, `*`, or none. */
  by: string | null;
  /** The line that decided. */
  line?: number;
}

/** Whether `token` may open `path`. Its own groups are read as one; `*` counts only when it has none. */
export function verdict(robots: Robots, token: string, path = "/", follows?: string): Verdict {
  for (const name of [token, ...(follows ? [follows] : []), "*"]) {
    const own = robots.groups.filter((g) => g.agents.some((a) => a.name.toLowerCase() === name.toLowerCase()));
    if (!own.length) continue;
    let best: Rule | undefined;
    for (const r of own.flatMap((g) => g.rules)) {
      if (!matches(path, r.path)) continue;
      if (!best || r.path.length > best.path.length || (r.path.length === best.path.length && r.allow && !best.allow)) best = r;
    }
    return { allowed: !best || best.allow, by: name, line: best?.line };
  }
  return { allowed: true, by: null };
}

// Writing

export type Choice = Record<Job, boolean>;

/** The rules for everybody that a named crawler no longer follows: a named group replaces `*`, it doesn't add to it. */
export function lostRules(robots: Robots): { agent: string; line: number; path: string }[] {
  const all = robots.groups.filter((g) => g.agents.some((a) => a.name === "*")).flatMap((g) => g.rules).filter((r) => !r.allow && r.path !== "/");
  const out: { agent: string; line: number; path: string }[] = [];
  for (const g of robots.groups) {
    const [agent] = g.agents;
    if (!agent || g.agents.some((a) => a.name === "*")) continue;
    const rules = robots.groups.filter((x) => x.agents.some((a) => a.name.toLowerCase() === agent.name.toLowerCase())).flatMap((x) => x.rules);
    if (rules.some((r) => !r.allow && r.path === "/")) continue;
    const gone = all.find((r) => !rules.some((x) => x.path === r.path));
    if (gone) out.push({ agent: agent.name, line: agent.line, path: gone.path });
  }
  return out;
}

const TITLE: Record<Job, string> = { search: "Not in AI search", answers: "Not opened for somebody’s question", training: "Not for training AI models" };

/**
 * `text` with the chosen kinds of crawler shut out: every line about one this page knows is replaced, and
 * everything else stays as it is. Who is let in needs no line: what nobody forbids is allowed.
 */
export function writeRobots(text: string, choice: Choice): string {
  const names = new Set([...CRAWLERS.map((c) => c.token.toLowerCase()), SIGNAL]);
  // Several names on one line match nobody, so the line goes when all of them have a line of their own here.
  const known = (agent: string) => agent.toLowerCase().split(/[,\s]+/).filter(Boolean).every((n) => names.has(n));
  const robots = parseRobots(text);
  const lines = text.replace(/^\uFEFF/, "").split(/\r\n?|\n/);
  const drop = new Set<number>();
  for (const g of robots.groups) {
    const mine = g.agents.filter((a) => known(a.name));
    for (const a of mine) drop.add(a.line);
    if (mine.length !== g.agents.length || !mine.length) continue;
    // Nobody is left in the group, so its rules go too, up to the next group or the sitemap.
    for (let i = g.agents.at(-1)!.line; i < lines.length && /^\s*(allow|disallow|crawl-delay)\s*:/i.test(lines[i]!); i++) drop.add(i + 1);
  }
  const titles = new Set(Object.values(TITLE).map((t) => `# ${t}`));
  const kept = lines.filter((l, i) => !drop.has(i + 1) && !titles.has(l.trim())).join("\n").replace(/\n{3,}/g, "\n\n").trim();
  const shut = (["training", "answers", "search"] as const).filter((j) => !choice[j]).map((j) => {
    const names = CRAWLERS.filter((c) => c.job === j).map((c) => c.token);
    return [`# ${TITLE[j]}`, ...[...(j === "training" ? [SIGNAL] : []), ...names].map((n) => `User-agent: ${n}`), "Disallow: /"].join("\n");
  });
  return `${[...shut, kept || "User-agent: *\nDisallow:"].join("\n\n")}\n`;
}

export const EXAMPLE_ROBOTS = `User-agent: *
Disallow: /admin/
Disallow: /cart

User-agent: GPTBot
Disallow: /

User-agent: CCBot, ClaudeBot
Disallow: /

User-agent: PerplexityBot
Disallow: /drafts/

Sitemap: https://shop.example.com/sitemap.xml
`;
