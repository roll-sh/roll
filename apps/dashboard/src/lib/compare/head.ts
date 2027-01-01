import { faqPage } from "../site-family";
import { siteHead } from "../site-pages";
import { OTHERS } from "./others";
import { alternativesHref, compareHref } from "./pages";
import { RECORDS } from "./records";

/** A comparison page's head, with the questions it shows as schema.org has them. They come from the records, which only these pages load. Nothing for an address no page has. */
export function compareHead(path: string) {
  const asked = [...Object.entries(RECORDS).map(([slug, r]) => [compareHref(slug), r.questions] as const), ...Object.entries(OTHERS).map(([slug, a]) => [alternativesHref(slug), a.questions] as const)].find(([href]) => href === path)?.[1];
  if (!asked) return null;
  const head = siteHead(path);
  return { ...head, meta: [...head.meta, { "script:ld+json": { "@context": "https://schema.org", ...faqPage(asked.map(({ q, a }) => ({ q, a: a.replaceAll("`", "") }))) } }] };
}
