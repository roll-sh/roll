import { Ban, Pause } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { useAction } from "@/components/code/shared";
import { ACTIVE_TOKENS, accessApi, type Grant, type TokenPage } from "@/lib/access-api";
import { orgsApi, type Org } from "@/lib/orgs-api";
import { agoMs } from "@/lib/time";
import { confirmAction } from "../confirm-dialog";
import { btn, Connecting, ErrorNote } from "../ui";

/**
 * "Tokens in this org" for its owners and admins (docs/permissions.md, "Org admins"): every token
 * whose rules name only the org's projects, whoever made it, with Suspend and Revoke. Never Resume:
 * that's its owner's or a roll admin's, so an org admin stops what they can't restart.
 */
export function OrgTokens({ org }: { org: Org }) {
  const [page, setPage] = useState<TokenPage | null>(null);
  const load = useCallback(
    async (after?: string) => {
      const p = await accessApi.tokens({ org: org.id, status: ACTIVE_TOKENS, after });
      setPage((prev) => (after && prev ? { tokens: [...prev.tokens, ...p.tokens], next: p.next } : p));
    },
    [org.id],
  );
  const { busy, error, setError, run } = useAction(() => load());
  // Whose each token is, by handle (a grant names its person by account id). Unread: the id.
  const [handles, setHandles] = useState<ReadonlyMap<string, string> | null>(null);
  useEffect(() => {
    let live = true;
    orgsApi.members(org.id).then(
      (ms) => live && setHandles(new Map(ms.map((m) => [m.user, m.handle]))),
      () => live && setHandles(null),
    );
    return () => {
      live = false;
    };
  }, [org.id]);
  const whose = (g: Grant) => (!g.user ? "operator" : !handles ? g.user : handles.has(g.user) ? `@${handles.get(g.user)}` : "not a member now");
  useEffect(() => {
    load().catch((e) => {
      setPage({ tokens: [], next: null });
      setError(e instanceof Error ? e.message : String(e));
    });
  }, [load, setError]);

  const revoke = async (g: Grant) => {
    if (!(await confirmAction(`Revoke "${g.name}"? It stops at once and can't be brought back; its owner makes a new one if they still need it.`, { action: "Revoke", danger: true }))) return;
    void run(`revoke:${g.id}`, () => accessApi.revoke(g.id));
  };

  return (
    <section id="tokens" className="scroll-mt-24">
      <h2 className="text-[15px] font-semibold tracking-[-0.02em]">Tokens in this org</h2>
      <p className="mt-1 text-[13px] text-muted">
        Tokens and connections that reach only {org.name}'s projects, whoever made them. You can suspend or revoke one; its owner or a roll admin resumes it.
      </p>
      <div className="mt-4">
        {page === null ? (
          <Connecting shape="lines" rows={2} label="Loading tokens…" />
        ) : page.tokens.length === 0 ? (
          <p className="rounded-xl border border-line bg-panel px-4 py-3 text-[13px] text-muted">No working tokens reach only {org.name}'s projects.</p>
        ) : (
          <ul className="divide-y divide-line rounded-xl border border-line bg-panel">
            {page.tokens.map((g) => (
              <li key={g.id} className="flex flex-wrap items-center gap-x-3 gap-y-2 px-4 py-3">
                <span className="min-w-0 flex-1">
                  <span className="block truncate text-[14px] font-medium" title={g.name}>
                    {g.name}
                    {g.suspended && <span className="ml-2 rounded-full border border-line px-2 py-0.5 text-[11.5px] font-normal text-muted">suspended</span>}
                  </span>
                  <span className="block truncate font-mono text-[12px] text-subtle" title={g.user ?? undefined}>
                    {g.hint ?? g.id} · {whose(g)} · {g.last_used_at ? `used ${agoMs(g.last_used_at)}` : "never used"}
                  </span>
                </span>
                {!g.suspended && (
                  <button type="button" className={btn} disabled={busy !== null} onClick={() => void run(`suspend:${g.id}`, () => accessApi.suspend(g.id))} title="Stop it now, keeping everything; its owner can resume it">
                    <Pause className="size-3.5" strokeWidth={1.5} /> Suspend
                  </button>
                )}
                <button type="button" className={btn} disabled={busy !== null} onClick={() => void revoke(g)}>
                  <Ban className="size-3.5" strokeWidth={1.5} /> Revoke
                </button>
              </li>
            ))}
          </ul>
        )}
        {page?.next && (
          <button type="button" className={`${btn} mt-3`} disabled={busy !== null} onClick={() => load(page.next ?? undefined).catch((e) => setError(e instanceof Error ? e.message : String(e)))}>
            More
          </button>
        )}
        <ErrorNote error={error} />
      </div>
    </section>
  );
}
