import { Clock } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { Link } from "@/components/link";
import type { Elevation } from "@/lib/access-api";
import { approvalsApi } from "@/lib/access-approvals";
import { useSession } from "@/lib/accounts-session";
import { dismissOffer, offerHref, useElevationOffer } from "@/lib/elevation-offer";
import { describeElevation, ELEVATION_REACH } from "@/lib/workspace-elevation";
import { useWorkspace } from "@/lib/workspace-store";

// The sidebar's part of time-boxed elevation (every page carries it); a project's own panel, with
// its request sheet and policy form, is elevation.tsx and loads with the Members tab.

/**
 * The signed-in person's live elevations, above their account in the sidebar ("admin on acme
 * (production) until 14:00"), each with End now. Read again every minute; an admin account has
 * nothing to elevate.
 */
export function ActiveElevations() {
  const session = useSession();
  const ws = useWorkspace();
  const person = session.status === "signed_in" && !session.user.admin;
  const [live, setLive] = useState<Elevation[]>([]);
  const load = useCallback(() => {
    if (person) approvalsApi.elevations({ mine: true, state: "active" }).then(setLive, () => setLive([]));
  }, [person]);
  useEffect(() => {
    load();
    const t = setInterval(load, 60_000);
    return () => clearInterval(t);
  }, [load]);
  if (!person || live.length === 0) return null;
  const name = (id: string) => ws.projects.find((p) => p.id === id)?.name ?? id;
  return (
    <ul className="mt-1 flex flex-col gap-1">
      {live.map((e) => (
        <li key={e.id} title={`${ELEVATION_REACH} ${e.reason}`} className="flex items-center gap-2 rounded-md border border-accent/30 px-2 py-1 text-[12px]">
          <Clock className="size-3.5 shrink-0 text-accent" strokeWidth={1.5} />
          <span className="min-w-0 flex-1 truncate">{describeElevation(e, name(e.project))}</span>
          <button className="text-[11px] text-muted hover:text-fg" onClick={() => void approvalsApi.endElevation(e.id).then(load, load)}>
            End now
          </button>
        </li>
      ))}
    </ul>
  );
}

/**
 * "Request access" for the latest refusal that offered one (a 403's `request`: what the project's
 * elevation policy would let them ask for), above the account in the sidebar, until dismissed.
 */
export function ElevationOfferNote() {
  const offer = useElevationOffer();
  const ws = useWorkspace();
  if (!offer) return null;
  const name = ws.projects.find((p) => p.id === offer.project)?.name ?? offer.project;
  const env = offer.environments?.[0] ? ` (${offer.environments[0]})` : "";
  return (
    <div className="rise mt-1 rounded-md border border-line px-2 py-1.5 text-[12px]">
      <p className="text-muted">
        Your role can&apos;t {offer.action} there. You may ask to be {offer.role} on {name}
        {env} for a while.
      </p>
      <div className="mt-1 flex items-center gap-2">
        <Link href={offerHref(offer)} onClick={dismissOffer} className="text-accent hover:underline">
          Request access
        </Link>
        <button className="text-muted hover:text-fg" onClick={dismissOffer}>
          Dismiss
        </button>
      </div>
    </div>
  );
}
