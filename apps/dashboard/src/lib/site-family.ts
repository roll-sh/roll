import { COMPANY } from "./company";
import { GITHUB_REPO } from "./own-stars";

/** What a family of public pages (`FAMILIES`, lib/site-pages.ts) is made of, apart from it so that a family can import this. */
export const SITE = "https://roll.sh";

export interface SitePage {
  /** Under 60 characters with " · roll": a search result cuts off the rest. */
  title: string;
  /** Under 160, for the same reason. */
  description: string;
  /** Its picture in `public/opengraph-image/` (scripts/marketing-shots/link-cards.mjs), and what's on it. */
  picture: string;
  alt: string;
  /** What a shared link says, where it isn't the title. */
  shared?: string;
}

/** Pages that belong together: the sitemap, `llms.txt` and each page's head come from it. What they say as text is `TEXTS` (lib/site-text.ts). */
export interface Family {
  /** Its heading in `llms.txt`. */
  title: string;
  pages: Record<string, SitePage>;
  /** What `llms.txt` has for it, where a line for each page would be too long. */
  listing?: () => string;
  /** What schema.org has for one of them. */
  facts?: (path: string) => object | undefined;
}

export const HOME_PICTURE = { picture: "home", alt: "The cloud your agents ship to. Three bots at work on their laptops." };

/** roll, as schema.org has a company. */
export const organization = {
  "@type": "Organization",
  "@id": `${SITE}/#roll`,
  name: "roll",
  legalName: COMPANY.name,
  url: `${SITE}/`,
  logo: `${SITE}/apple-touch-icon.png`,
  email: COMPANY.email,
  sameAs: [`https://github.com/${GITHUB_REPO}`],
};

/** Where a page is, from the home page down to itself. */
export const breadcrumbs = (trail: [name: string, path: string][]) => ({
  "@type": "BreadcrumbList",
  itemListElement: [["roll", "/"], ...trail].map(([name, path], i) => ({ "@type": "ListItem", position: i + 1, name, item: SITE + path })),
});

/** Questions with their answers, which the page has to show too. */
export const faqPage = (questions: readonly { q: string; a: string }[]) => ({
  "@type": "FAQPage",
  mainEntity: questions.map(({ q, a }) => ({ "@type": "Question", name: q, acceptedAnswer: { "@type": "Answer", text: a } })),
});

/** A page's address as text (`lib/site-text.ts`): `/pricing.md`, and `/index.md` for the home page. */
export const textHref = (path: string) => (path === "/" ? "/index.md" : `${path}.md`);
