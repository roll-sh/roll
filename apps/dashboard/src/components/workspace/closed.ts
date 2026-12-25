import { searchOf, type Asked } from "../resource/address";
import { opensPage, type CardKind } from "../resource/page";

/** Where an app's page has each place of the new one. What isn't here has a tab of the same name. */
const tabs: Partial<Record<string, string>> = { overview: "", deployments: "", queries: "data", numbers: "metrics", alerts: "settings", backups: "settings", forms: "events" };
/** The same for a project's secrets. */
const views: Partial<Record<string, string>> = { compare: "compare", machines: "access", syncs: "syncs", sources: "credentials", keys: "keys", settings: "environments", activity: "audit" };

function secrets({ place, item, env, ask, from, into, folder, add }: Asked): Asked {
  if (place === "approvals") {
    const cut = ask?.lastIndexOf(":") ?? -1;
    const id = cut > 0 ? ask!.slice(cut + 1) : undefined;
    // Only a change can be picked out there. Those who ask to see a value stand above the changes.
    return { env: cut > 0 ? ask!.slice(0, cut) : env, tab: "requests", request: id?.startsWith("req_") ? id : undefined };
  }
  if (place === "compare") return { view: "compare", from, to: into };
  // There `env` wins over `view`, and only its log has a tab of one environment.
  if (place === "activity" && env) return { env, tab: "activity" };
  if (place && views[place]) return { view: views[place] };
  if (item) return { env, path: item.slice(0, item.lastIndexOf("/")) || undefined, key: item.slice(item.lastIndexOf("/") + 1) };
  return { env, path: folder && `/${folder}`, add: add === "one" ? "secret" : add };
}

/**
 * Where an address leads while its card's page isn't open yet: to the page there is today, on the part it
 * asks for. Nothing where the panel beside the canvas shows it. `href`: today's page of that card.
 * This goes once every kind's page is open.
 */
export function meanwhile(project: string, { card, ...asked }: Asked, href?: string): string | undefined {
  const kind = card?.split(":")[0] as CardKind | undefined;
  if (!card || !kind || opensPage(kind)) return;
  if (kind === "secrets") return `/dashboard/projects/${encodeURIComponent(project)}/secrets${searchOf(secrets(asked))}`;
  if (!asked.place) return;
  if (kind === "service") return `/dashboard/apps/${encodeURIComponent(card.slice(8))}${searchOf({ env: asked.env, tab: tabs[asked.place] ?? asked.place, q: asked.q })}`;
  return href;
}
