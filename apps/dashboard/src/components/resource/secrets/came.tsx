import { useCallback, useMemo } from "react";
import { useKnown } from "@/lib/known";
import { Origin, useNamed } from "../values";
import { marks } from "./certs-form";
import { connections, kinds, type Known } from "./connections";
import type { Secret } from "./data";
import { MarkOf } from "./marks";
import { pathOf, read } from "./read";

type From = { kind: string; ref: string; field?: string };
/** Those roll keeps itself: they're under "Keys and certificates". */
const certs = { public_cert: ["public-certs", "web"], pki: ["cas", "ca"], ssh: ["ssh-cas", "ssh"] } as const;
export const certOf = (kind: string) => certs[kind as keyof typeof certs] as (typeof certs)[keyof typeof certs] | undefined;
const listOf = new Map<string, string>([...kinds.flatMap((k) => (k.link ? [[k.link, k.at] as const] : [])), ...Object.entries(certs).map(([kind, [at]]) => [kind, at] as const)]);

/**
 * What a linked value comes from, by its own name and mark: something on the canvas, or one of the project's sources.
 * Only the lists its secrets are made from are read: names and addresses from roll's records, open to every member and not written in Activity.
 */
export function useCame(project: string, secrets: readonly Secret[]) {
  const named = useNamed();
  const need = useMemo(() => [...new Set(secrets.flatMap((s) => Object.values(s.cells).flatMap((c) => (c?.link && listOf.get(c.link.kind)) || [])))].sort().join(), [secrets]);
  const heard = useKnown<Partial<Known> & Record<string, readonly { id: string; name: string }[]>>(need ? `${pathOf(project)}#from:${need}` : null, {
    every: 60_000,
    read: async () => Object.fromEntries(await Promise.all(need.split(",").map(async (f) => [f, await read<{ id: string; name: string }[]>(`${pathOf(project)}/${f}`)] as const))),
  }).value;
  const sources = useMemo(() => new Map(connections(heard ?? {}).map((c) => [c.id, c])), [heard]);
  const cert = useCallback((l: From) => heard?.[certOf(l.kind)?.[0] ?? ""]?.find((x) => x.id === l.ref), [heard]);
  const name = useCallback((l: From) => sources.get(l.ref)?.name ?? cert(l)?.name ?? named(l), [sources, cert, named]);
  const mark = useCallback(
    (l: From, size?: number) => {
      const from = sources.get(l.ref);
      const mark = from?.kind.mark ?? (certOf(l.kind) && marks[certOf(l.kind)![1]]);
      return mark ? <MarkOf mark={mark} size={size ?? 14} /> : <Origin kind={l.kind} size={size} />;
    },
    [sources],
  );
  /** The place that shows it, and which one there. */
  const leads = useCallback((l: From) => (sources.has(l.ref) ? { place: "sources", item: l.ref } : cert(l) ? { place: "keys", item: l.ref } : undefined), [sources, cert]);
  const source = useCallback((l: From) => sources.get(l.ref), [sources]);
  return useMemo(() => ({ name, mark, source, leads }), [name, mark, source, leads]);
}
export type Came = ReturnType<typeof useCame>;
/** What roll makes there anew: a login where one signs in, a key where it's one. */
export const itsOwn = (l: From) => (["saas", "rotator", "aws_iam_user"].includes(l.kind) || l.field === "private_key" ? "own key" : certOf(l.kind) ? "certificate" : "own login");
