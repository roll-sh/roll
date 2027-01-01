import { faqPage } from "../site-family";
import { siteHead } from "../site-pages";
import type { ToolSlug } from "./tools";
import { WORDS } from "./words/all";

/** A tool's head, with the questions its page shows as data, and the moment the server drew it at. */
export async function toolHead(slug: ToolSlug) {
  const { words } = await WORDS[slug]();
  const head = siteHead(`/tools/${slug}`);
  for (const m of head.meta) if ("script:ld+json" in m) (m["script:ld+json"] as { "@graph": object[] })["@graph"].push(faqPage(words.questions));
  return { head, now: Date.now() };
}
