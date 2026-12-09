import { useEffect } from "react";
import { titled } from "./head";

/**
 * The tab says what's open ("cache · Redis · roll"), once the page has loaded it: a route's `head()`
 * runs before a page's data, so its title is the product's ("Redis"), and the router writes it
 * again whenever a route's loader settles (a project's Logs tab after its prefetch). While the page
 * is mounted, its title is put back whenever the head's says something else; unmounted, the next
 * page's route decides.
 */
export function useTitle(title: string | null | undefined) {
  useEffect(() => {
    if (!title) return;
    const want = titled(title);
    const keep = () => {
      if (document.title !== want) document.title = want;
    };
    keep();
    const watch = new MutationObserver(keep);
    watch.observe(document.head, { subtree: true, childList: true, characterData: true });
    return () => watch.disconnect();
  }, [title]);
}
