import type { Repo } from "./code-api";
import { CARD, pageHead } from "./head";

/** A page's own URL on the site the API says repos live at (`web_url`'s origin): its canonical. */
export function canonicalOn(webUrl: string, pathname: string): string | undefined {
  try {
    return new URL(pathname, webUrl).href;
  } catch {
    return undefined;
  }
}

/** A body's first words for a link preview: Markdown's marks dropped, one line, at most `max` characters. */
export function excerpt(body: string, max = 200): string {
  const prose = body.replace(/```[\s\S]*?```/g, " ");
  // Only a comment that ends is one, and the first words are near the start.
  const end = prose.lastIndexOf("-->") + 3;
  const text = (end > 2 ? prose.slice(0, end).replace(/<!--[\s\S]*?-->/g, " ") + prose.slice(end) : prose)
    .slice(0, 5000)
    .replace(/!\[[^\]]*\]\([^)]*\)/g, " ")
    .replace(/\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/^\s{0,3}(#{1,6}|>|[-*+]|\d+\.)\s+/gm, "")
    .replace(/[`*_~]/g, "")
    .replace(/\s+/g, " ")
    .trim();
  return text.length > max ? `${text.slice(0, max - 1).trimEnd()}…` : text;
}

/** What a page of a repo says in a link preview besides the repo's own: its text and its card. */
export interface RepoHeadOptions {
  /** The page's own description (a pull request's or issue's body); the repo's otherwise. */
  description?: string;
  /** The page's card under the repo's path ("changes/12"); the repo's card otherwise. */
  card?: string;
}

/**
 * The head of a public repo page: "<title> · owner/repo · roll", a description and a large card
 * for previews (the repo's, or the page's own), the page's canonical URL, and noindex for anything
 * that isn't public. Nothing (the root's head) when the page is a 404 and there's no repo.
 */
export function repoHead(match: { pathname: string; context: { repo?: Repo } }, title?: string, o: RepoHeadOptions = {}) {
  const r = match.context.repo;
  if (!r) return {};
  const full = r.full_name;
  const description = o.description || r.description || `${full} on roll — keep the code rolling.`;
  const fullTitle = title ? `${title} · ${full}` : full;
  const url = canonicalOn(r.web_url, match.pathname);
  const isPublic = r.visibility === "public";
  // Only a public repo's pages name a card: anyone else's would be generic anyway.
  const src = isPublic ? canonicalOn(r.web_url, `/${full}/${o.card ? `${o.card}/` : ""}opengraph-image`) : undefined;
  const image = src ? { url: src, ...CARD, alt: title ? `${title}, in ${full}` : full } : undefined;
  return pageHead({
    title: fullTitle,
    description,
    canonical: url,
    og: { title: fullTitle, description, url, type: "website", image },
    twitter: { card: image ? "summary_large_image" : "summary", title: fullTitle, description },
    noindex: !isPublic,
  });
}
