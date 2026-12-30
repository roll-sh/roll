import { Link as RouterLink, type LinkComponentProps } from "@tanstack/react-router";
import { useContext, type MouseEvent } from "react";
import { PanelLinks, isExpandedPage, openTeammate, panelViewOf } from "@/lib/bots-panel";
import { parseSearch } from "@/lib/search";
import { hintIn } from "@/lib/signed-in-hint";

type Props = Omit<LinkComponentProps<"a">, "to" | "href" | "search" | "hash" | "params" | "from"> & { href: string };

/**
 * A router link to a URL the page has built, which is how roll's links are written
 * (`changesetHref(…)`, `/dashboard/agents?demo`): a path with its query and hash, handed to the
 * router's `href` option, or a query on the current page (`?state=landed`; `?` for none).
 * Navigation, preloading and the active state are TanStack's.
 *
 * Inside the dashboard's frame, a plain click on a link to a bot (its page, one of its sessions,
 * Needs you, or the profile of a bot the viewer works with) opens the teammate panel beside the
 * page instead (lib/bots-panel.ts); the address stays the link's, for a new tab or a copy. On the
 * panel's own expanded pages links go where they say.
 */
export function Link({ href, onClick, ...props }: Props) {
  const shell = useContext(PanelLinks);
  const target = href.startsWith("?") ? { to: ".", search: parseSearch(href) } : { href };
  const click = (e: MouseEvent<HTMLAnchorElement>) => {
    onClick?.(e);
    if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || props.target === "_blank") return;
    // Signed in, the marketing page is loaded whole: Safari reloads one the router opened as if its
    // address had been typed, and that goes to the app (`homeOrApp`, lib/public-pages.ts).
    if (href === "/" && window.location.pathname !== "/" && hintIn(document.cookie)) {
      e.preventDefault();
      window.location.assign("/");
      return;
    }
    if (!shell) return;
    if (isExpandedPage(window.location.pathname)) return;
    const view = panelViewOf(href);
    if (!view) return;
    e.preventDefault();
    openTeammate(view);
  };
  return <RouterLink {...(props as LinkComponentProps<"a">)} {...(target as LinkComponentProps<"a">)} onClick={click} />;
}
