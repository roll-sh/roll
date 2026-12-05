import type { Repo } from "./code-api";
import { pageHead } from "./head";

/** A page's own URL on the site the API says repos live at (`web_url`'s origin): its canonical. */
export function canonicalOn(webUrl: string, pathname: string): string | undefined {
  try {
    return new URL(pathname, webUrl).href;
  } catch {
    return undefined;
  }
}

/**
 * The head of a public repo page: "<title> · owner/repo · roll", the repo description for
 * previews, the page's canonical URL, and noindex for anything that isn't public. Nothing (the
 * root's head) when the page is a 404 and there's no repo.
 */
export function repoHead(match: { pathname: string; context: { repo?: Repo } }, title?: string) {
  const r = match.context.repo;
  if (!r) return {};
  const full = r.full_name;
  const description = r.description ?? `${full} on roll — keep the code rolling.`;
  const fullTitle = title ? `${title} · ${full}` : full;
  const url = canonicalOn(r.web_url, match.pathname);
  return pageHead({
    title: fullTitle,
    description,
    canonical: url,
    og: { title: fullTitle, description, url, type: "website" },
    twitter: { card: "summary", title: fullTitle, description },
    noindex: r.visibility !== "public",
  });
}
