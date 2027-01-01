import { breadcrumbs, SITE, type Family, type SitePage } from "./site-family";

/**
 * roll.sh's documentation: its sections and the order of their pages. A page is
 * `src/content/docs/<section>/<slug>.md`, with its title and description in front matter; this has only
 * those (docs-front.ts), since it loads in the browser. The text is lib/docs-text.ts, on the server.
 */
const FRONT = import.meta.glob<Record<string, string>>("../content/docs/**/*.md", { query: "?front", import: "default", eager: true });

export interface DocPage {
  path: string;
  section: string;
  /** Its heading and its title in a search result. */
  title: string;
  /** Its name in the navigation, where the title is too long. */
  name: string;
  description: string;
  /** Where its text is, from the repository's root. */
  file: string;
}

export interface DocSection {
  slug: string;
  title: string;
  pages: DocPage[];
}

const section = (slug: string, title: string, pages: string): DocSection => ({
  slug,
  title,
  pages: pages.split(" ").map((page) => {
    const front = FRONT[`../content/docs/${slug}/${page}.md`];
    if (!front) throw new Error(`no docs page ${slug}/${page}.md`);
    return {
      path: `/docs/${slug}/${page}`,
      section: title,
      title: front.title!,
      name: front.name ?? front.title!,
      description: front.description!,
      file: `apps/dashboard/src/content/docs/${slug}/${page}.md`,
    };
  }),
});

export const DOCS: DocSection[] = [
  section("start", "Start", "what-is-roll with-your-agent by-hand projects beta-and-plans"),
  section("apps", "Apps", "deploy github docker variables domains logs-and-versions workers-and-cron sleep moving"),
  section("sandboxes", "Sandboxes and agents", "one-command whole-task coding-agents your-computer sleep-and-cost"),
  section("redis", "Redis", "create connect rest copies"),
  section("search", "Search", "create search-box algolia"),
  section("secrets", "Secrets", "getting-started run ci sdks moving"),
  section("more", "Previews, CI and gateway", "previews ci gateway gateway-clients"),
  section("access", "MCP and permissions", "connect approvals tokens"),
  section("reference", "Reference", "http-api limits problems"),
  section("cli", "Command line", "basics apps sandboxes redis search secrets secrets-rotation previews code ci access projects"),
];

export const DOC_PAGES: DocPage[] = DOCS.flatMap((s) => s.pages);
const BY_PATH = new Map(DOC_PAGES.map((p) => [p.path, p]));
export const docPage = (path: string) => BY_PATH.get(path);

/** What the docs' first page says above its list. */
export const DOCS_LEDE = "How to put an app online, run your coding agents in sandboxes and use everything else on roll. Each page does one job, with the commands to copy.";

const PICTURE = { picture: "docs", alt: "roll documentation. A command to copy, and what it answers." };
const HOME: SitePage = { title: "Documentation", shared: "roll documentation", description: DOCS_LEDE, ...PICTURE };

/** The docs as the site has its pages: the sitemap, the head of each, and a line a section in llms.txt. */
export const DOCS_FAMILY: Family = {
  title: "Docs",
  pages: { "/docs": HOME, ...Object.fromEntries(DOC_PAGES.map((p) => [p.path, { title: p.title, description: p.description, ...PICTURE }])) },
  listing: () =>
    [
      `What each page is about: ${SITE}/docs/llms.txt`,
      DOCS.map((s) => `- ${s.title}: ${s.pages.map((p) => `[${p.name}](${SITE}${p.path})`).join(", ")}`).join("\n"),
    ].join("\n\n"),
  facts: (path) => {
    const page = docPage(path);
    const trail: [string, string][] = [["Docs", "/docs"], ...(page ? ([[page.title, path]] as [string, string][]) : [])];
    const about = page ?? HOME;
    return {
      "@context": "https://schema.org",
      "@graph": [
        { "@type": "TechArticle", headline: about.title, description: about.description, url: SITE + path, isPartOf: { "@type": "WebSite", "@id": `${SITE}/#site` }, publisher: { "@id": `${SITE}/#roll` } },
        breadcrumbs(trail),
      ],
    };
  },
};
