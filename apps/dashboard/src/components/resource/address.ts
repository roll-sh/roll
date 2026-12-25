import { createContext, useContext, useMemo } from "react";
import type { AnyRouter } from "@tanstack/react-router";

type To = { href: string; replace?: boolean };
/** What an address asks of a page: its place, its range, its filters. Never anything that's stored. */
export type Asked = Readonly<Partial<Record<string, string>>>;
/** What changes; `null` takes a key out. */
export type Change = Readonly<Record<string, string | null | undefined>>;

/** These go along from place to place on one page. Everything else belongs to the place it was set in. */
const along = ["card", "branch", "env", "range", "to", "at", "note"];

/** Readable: a card's `postgres:prj_x` and a repository's `acme/shop` stay as they are. */
const word = (v: string) => encodeURIComponent(v).replace(/%3A/g, ":").replace(/%2F/g, "/").replace(/%20/g, "+");
export function searchOf(asked: Asked) {
  const said = Object.entries(asked).filter((e): e is [string, string] => !!e[1]);
  return said.length ? "?" + said.map(([k, v]) => word(k) + "=" + word(v)).join("&") : "";
}
export const askedOf = (search: string): Asked => Object.fromEntries(new URLSearchParams(search));

/** Opens it wherever it is: on its project's canvas, or by itself where it's on none. `branch=` takes an id or a name. */
export function openHref(card: string, asked: Asked = {}) {
  const cut = card.indexOf(":");
  const [kind, ref] = [card.slice(0, cut), encodeURIComponent(card.slice(cut + 1))];
  // A repository's address reads as it does everywhere else.
  return `/dashboard/open/${kind}/${kind === "repo" ? ref.replace("%2F", "/") : ref}${searchOf(asked)}`;
}
/** A card's page on a project's canvas. Without a project it's wherever that card is. */
export const cardHref = (project: string, card: string, asked: Asked = {}) => (project ? `/dashboard/projects/${encodeURIComponent(project)}${searchOf({ card, ...asked })}` : openHref(card, asked));
/** The branch an address asks for, by its name or its id. */
export const asksFor = (asked: Asked) => (b: { id: string; name: string }) => b.name === asked.branch || b.id === asked.branch;

export function changed(asked: Asked, change: Change): Asked {
  const moves = change.place !== undefined && change.place !== (asked.place ?? null);
  const next: Record<string, string | undefined> = moves ? Object.fromEntries(Object.entries(asked).filter(([k]) => along.includes(k))) : { ...asked };
  for (const [k, v] of Object.entries(change)) {
    if (v) next[k] = v;
    else delete next[k];
  }
  return next;
}

/**
 * Which card is open and what its page shows, as the address has it (`?card=postgres:prj_x&place=tables`).
 * A change shows here at once, in the click that made it. The browser's address follows two frames
 * later, so Back works right away, and the router, which draws more than this page, when everything
 * stands still again.
 */
export class Address {
  search: string;
  path: string;
  /** Nobody pressed anything here yet: what's open is what the address asked for. */
  came = true;
  /** Where each card's page was last. */
  private pages = new Map<string, string>();
  private readers = new Set<() => void>();
  private later?: ReturnType<typeof setTimeout>;
  private off = () => {};

  /** `only`: the one card it's of, where its path says so and not `?card=`. */
  constructor(
    private router: AnyRouter,
    readonly only?: string,
  ) {
    const { pathname, search } = router.history.location;
    this.path = pathname;
    this.search = search;
    this.keep();
  }
  get = () => this.search;
  /** The card that's open. */
  card = () => this.only ?? askedOf(this.search).card;
  of = (card: string) => this.pages.get(card) ?? (this.only ? "" : searchOf({ card }));
  /** Where it leads. From the page of one card alone, another card is somewhere else. */
  href = (asked: Asked) => {
    if (!this.only) return this.path + searchOf(asked);
    const { card = this.only, ...rest } = asked;
    return card === this.only ? this.path + searchOf(rest) : openHref(card, rest);
  };
  /** Its page is closed: it opens on its overview the next time. */
  rest = (card: string) => void this.pages.delete(card);
  private keep() {
    const card = this.card();
    if (card) this.pages.set(card, this.search);
  }
  subscribe = (read: () => void) => {
    if (!this.readers.size)
      this.off = this.router.history.subscribe(() => {
        const { pathname, search } = this.router.history.location;
        if (pathname === this.path) this.set(search);
      });
    this.readers.add(read);
    return () => {
      this.readers.delete(read);
      if (!this.readers.size) this.off();
    };
  };
  private set(search: string) {
    if (search === this.search) return;
    this.search = search;
    this.keep();
    this.readers.forEach((read) => read());
  }
  private settle = () => {
    // Its page is gone: the address is somebody else's now.
    if (!this.readers.size) return;
    if (document.querySelector(".rp-page[data-moving]")) this.wait();
    else {
      // What `resetScroll: false` does. Otherwise it puts everything on the page that scrolls back to
      // where it was a moment ago, also what's being scrolled right now.
      this.router._scroll.n = false;
      // The router watches this one and reads the address again.
      window.history.replaceState(window.history.state, "");
    }
  };
  private wait() {
    clearTimeout(this.later);
    this.later = setTimeout(this.settle, 220);
  }
  visit = (to: To) => {
    const [path, search = ""] = to.href.split("?");
    if (path !== this.path) return void this.router.navigate(to);
    if (to.href === this.path + this.search) return;
    this.came = false;
    this.set(search && "?" + search);
    const soon = (run: () => void) => requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(run)));
    soon(() => {
      const key = Math.random().toString(36).slice(2, 10);
      const index = window.history.state?.__TSR_index ?? 0;
      // The browser's own, which the router doesn't hear.
      History.prototype[to.replace ? "replaceState" : "pushState"].call(window.history, { key, __TSR_key: key, __TSR_index: to.replace ? index : index + 1 }, "", to.href);
      this.wait();
    });
  };
  open = (card: string, more?: Change) => {
    this.rest(card);
    this.visit({ href: this.href(changed({ card }, more ?? {})) });
  };
  close = () => this.visit({ href: this.only ? "/dashboard" : this.path });
}

/** One opened page's own part of the address, also while it's on its way out. */
export const Here = createContext<{ address: Address; search: string } | null>(null);

export type PageAddress = {
  /** What it asks of this page. A key that isn't there is that key's default. */
  asked: Asked;
  /** It came with the address, so nobody has asked for anything yet: open nothing that's stored for it. */
  came: boolean;
  /** Changes it: a new step for Back, or `replace` for what isn't worth one (typing, a hover). */
  go: (change: Change, replace?: boolean) => void;
  /** The link to it changed so, for `href`s and to copy. */
  link: (change?: Change) => string;
  /** Goes to a page of its own. Back returns to this one as it was left. */
  leave: (href: string) => void;
};
/** The opened page's address, read and changed. Another place drops what belonged to the last one. */
export function usePageAddress(): PageAddress {
  const here = useContext(Here);
  if (!here) throw new Error("usePageAddress is for the page of an opened card");
  const { address, search } = here;
  return useMemo(() => {
    const asked = askedOf(search);
    const link = (change: Change = {}) => address.href(changed(asked, change));
    return { asked, came: address.came, link, go: (change, replace) => address.visit({ href: link(change), replace }), leave: (href) => address.visit({ href }) };
  }, [address, search]);
}
