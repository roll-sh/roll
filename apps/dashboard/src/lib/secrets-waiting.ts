/**
 * What waits for the signed-in person's yes in a project's secrets: a change to make, or somebody who
 * wants to see a value. Asked by the shared count (home-waiting.ts), so it's its own small file. roll
 * answers it from its own records: names only, no value is opened and nothing is written in Activity.
 */

import { opensPage } from "@/components/resource/page";
import type { ChangeRequest, Environment, RevealRequest } from "@roll/secrets/types";
import { callQuiet } from "./roll-api";
import type { WorkspaceProject } from "./workspace-api";

/** One thing to say yes or no to: where, which, who wants it and what they want. Names only. */
export interface SecretAsk {
  env: string;
  id: string;
  /** As the server names them: `usr_…`, or a token. */
  by: string;
  /** "change" and "STRIPE_KEY". */
  does: string;
  what: string;
  /** What the environment is called. */
  where: string;
  /** When it was asked (ms). */
  at: number;
  /** To see values, not to change any. */
  look?: true;
}

const secrets = (names: readonly string[]) => (names.length === 1 ? names[0] : `${names.length} secrets`);
function wantsChanged({ action, items }: ChangeRequest): Pick<SecretAsk, "does" | "what"> {
  if (action === "delete_environment") return { does: "delete", what: "the environment" };
  const verbs = new Set(items.map((i) => (i.what.includes("deleted") ? "delete" : i.what.includes("added") ? "add" : "change")));
  return { does: action === "rotate" ? "rotate" : verbs.size === 1 ? [...verbs][0] : "change", what: secrets(items.map((i) => i.key)) };
}
const wantsSeen = ({ kind, keys, path }: RevealRequest): Pick<SecretAsk, "does" | "what"> =>
  kind === "lasting" ? { does: "let something read", what: "the secrets" } : { does: "see", what: keys?.length ? secrets(keys) : path === "/" ? "every secret" : `everything in ${path.slice(1)}` };

const enc = encodeURIComponent;

/** At most four reads at a time, whatever number of projects is asked about. */
let free = 4;
const queue: (() => void)[] = [];
async function read<T>(path: string): Promise<T> {
  if (free) free--;
  else await new Promise<void>((go) => queue.push(go));
  try {
    return await callQuiet<T>(path);
  } finally {
    const next = queue.shift();
    if (next) next();
    else free++;
  }
}

/**
 * Only an admin or an owner can approve, so nobody else is asked about. roll's own admin has no role in any project and may answer in
 * all of them: they're asked about in their own, their orgs' (`ours`) and the operator's, not in every customer's.
 */
export const mayApprove = (p: Pick<WorkspaceProject, "role" | "owner">, ours: ReadonlySet<string>) => (p.role ? p.role === "owner" || p.role === "admin" : !p.owner || ours.has(p.owner));

export async function secretAsks(project: string): Promise<SecretAsk[]> {
  const at = `/v1/secrets/projects/${enc(project)}/environments`;
  const envs = (await read<Environment[]>(at)).filter((e) => e.kind === "standard");
  const each = await Promise.all(
    envs.map(async (e) => {
      const [changes, looks] = await Promise.all([
        read<{ requests: ChangeRequest[] }>(`${at}/${enc(e.slug)}/requests?state=open&limit=50`).then((r) => r.requests.filter((c) => c.waiting_on_you && c.may_review !== false)),
        e.reveal_approval ? read<RevealRequest[]>(`${at}/${enc(e.slug)}/reveal-requests?state=open`).then((all) => all.filter((l) => l.state === "open" && l.may_decide)) : [],
      ]);
      const place = { env: e.slug, where: e.name };
      return [...changes.map((c) => ({ ...place, id: c.id, by: c.by, at: c.at, ...wantsChanged(c) })), ...looks.map((l) => ({ ...place, id: l.id, by: l.by, at: l.created_at, look: true as const, ...wantsSeen(l) }))];
    }),
  );
  return each.flat();
}

/** Where they're answered: the one, or all of them. */
export function secretAsksAt(project: string, asks: readonly Pick<SecretAsk, "env" | "id" | "look">[], opens = opensPage("secrets")) {
  const one = asks.length === 1 ? asks[0] : undefined;
  if (opens) return `/dashboard/projects/${enc(project)}?card=secrets&place=approvals${one ? `&ask=${enc(`${one.env}:${one.id}`)}` : ""}`;
  // Until its page opens: today's lists them by environment, those to see a value first, and can only pick out a change.
  return `/dashboard/projects/${enc(project)}/secrets${asks.length ? `?env=${enc(asks[0].env)}&tab=requests` : ""}${one && !one.look ? `&request=${enc(one.id)}` : ""}`;
}
