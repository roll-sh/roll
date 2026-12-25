import { Suspense } from "react";
import { accessApi } from "@/lib/access-api";
import { onDemand, useWarm } from "../on-demand";
import { AdminsOnly, Connecting } from "../ui";
import { usePeople } from "./names";
import { PolicyPanel } from "./policy";
import { AccessShell, Unread, usePoll } from "./shell";
import { WhoCan } from "./who-can";

// Their code (and accounts' client) loads once the page is idle or when first shown.
const EnterprisePanel = onDemand(() => import("./enterprise").then((m) => m.EnterprisePanel));
const SecretsEverywhere = onDemand(() => import("../resource/secrets/every-project").then((m) => m.SecretsEverywhere));
const LATER = [SecretsEverywhere, EnterprisePanel];

/** `/dashboard/access/policy`: what holds for every token, who can do what, and companies' sign-in. An admin's. */
export function AccessPolicy() {
  useWarm(LATER, true);
  const { data: me, error, refresh } = usePoll(() => accessApi.me(), 60_000);
  const people = usePeople(me?.kind === "operator");
  return (
    <AccessShell tab="policy">
      <div className="space-y-6">
        {me?.kind === "operator" ? (
          <>
            <WhoCan />
            <PolicyPanel removesGuardrails={!me.user} />
            <Suspense fallback={null}>
              <SecretsEverywhere person={(id) => people.find((p) => p.id === id)?.name} />
            </Suspense>
            <Suspense fallback={null}>
              <EnterprisePanel />
            </Suspense>
          </>
        ) : me ? (
          <AdminsOnly what="the policy" />
        ) : error ? (
          <Unread reads={[{ what: "the policy", error, refresh }]} />
        ) : (
          <Connecting />
        )}
      </div>
    </AccessShell>
  );
}
