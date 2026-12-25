import { useEffect } from "react";
import { useRouter } from "@tanstack/react-router";
import { askedOf, changed, searchOf } from "../../resource/address";
import { closeTeam, inColumn, openTeam, useTeamOpen, type Open } from "./open";
import { linked } from "./role";

/** What's open, as the address says it (`?team=people`, `?team=svc_x/alr_y`). Never what somebody typed in it. */
export const keyOf = (up: Open) => (up.what === "people" || up.what === "deploys" || up.what === "role" ? up.what : up.what === "ask" ? `ask/${up.id}` : up.what === "happened" ? (up.wrongs ? "problems" : up.all ? "everything" : "changed") : `${up.card.slice(up.card.indexOf(":") + 1)}/${up.alert}`);
export function openOf(key: string): Open | null {
  if (key === "people" || key === "deploys" || key === "role") return { what: key };
  if (key === "problems") return { what: "happened", all: true, wrongs: true };
  if (key === "changed" || key === "everything") return { what: "happened", all: key === "everything" };
  if (/^ask\/apr_\w+$/.test(key)) return { what: "ask", id: key.slice(4) };
  const [, service, alert] = /^(svc_\w+)\/(alr_\w+)$/.exec(key) ?? [];
  return service ? { what: "problem", card: `service:${service}`, alert } : null;
}
/** The link to it, for somebody else. */
export const linkTo = (project: string, up: Open) => `${location.origin}/dashboard/projects/${encodeURIComponent(project)}${searchOf({ team: keyOf(up) })}`;

/** What the address was last told. */
let told: string | undefined;
/** The page's own address writes itself up to this long after a press. */
const SETTLED = 300;

/** Keeps what's open in the address and opens what the address names: a link, Back, a reload. */
export function useTeamAddress() {
  const { history } = useRouter();
  const up = useTeamOpen();
  const want = up ? keyOf(up) : undefined;
  useEffect(() => {
    let later: ReturnType<typeof setTimeout> | undefined;
    const put = (replace: boolean) => {
      later = setTimeout(() => {
        later = undefined;
        told = want;
        const asked = askedOf(location.search);
        if (asked.team === want) return;
        const href = location.pathname + searchOf(changed(asked, { team: want })) + location.hash;
        if (replace || !want) history.replace(href);
        else history.push(href);
      }, SETTLED);
    };
    const follow = (was?: string) => {
      const { team, card } = askedOf(history.location.search);
      if (later || team === want) return;
      const named = team ? openOf(team) : null;
      if (named) return openTeam(named);
      if (!up) return;
      // A card's page opened over the column: it's still there once that page is closed.
      if (inColumn(up) && card) return;
      if (inColumn(up) && was) return put(true);
      closeTeam();
    };
    /** A link to the old Members page that asks for a role: it opens here, and what it asked for leaves the address. */
    const led = () => {
      const { pathname, search, hash } = history.location;
      // An invite's address is behind the `#`: no server's log ever has it.
      const to = /\/members\/?$/.test(pathname) ? (linked(search) ?? linked(hash.replace(/^#/, ""))) : null;
      if (!to) return false;
      history.replace(pathname.replace(/\/members\/?$/, ""));
      openTeam(to);
      return true;
    };
    let card = askedOf(history.location.search).card;
    // What's just been pressed goes into the address; what the address says on arrival opens.
    if (led()) {
      // Its own address follows, once it's open.
    } else if (told !== want) put(false);
    else follow();
    const off = history.subscribe(() => {
      if (led()) return;
      const was = card;
      card = askedOf(history.location.search).card;
      follow(was);
    });
    return () => {
      off();
      clearTimeout(later);
    };
  }, [history, want]);
}
