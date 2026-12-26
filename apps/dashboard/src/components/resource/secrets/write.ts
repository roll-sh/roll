import { useCallback, useMemo, useState } from "react";
import { usePeople } from "@/components/secrets/people";
import { noticeFailed, showNotice } from "@/lib/notice";
import { canNow } from "@/lib/project-can";
import { toDo } from "@/lib/reauth";
import { needsApproval, SecretsError, type Applied, type Batch, type ChangeRequest, type Op } from "@/lib/secrets-api";
import { canDo } from "@/lib/workspace-api";
import { sayWaits, useWaitsFor } from "./approvers";
import { adds } from "./back";
import { useApi, type Project } from "./data";
import { first, listed, upper, when } from "./words";

/** `by`: the server's own way to do it in one go. The same as `ops` is what's asked for where it takes a yes. `confirm`: what somebody just said yes to, by its id. */
export type Part = { env: string; path: string; ops: Op[]; confirm?: string; by?: () => Promise<Pick<Applied, "change"> & Partial<Applied>> };
/** What a change says when it's done, `Saved STRIPE_SECRET_KEY`, and when it isn't, `Couldn't save STRIPE_SECRET_KEY`. */
export type Words = { done: string; failed: string; message?: string; /** Undo was pressed, and is done. */ undone?: () => void; /** They may do it and not take it back: no Undo, and it was asked before. */ last?: boolean };

/**
 * The one way this page writes: environment by environment, since each is a change of its own. Where
 * somebody else has to say yes it becomes a request. Undo puts each environment back to just before,
 * unless something else changed there since. There's none for what they added where they may not delete.
 */
export function useWrite(project: string, of: Project) {
  const api = useApi(project);
  const { changed, envs } = of;
  const { dir, me } = usePeople();
  const waitsFor = useWaitsFor(project, of);
  const [busy, setBusy] = useState(false);
  const nameOf = useCallback((slug: string) => envs.find((e) => e.slug === slug)?.name ?? slug, [envs]);

  /** Who was faster, and when: asked only then. */
  const faster = useCallback(
    async ({ env, path, ops }: Part, e: SecretsError): Promise<string> => {
      const op = ops.find((o) => e.message.startsWith(`${o.key} changed`)) ?? (ops.length === 1 ? ops[0] : undefined);
      if (!op) return "somebody changed it just now";
      const name = ops.length > 1 ? op.key : "it";
      try {
        const now = await api.secret(env, op.key, op.path ?? path, op.op !== "move" && op.type ? op.type : "shared");
        const who = now.updated_by === me ? "you" : (dir?.people.get(now.updated_by)?.name ?? "somebody");
        return `${first(who)} ${now.version === 1 ? "added" : "changed"} ${name} in ${nameOf(env)} ${when(now.updated_at)}`;
      } catch (e) {
        return e instanceof SecretsError && e.status === 404 ? `somebody deleted ${name} in ${nameOf(env)}` : `somebody changed ${name} just now`;
      }
    },
    [api, nameOf, dir, me],
  );

  const write = useCallback(
    async (parts: readonly Part[], words: Words): Promise<false | "done" | "asked"> => {
      setBusy(true);
      const made: { env: string; seq: number; ops: Op[]; path: string }[] = [];
      const asked: { env: string; id: string; says: string }[] = [];
      const warned: string[] = [];
      let stays = !!words.last;
      const sent = (env: string, c: ChangeRequest) => ({ env, id: c.id, says: sayWaits(waitsFor({ env, change: c })) });
      let wrong: unknown;
      const left = [...parts];
      // Said by the dialog that asks them to sign in again first.
      const what = words.failed.replace(/^Couldn't (.)/, (_, c: string) => c.toUpperCase());
      const doing = <T,>(env: string, run: () => Promise<T>) => toDo(what.includes(nameOf(env)) ? what : `${what} in ${nameOf(env)}`, run);
      while (left.length && !wrong) {
        const { env, path, ops, by, confirm } = left[0];
        const batch: Batch = { path, ops, message: words.message, confirm };
        try {
          const { change, items = [], warnings = [], request } = await doing(env, () => (by ? by() : api.batch(env, batch)));
          warned.push(...warnings);
          if (request) asked.push(sent(env, request));
          if (change) made.push({ env, seq: change.seq, ops, path });
          stays ||= adds(items) && canDo(canNow(project), "secrets", env, "delete") !== "yes";
          left.shift();
        } catch (e) {
          if (!needsApproval(e) || !ops.length) wrong = e;
          else
            try {
              asked.push(sent(env, await doing(env, () => api.openRequest(env, batch))));
              left.shift();
            } catch (e) {
              wrong = e;
            }
        }
      }
      changed();
      setBusy(false);
      const undo = async () => {
        try {
          for (const env of new Set(made.map((m) => m.env))) {
            const mine = made.filter((m) => m.env === env).map((m) => m.seq);
            const last = await api.changes(env, undefined, mine.length);
            if (last.map((c) => c.seq).join() !== [...mine].reverse().join()) throw new Error(`something else changed in ${nameOf(env)} since`);
            // An older version is in its secret's folder of now: a move is only undone by moving back.
            const did = made.filter((m) => m.env === env).flatMap((m) => (m.ops.length ? m.ops.map((o) => ({ o, path: o.path ?? m.path })) : [undefined]));
            const back = did.flatMap((d): Op[] => (d?.o.op === "move" ? [{ op: "move", key: d.o.key, path: d.o.to, to: d.path }] : []));
            const says = `Undo it in ${nameOf(env)}`;
            if (back.length) await toDo(says, () => api.batch(env, { message: "undone", ops: back }));
            if (did.some((d) => d?.o.op !== "move" || d.o.replace)) await toDo(says, () => api.rollback(env, { to: mine[0] - 1, message: "undone" }));
          }
          for (const { env, id } of asked) await api.close(env, id);
          showNotice({ text: "Undone" });
          words.undone?.();
        } catch (e) {
          noticeFailed("Couldn't undo it", e);
        }
        changed();
      };
      if (wrong) {
        const some = made.length + asked.length > 0 && ` in ${listed(left.map((p) => nameOf(p.env)))}`;
        const stale = wrong instanceof SecretsError && wrong.code === "stale";
        if (stale) showNotice({ text: `${words.failed}${some || ""}. ${upper(await faster(left[0], wrong as SecretsError))}. Look at it first.`, error: true });
        else noticeFailed(words.failed + (some || ""), wrong);
        return false;
      }
      const waits = [...new Set(asked.map((a) => a.says))].map((says) => `${says} in ${listed(asked.filter((a) => a.says === says).map((a) => nameOf(a.env)))}`).join(". ");
      showNotice({ text: [made.length || !waits ? words.done : "", waits, warned[0]].filter(Boolean).join(". "), action: made.length + asked.length && !(stays && made.length) ? { label: "Undo", run: () => void undo() } : undefined });
      return asked.length ? "asked" : "done";
    },
    [api, project, changed, nameOf, faster, waitsFor],
  );
  return useMemo(() => ({ write, busy, nameOf }), [write, busy, nameOf]);
}
