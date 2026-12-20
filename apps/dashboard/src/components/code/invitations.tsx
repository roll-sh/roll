import { UserPlus } from "lucide-react";
import { useEffect, useState } from "react";
import { Link } from "@/components/link";
import { repoHref } from "@/components/repo/paths";
import { codeApi, type RepoInvitation } from "@/lib/code-api";
import { noticeFailed } from "@/lib/notice";
import { useViewer } from "@/lib/viewer";

/** The repos the signed-in person is invited to collaborate on (docs/code/collaborators.md),
 *  above their inbox: accept (the repo opens to them at once) or decline. Nothing while there are
 *  none. */
export function InvitationsStrip() {
  const viewer = useViewer();
  const me = viewer.status === "signed_in" ? viewer.handle : null;
  const [list, setList] = useState<RepoInvitation[]>([]);
  const [busy, setBusy] = useState<string | null>(null);
  const [accepted, setAccepted] = useState<string[]>([]);
  useEffect(() => {
    if (!me) return;
    let live = true;
    codeApi.myInvitations().then(
      (l) => live && setList(l),
      () => {},
    );
    return () => {
      live = false;
    };
  }, [me]);
  if (!me || (list.length === 0 && accepted.length === 0)) return null;
  const answer = async (inv: RepoInvitation, yes: boolean) => {
    setBusy(inv.repo);
    try {
      await (yes ? codeApi.acceptInvitation(inv.repo, me) : codeApi.declineInvitation(inv.repo, me));
      setList((l) => l.filter((i) => i.repo !== inv.repo));
      if (yes) setAccepted((a) => [...a, inv.repo]);
    } catch (e) {
      noticeFailed(yes ? "The invitation wasn't accepted" : "The invitation wasn't declined", e);
    } finally {
      setBusy(null);
    }
  };
  const action = "min-h-6 rounded-md px-2 text-[12.5px] transition-colors disabled:opacity-40";
  return (
    <section aria-label="Invitations" className="border-b border-line">
      <h2 className="flex items-center gap-2 px-4 pt-3 pb-1 text-[12px] font-medium text-muted">
        <UserPlus className="size-3.5" strokeWidth={1.5} /> Invitations
      </h2>
      <ul className="pb-2">
        {list.map((inv) => (
          <li key={inv.repo} className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 px-4 py-1.5 text-[13px]">
            <span className="min-w-0 flex-1">
              {inv.invited_by ? <span className="text-fg">{inv.invited_by}</span> : "Someone"} invited you to {inv.permission === "write" ? "write" : "read"}{" "}
              <span className="font-mono text-[12.5px] text-fg">{inv.repo}</span>
            </span>
            <span className="flex shrink-0 gap-1.5">
              <button type="button" disabled={busy !== null} onClick={() => void answer(inv, true)} className={`${action} bg-fg font-medium text-bg hover:opacity-85`}>
                Accept
              </button>
              <button type="button" disabled={busy !== null} onClick={() => void answer(inv, false)} className={`${action} text-muted hover:bg-fg/[0.06] hover:text-fg`}>
                Decline
              </button>
            </span>
          </li>
        ))}
        {accepted.map((repo) => (
          <li key={repo} className="px-4 py-1.5 text-[13px] text-muted">
            You collaborate on{" "}
            <Link href={repoHref(repo)} className="font-mono text-[12.5px] text-accent hover:underline">
              {repo}
            </Link>{" "}
            now.
          </li>
        ))}
      </ul>
    </section>
  );
}
