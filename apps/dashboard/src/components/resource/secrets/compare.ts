import type { Cell, Environment, PromoteRow } from "@/lib/secrets-api";
import { itsOwn } from "./came";
import { same, type Secret } from "./data";

/** How one name stands in two environments. `unseen`: whoever looks can't tell. */
export type How = "missing" | "differs" | "only" | "same" | "unseen";
export type Pair = { s: Secret; how: How; a: Cell | null | undefined; b: Cell | null | undefined; /** What the server would write to copy it, where it can be copied. */ row?: PromoteRow };

/** Every name that's in either, by name. `plan` is what the server would copy, by the secret's id. */
export function across(secrets: readonly Secret[], from: string, to: string, plan?: ReadonlyMap<string, PromoteRow>): Pair[] {
  return secrets
    .flatMap((s): Pair[] => {
      const a = s.cells[from], b = s.cells[to];
      if (!a && !b) return [];
      const row = plan?.get(s.id), stands = how(a, b, row);
      return [{ s, a, b, how: stands, row: stands === "same" ? undefined : row }];
    })
    .sort((x, y) => x.s.key.localeCompare(y.s.key, undefined, { numeric: true }) || x.s.path.localeCompare(y.s.path));
}
function how(a: Pair["a"], b: Pair["b"], row?: PromoteRow): How {
  if (a === undefined || b === undefined) return "unseen";
  if (!a) return "only";
  if (!b) return "missing";
  // Compared only by somebody who can see both.
  if (!a.link && !b.link && (!a.fp || !b.fp)) return "unseen";
  // From the same place each has a login of its own there, which nobody means by "not the same".
  return same(a, b) && !(a.link ? row?.what.some((w) => abouts.has(w)) : row) ? "same" : "differs";
}

const abouts = new Map<string, string>([["comment", "note"], ["tags", "tags"], ["expiry", "last day"]]);
/** Same value, and only what's written about it differs. */
export const onlyAbout = (p: Pair) => (p.row && p.how === "differs" && same(p.a, p.b) ? p.row.what.flatMap((w) => abouts.get(w) ?? []) : []);

/** Why it's probably meant to differ, in words that name the two. The server's reasons are for a terminal. */
export function onPurpose({ row, a, b, how }: Pair, from: string, to: string): string | undefined {
  if (how === "same") return a?.link?.mode === "managed" ? `Each has its ${itsOwn(a.link)}` : undefined;
  if (row && how === "missing" && a?.link?.mode === "managed") return `${to} gets its own`;
  if (!row?.per_environment) return undefined;
  if (b?.link) return `${to} has its own`;
  if (a?.link) return a.link.mode !== "managed" ? `${to} would use ${from}'s` : `${to} would get its own`;
  return "Usually its own in each";
}

/** What's ticked before anybody ticks: what's missing there, and never something that would be replaced. Those somebody came with are taken as they are. */
export const starts = (p: Pair, came: boolean) => !!p.row && (came || (p.how === "missing" && !p.row.per_environment));

/** The two compared when nothing says which: into the first that's protected, from the one that stands nearest to it. */
export function two(envs: readonly Environment[], from?: string, to?: string): [Environment, Environment] | undefined {
  if (envs.length < 2) return undefined;
  const at = (slug?: string) => envs.find((e) => e.slug === slug);
  const into = at(to) ?? envs.find((e) => e.protected && e.slug !== from) ?? envs.find((e) => e.slug !== from)!;
  const near = [...envs].filter((e) => e !== into).sort((x, y) => Number(x.protected) - Number(y.protected) || Math.abs(envs.indexOf(x) - envs.indexOf(into)) - Math.abs(envs.indexOf(y) - envs.indexOf(into)));
  const out = at(from);
  return [out && out !== into ? out : near[0], into];
}

/** Where two short values part: what's the same at both ends, and what isn't between them. */
export function parts(a: string, b: string): [[string, string, string], [string, string, string]] {
  const most = Math.min(a.length, b.length);
  let head = 0, tail = 0;
  while (head < most && a[head] === b[head]) head++;
  while (tail < most - head && a[a.length - 1 - tail] === b[b.length - 1 - tail]) tail++;
  const cut = (v: string): [string, string, string] => [v.slice(0, head), v.slice(head, v.length - tail), v.slice(v.length - tail)];
  return [cut(a), cut(b)];
}
