import { compareText } from "./compare/text";
import { apiCatalog, CATALOG_PATH, OPENAPI_PATH, openApi } from "./docs-openapi";
import { docsList, docText } from "./docs-text";
import { AGENT_PROMPT, INSTALL, MCP_URL, PRODUCTS, productHref } from "./marketing";
import { pricingText } from "./pricing-text";
import { QUESTIONS, WHAT_IS_ROLL } from "./questions";
import { FAMILIES, hasText, SITE, SITE_PAGES } from "./site-pages";
import { textHref } from "./site-family";
import { toolsText } from "./tools/text";

/**
 * The public pages as Markdown, for an agent or an assistant that reads one: `/pricing.md`, the
 * page's own address asked for with `Accept: text/markdown`, and all of them in `/llms-full.txt`.
 * Made from the data the pages show, so the two can't say different things. Only the server loads
 * it (start.ts).
 */

/** What a page says below its title and description, for each family in `FAMILIES`: nothing for a path that isn't its own. */
const TEXTS: ((path: string) => string | undefined)[] = [pricingText, docText, compareText, toolsText];

const START = `## Start

Paste this into your coding agent: "${AGENT_PROMPT}" It gives you a link to sign in or sign up, sets roll up and asks before it puts anything online. Or connect over MCP: ${MCP_URL}`;

const questions = () => `## Questions\n\n${QUESTIONS.map(({ q, a }) => `### ${q}\n\n${a}`).join("\n\n")}`;
const catalogue = () => PRODUCTS.map((p) => `- [${p.name}](${SITE}${productHref(p.slug)}): ${p.what}${p.status ? " Not open yet." : ""}`).join("\n");

function body(path: string): string | undefined {
  if (path === "/") return [WHAT_IS_ROLL, `## Products\n\n${catalogue()}`, questions(), START].join("\n\n");
  if (path === "/products") return [catalogue(), START].join("\n\n");
  if (path === "/download") return `Download it at ${SITE}/download. roll's command line is there as well:\n\n\`\`\`sh\n${INSTALL}\n\`\`\``;
  const product = PRODUCTS.find((p) => productHref(p.slug) === path);
  if (product)
    return [
      product.blurb,
      ...(product.status ? [product.status] : []),
      `- Works with: ${product.compat}\n- Used instead of: ${product.insteadOf}`,
      `## What it does\n\n${product.features.map((f) => `- **${f.title}.** ${f.body}`).join("\n")}`,
      START,
    ].join("\n\n");
  for (const text of TEXTS) {
    const said = text(path);
    if (said !== undefined) return said;
  }
}

/** A page as Markdown, or nothing when it isn't one of ours. */
export function pageText(path: string): string | undefined {
  if (!hasText(path)) return;
  const { title, description } = SITE_PAGES[path]!;
  return `${[`# ${title}`, `> ${description}`, `Page: ${SITE}${path}`, body(path)].filter(Boolean).join("\n\n")}\n`;
}

/** Everything in one file, for an assistant that takes it whole. */
export const llmsFull = () =>
  `${["# roll, all of it", `> ${WHAT_IS_ROLL}`, ...Object.keys(SITE_PAGES).filter(hasText).map((path) => pageText(path)!.trimEnd())].join("\n\n---\n\n")}\n`;

/** How much `accept` wants a type: its `q`, 0 when it isn't named. */
function wants(accept: string, type: string): number {
  for (const part of accept.split(",")) {
    const [name, ...params] = part.split(";").map((s) => s.trim().toLowerCase());
    if (name !== type) continue;
    const q = params.find((p) => p.startsWith("q="));
    return q ? Number(q.slice(2)) || 0 : 1;
  }
  return 0;
}

/** Whether a request would rather have Markdown than a page. No browser names it. */
export function prefersText(accept: string | null): boolean {
  const text = wants(accept ?? "", "text/markdown");
  return text > 0 && text >= wants(accept ?? "", "text/html");
}

/** The answer to a request for one of these, or nothing when it's for something else. */
export function textAnswer(pathname: string, accept: string | null): Response | undefined {
  if (pathname === "/llms-full.txt") return answer(llmsFull(), "text/plain", "/");
  if (pathname === "/docs/llms.txt") return answer(docsList(), "text/plain", "/docs");
  if (pathname === OPENAPI_PATH) return openApi();
  if (pathname === CATALOG_PATH) return apiCatalog();
  const named = Object.keys(SITE_PAGES).find((path) => textHref(path) === pathname);
  const path = named ?? (prefersText(accept) ? pathname : undefined);
  const text = path && pageText(path);
  if (text) return answer(text, "text/markdown", path);
}

const answer = (text: string, type: string, page: string) =>
  new Response(text, { headers: { "content-type": `${type}; charset=utf-8`, vary: "accept", link: `<${SITE}${page}>; rel="canonical"` } });

/** The pages of every family have their text: a family without one would answer with its title alone. */
export const silentPages = () => FAMILIES.flatMap((f) => Object.keys(f.pages)).filter((path) => hasText(path) && !body(path));
