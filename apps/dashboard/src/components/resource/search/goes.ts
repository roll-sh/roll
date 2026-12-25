import { confirmAction } from "@/components/confirm-dialog";
import { esJson, type SearchCluster } from "@/lib/search-api";
import { streamPolicy } from "@/lib/search-ism";
import { readKept } from "./stream-keeps";
import { inWords, keptOf, lengthOf } from "./stream-kept";

/** An ILM policy's answer: after how long it deletes ("30d"), or nothing when it never does. */
export function goesByIlm(answer: unknown, policy: string): string | undefined {
  const gone = (answer as Record<string, { policy?: { phases?: { delete?: { min_age?: string; actions?: { delete?: unknown } } } } } | undefined>)[policy]?.policy?.phases?.delete;
  return gone?.actions?.delete ? (gone.min_age ?? "") : undefined;
}
type State = { name: string; actions?: Record<string, unknown>[]; transitions?: { state_name: string; conditions?: { min_index_age?: string; min_rollover_age?: string } }[] };
/** The same of an ISM policy. "" when it deletes by something else than age. */
export function goesByIsm(answer: unknown): string | undefined {
  const states = (answer as { policy?: { states?: State[] } }).policy?.states ?? [];
  const last = states.filter((s) => s.actions?.some((a) => "delete" in a)).map((s) => s.name);
  if (!last.length) return undefined;
  const [to] = states.flatMap((s) => s.transitions ?? []).filter((t) => last.includes(t.state_name));
  return to?.conditions?.min_index_age ?? to?.conditions?.min_rollover_age ?? "";
}

/** After how long an index or a data stream that's there is deleted by itself: "" when nobody can say how long, nothing when it isn't. */
async function goesAfter(c: SearchCluster, name: string, stream: boolean): Promise<Omit<Goes, "name"> | undefined> {
  const at = encodeURIComponent(name);
  const os = c.flavor === "opensearch";
  let policy: string | null | undefined;
  if (stream) {
    const kept = await readKept(c, name);
    const { lasts } = keptOf(kept.lifecycle, kept.limits);
    if (!kept.policy) return lasts === undefined ? undefined : { after: lasts };
    policy = kept.policy;
  } else if (os) policy = streamPolicy(await esJson(c.id, "GET", `/_plugins/_ism/explain/${at}`));
  else policy = Object.values((await esJson<{ indices: Record<string, { policy?: string }> }>(c.id, "GET", `/${at}/_ilm/explain`)).indices)[0]?.policy;
  if (!policy) return undefined;
  const after = os ? goesByIsm(await esJson(c.id, "GET", `/_plugins/_ism/policies/${encodeURIComponent(policy)}`)) : goesByIlm(await esJson(c.id, "GET", `/_ilm/policy/${encodeURIComponent(policy)}`), policy);
  return after === undefined ? undefined : { after, policy };
}

export type Goes = { name: string; /** "30d", or "" when it isn't known. */ after: string; /** The policy that deletes it, where one does. */ policy?: string };
export const goesSaid = ([one, ...more]: readonly Goes[]) =>
  more.length
    ? `They won't be deleted by themselves, as ${new Intl.ListFormat("en").format([one, ...more].slice(0, 3).map((g) => g.name))}${more.length > 2 ? " and others" : ""} here are.`
    : `It won't be deleted by itself, as ${one!.name} is${one!.after && lengthOf(one!.after) > 0 ? ` after ${inWords(one!.after)}` : ""}.`;

/** Asked only where what's here is deleted by itself: a copy beside it leaves that behind, so it stays and is paid for until somebody deletes it. */
export async function asksToKeep(goes: readonly Goes[]) {
  if (!goes.length) return true;
  return confirmAction(goes.length > 1 ? `Bring them back beside today's? ${goesSaid(goes)}` : `Bring ${goes[0]!.name} back beside today's? ${goesSaid(goes)}`, { action: goes.length > 1 ? "Bring them back" : "Bring it back", danger: false, startsOnYes: "It's a copy beside today's, and can be deleted" });
}
/** Of the ones that are here, those that go by themselves. What can't be read doesn't stop anybody. */
export async function goesOf(c: SearchCluster, here: readonly { name: string; stream: boolean }[]) {
  const all = await Promise.all(here.map(async ({ name, stream }) => ({ name, ...(await goesAfter(c, name, stream).catch(() => undefined)) })));
  return all.filter((g): g is Goes => g.after !== undefined);
}
/** Said once it's back beside today's, so nobody wonders in a year why it's still there and costs money. */
export function staysSaid(os: boolean, many: boolean, goes: readonly Goes[] = []) {
  const theirs = goes.filter((g) => g.policy).slice(0, 3).map((g) => `${g.name} has ${g.policy}`);
  const kind = os ? "index state management" : "lifecycle";
  return `${many ? `Those beside today's have no ${kind} policy, so nothing deletes them by itself.` : `It has no ${kind} policy, so nothing deletes it by itself.`}${theirs.length ? ` Today's ${new Intl.ListFormat("en").format(theirs)}.` : ""}`;
}
