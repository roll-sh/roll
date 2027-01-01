import { frontOf } from "../../docs-front";
import { DOC_PAGES, docPage, DOCS, DOCS_LEDE } from "./docs";
import { AGENT_PROMPT, APP_HOUR, APPS_FREE_USD, ASLEEP_FREE_GB, INSTALL, MCP_URL, SANDBOX_RATE } from "./marketing";
import { SITE } from "./site-family";

/** The docs' text, all of it: for the server and the tests, never a page's own code. */
const FILES = import.meta.glob<string>("../content/docs/**/*.md", { query: "?raw", import: "default", eager: true });

const usd = (n: number) => `$${n.toFixed(4).replace(/0{1,2}$/, "")}`;
/** What a page writes as `{{name}}`: the numbers the rest of the site shows too. */
const SAID: Record<string, string> = {
  prompt: AGENT_PROMPT,
  install: INSTALL,
  mcp: MCP_URL,
  "apps.free": `$${APPS_FREE_USD}`,
  "apps.hour": usd(APP_HOUR),
  "sandbox.hour": usd(SANDBOX_RATE.running.price_usd),
  ...Object.fromEntries(ASLEEP_FREE_GB.map((p) => [`asleep.${p.plan.toLowerCase()}`, `${p.gb.toLocaleString("en-US")} GB`])),
};

/** A page's own words, as Markdown. */
export function docBody(path: string): string {
  const file = `../content/docs/${path.slice("/docs/".length)}.md`;
  const { text } = frontOf(FILES[file]!);
  // The command line's help has braces of its own (a template's `{{query}}`).
  if (path.startsWith("/docs/cli/")) return text;
  return text.replace(/\{\{([\w.]+)\}\}/g, (_, name: string) => {
    if (!(name in SAID)) throw new Error(`${path}: nothing is called {{${name}}}`);
    return SAID[name]!;
  });
}

const contents = () => DOCS.map((s) => `## ${s.title}\n\n${s.pages.map((p) => `- [${p.title}](${SITE}${p.path}.md): ${p.description}`).join("\n")}`).join("\n\n");

/** What a docs page says below its title and description, for the site's Markdown (lib/site-text.ts). */
export function docText(path: string): string | undefined {
  if (path === "/docs") return contents();
  return docPage(path) && absolute(docBody(path));
}

/** Links that work outside the site. */
const absolute = (text: string) => text.replace(/\]\(\//g, `](${SITE}/`);

/** `/docs/llms.txt`: what every page is about, by section. */
export const docsList = () =>
  `${["# roll documentation", `> ${DOCS_LEDE}`, `Each link is the page as Markdown. Without .md it's the page for people. All ${DOC_PAGES.length} of them with the rest of the site in one file: ${SITE}/llms-full.txt`, contents()].join("\n\n")}\n`;
