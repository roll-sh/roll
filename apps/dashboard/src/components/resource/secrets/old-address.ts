import type { Search } from "@/lib/search";
import { cardHref, type Asked } from "../address";

/** Where each view of the page before this one is here. What isn't named was on its first page, or is now. */
const views: Partial<Record<string, Asked>> = {
  compare: { place: "compare" },
  environments: { place: "settings", item: "environments" },
  access: { place: "machines" },
  syncs: { place: "syncs" },
  credentials: { place: "sources" },
  keys: { place: "keys" },
  events: { place: "activity" },
  audit: { place: "activity" },
};
const tabs: Partial<Record<string, string>> = { requests: "approvals", activity: "activity", credentials: "keys" };

/** What `/dashboard/projects/{id}/secrets?…` asked for, here. The CLI prints such addresses, and mails and chats have them. */
export function fromOld({ view, tab, env, path, key, keys, from, to, request, reveal, add }: Search): Asked {
  const folder = path?.replace(/^\/+|\/+$/g, "");
  const at = (k: string) => `/${folder ? `${folder}/` : ""}${k}`;
  if (view === "compare") return { ...views.compare, from, into: to, only: keys?.split(",").map(at).join(",") };
  if (view && views[view]) return { ...views[view], env };
  // One request in a mail or a chat: to change something, or to see it.
  const asked = request ?? reveal;
  // Who was refused some values came to ask for them: for one at the secret itself, for several or a whole folder in one question.
  if (tab === "requests" && !asked && env && (keys || path)) return keys && !keys.includes(",") ? { env, item: at(keys) } : { place: "approvals", env, see: [env, `/${folder ?? ""}`, ...(keys ? [keys] : [])].join(":") };
  if (tab && tabs[tab]) return { place: tabs[tab], env, ask: tab === "requests" && env && asked ? `${env}:${asked}` : undefined };
  if (key) return { env, item: at(key) };
  return { env, folder, add: add === "secret" ? "one" : add };
}

/** Where it leads. */
export const newAddress = (project: string, search: Search) => cardHref(project, "secrets", fromOld(search));
