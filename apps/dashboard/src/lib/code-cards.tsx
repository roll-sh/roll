import { serverCode } from "./code-server";
import type { Card } from "./og-card";

/**
 * The link previews of a repo's public pages (GitHub's cards): read anonymously, as a crawler
 * does, so a private repo (or one gone) is a generic card and its name never shows.
 */
const generic = (): Card => ({ kicker: "code", title: "A repository on roll", line: "roll code" });

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

export async function repoCard(full: string): Promise<Card> {
  const r = await serverCode().repo(full).catch(() => null);
  if (!r || r.visibility !== "public") return generic();
  const language = Object.entries(r.languages ?? {}).sort((a, b) => b[1] - a[1])[0]?.[0];
  const line = [r.description, language, plural(r.stars_count ?? 0, "star", "stars")].filter(Boolean).join("  ·  ");
  return { kicker: "code · repository", title: r.full_name, line };
}

export async function changeCard(full: string, number: number): Promise<Card> {
  const code = serverCode();
  const r = await code.repo(full).catch(() => null);
  const c = r?.visibility === "public" ? await code.change(full, number).catch(() => null) : null;
  if (!r || !c) return generic();
  const line = [r.full_name, c.author, c.state === "landed" ? "landed" : c.state === "closed" ? "closed" : c.draft ? "draft" : "open"].filter(Boolean).join("  ·  ");
  return { kicker: `code · pull request #${c.number}`, title: c.title, line };
}

export async function workCard(full: string, number: number): Promise<Card> {
  const code = serverCode();
  const r = await code.repo(full).catch(() => null);
  const w = r?.visibility === "public" ? await code.workItem(full, number).catch(() => null) : null;
  if (!r || !w) return generic();
  const line = [r.full_name, w.author?.name, w.state === "done" ? "done" : w.state === "closed" ? "closed" : "open", w.labels.slice(0, 3).join(", ")].filter(Boolean).join("  ·  ");
  return { kicker: `code · issue #${w.number}`, title: w.title, line };
}

/** A person's or org's profile: who, what they say, how many public repos (never a private count). */
export async function ownerCard(name: string): Promise<Card> {
  const o = await serverCode().owner(name).catch(() => null);
  if (!o) return { kicker: "code", title: "Someone on roll", line: "roll code" };
  const title = o.display_name || o.name;
  const line = [`@${o.name}`, o.bio, plural(o.repos.length, "public repository", "public repositories")].filter(Boolean).join("  ·  ");
  return { kicker: o.kind === "org" ? "code · organization" : "code · person", title, line };
}
