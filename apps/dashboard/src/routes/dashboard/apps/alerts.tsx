import { openHref } from "@/components/resource/address";
import { createFileRoute } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { AlertRow } from "@/components/apps/notifications";
import { AppShell } from "@/components/app-shell";
import { Link } from "@/components/link";
import { LoadFailed } from "@/components/loading";
import { Connecting } from "@/components/loading";
import { appsApi, type OpenAlert } from "@/lib/apps-api";
import { ApiError } from "@/lib/roll-api";
import { pageHead } from "@/lib/head";
import { refreshNeedsYou } from "@/lib/home-waiting";

/**
 * An alert message's "Acknowledge" link (`?project=&alert=`): signed in to roll (the link holds no
 * token, so a forwarded one acknowledges nothing), the person sees the alert and acknowledges it
 * as themselves with a click, never by opening the page (link previews fetch it).
 */
export const Route = createFileRoute("/dashboard/apps/alerts")({
  head: () => pageHead({ title: "Alert" }),
  component: function AlertRoute() {
    const { project, alert } = Route.useSearch() as { project?: string; alert?: string };
    const [found, setFound] = useState<OpenAlert | null | undefined>(undefined);
    const [busy, setBusy] = useState(false);
    const [error, setError] = useState<string | null>(null);
    const [ackError, setAckError] = useState<string | null>(null);
    const [attempt, setAttempt] = useState(0);
    useEffect(() => {
      if (!project || !alert) return;
      let live = true;
      setError(null);
      setFound(undefined);
      // By id: an alert past the newest 100 open ones is found too. Gone (another project's, or
      // closed 30 days ago): as closed.
      appsApi.alert(project, alert).then(
        (a) => live && setFound(a.closed_at === undefined ? a : null),
        (e: unknown) => live && (e instanceof ApiError && e.status === 404 ? setFound(null) : setError(e instanceof Error ? e.message : String(e))),
      );
      return () => {
        live = false;
      };
    }, [project, alert, attempt]);
    const ack = () => {
      if (!project || !found) return;
      setBusy(true);
      setAckError(null);
      appsApi
        .ackAlert(found, project)
        .then((a) => (setFound(a), void refreshNeedsYou()), (e: unknown) => setAckError(e instanceof Error ? e.message : String(e)))
        .finally(() => setBusy(false));
    };
    return (
      <AppShell crumb="Alert">
        <div className="mx-auto flex max-w-xl flex-col gap-4">
          <h1 className="text-2xl font-semibold tracking-[-0.04em]">Acknowledge an alert</h1>
          {!project || !alert ? (
            <p className="text-[13px] text-muted">This link doesn&apos;t say which alert: open it from the alert&apos;s message again.</p>
          ) : error ? (
            <LoadFailed what="The alert" error={error} onRetry={() => setAttempt((n) => n + 1)} />
          ) : found === undefined ? (
            <Connecting shape="lines" rows={2} label="Reading the alert…" />
          ) : found === null ? (
            <p className="text-[13px] text-muted">It isn't open any more: it cleared, or it's another project's.</p>
          ) : (
            <div className="rounded-lg border border-line bg-panel px-4 py-3">
              <ul>
                <AlertRow alert={found} busy={busy} onAck={ack} />
              </ul>
              <p className="mt-2 text-[12px] text-subtle">
                Acknowledging stops its escalation; it stays open until it clears. {found.environment} ·{" "}
                <Link href={openHref(`service:${found.service}`, { place: "alerts", env: found.environment })} className="text-accent">
                  Open the service
                </Link>
              </p>
              {ackError && <p className="mt-2 text-[12px] text-danger">{ackError}</p>}
            </div>
          )}
        </div>
      </AppShell>
    );
  },
});
