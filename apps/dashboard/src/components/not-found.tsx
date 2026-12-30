import { HorizonMark } from "@roll/brand";
import { useLocation } from "@tanstack/react-router";
import { InFrame } from "@/components/error-page";
import { Link } from "@/components/link";
import { PublicShell } from "@/components/repo/public-header";
import { appHref } from "@/lib/app-path";
import { useSignedInHere } from "@/lib/signed-in-here";
import { useReadAgainAsViewer } from "@/lib/viewer";

/**
 * 404 for anything roll.sh doesn't know: unknown owners, repos, paths, changesets and revoked
 * shares. The server reads as nobody, so a private repo is a 404 there; someone signed in gets the
 * page read again as them first.
 */
export function NotFound() {
  const dashboard = useLocation({ select: (l) => l.pathname.startsWith(appHref("/")) });
  if (dashboard) return <DashboardNotFound />;
  return <PublicNotFound />;
}

function PublicNotFound() {
  const checking = useReadAgainAsViewer();
  const inside = useSignedInHere();
  return (
    <PublicShell>
      <main className="mx-auto flex w-full max-w-xl flex-col items-center px-4 py-28 text-center">
        <HorizonMark state={checking ? "thinking" : "sleep"} size={64} />
        {checking ? (
          <p className="mt-8 text-[14px] text-muted">
            <span className="shimmer">Checking your access…</span>
          </p>
        ) : (
          <>
            <p className="mt-8 font-mono text-[12px] text-subtle">404</p>
            <h1 className="mt-2 text-[28px] font-semibold tracking-[-0.05em]">Nothing rolls here</h1>
            <p className="mt-3 max-w-sm text-[14px] leading-relaxed text-muted">
              This page doesn&apos;t exist, or it&apos;s private. Check the owner and repository name (it may have been
              renamed); a shared conversation&apos;s link stops working once it&apos;s revoked.
            </p>
            <div className="mt-8 flex gap-2">
              <Link href={inside ? appHref() : "/"} className="rounded-lg bg-fg px-3 py-1.5 text-[13px] font-medium text-bg transition hover:opacity-85">
                {inside ? "Dashboard" : "roll home"}
              </Link>
              <Link
                href={appHref("/code")}
                className="rounded-lg border border-line px-3 py-1.5 text-[13px] text-muted transition hover:border-line-2 hover:text-fg"
              >
                Your repositories
              </Link>
            </div>
          </>
        )}
      </main>
    </PublicShell>
  );
}

/** A dashboard path that leads nowhere: said in the content area, with the sidebar still there. */
function DashboardNotFound() {
  return (
    <InFrame crumb="Not found">
      <section className="arrive mx-auto flex w-full max-w-md flex-col items-center py-16 text-center">
        <HorizonMark state="sleep" size={44} />
        <h1 className="mt-6 text-[20px] font-semibold tracking-[-0.04em] text-fg">Nothing rolls here</h1>
        <p className="mt-2 text-[13.5px] leading-relaxed text-muted">
          This page doesn&apos;t exist, or what it showed was deleted. The sidebar has your projects.
        </p>
        <Link href={appHref()} className="mt-6 inline-flex h-8 items-center rounded-lg bg-fg px-3 text-[13px] font-medium text-bg transition hover:opacity-85">
          Home
        </Link>
      </section>
    </InFrame>
  );
}
