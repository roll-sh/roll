// Addresses of what's on a canvas, apart from the page that follows them (address.ts): public pages link there too.
/** What an address asks of a page: its place, its range, its filters. Never anything that's stored. */
export type Asked = Readonly<Partial<Record<string, string>>>;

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
  return `/dashboard/open/${kind}/${kind === "repo" || kind === "ci" ? ref.replace("%2F", "/") : ref}${searchOf(asked)}`;
}
/** A card's page on a project's canvas. Without a project it's wherever that card is. */
export const cardHref = (project: string, card: string, asked: Asked = {}) => (project ? `/dashboard/projects/${encodeURIComponent(project)}${searchOf({ card, ...asked })}` : openHref(card, asked));
