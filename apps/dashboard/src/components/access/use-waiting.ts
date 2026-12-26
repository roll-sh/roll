import { useMemo } from "react";
import type { Approval, Elevation } from "@/lib/access-api";
import { approvalsApi } from "@/lib/access-approvals";
import { useSession } from "@/lib/accounts-session";
import { usePreviewAsks, useSecretAsks } from "@/lib/home-waiting";
import { allOf, answerOf, setKnown, useKnown } from "@/lib/known";
import { callQuiet } from "@/lib/roll-api";
import { useMayManage } from "./use-access";

/** The requests rolld lets this person answer: every one for roll's own admins, their own tokens' for everybody else. */
const REQUESTS = "/v1/access/approvals?state=pending";
/** The asks for a role that wait in the projects somebody runs. */
const ASKS = "/v1/access/elevations?state=pending";

/** They answered one: it doesn't wait for them any more, wherever it's shown. */
export function askAnswered(id: string) {
  setKnown<Elevation[]>(ASKS, (was) => was.filter((a) => a.id !== id));
  setKnown<Approval[]>(REQUESTS, (was) => was.filter((a) => a.id !== id));
}

/** A person's ask for a role, as the request rolld keeps of it. */
const asRequest = (e: Elevation): Approval => ({
  id: e.id,
  grant_id: `session:${e.user}`,
  grant_name: e.handle,
  product: "access",
  action: e.role as Approval["action"],
  resource: e.project,
  environment: e.environment,
  method: "ELEVATE",
  route: "/v1/access/elevations",
  path: "/v1/access/elevations",
  summary: e.summary,
  args: { for: e.for, reason: e.reason },
  tool: null,
  state: "pending",
  reason: null,
  created_at: e.created_at,
  decided_at: null,
  decided_by: null,
  expires_at: e.expires_at ?? 0,
  approved_by: e.approved_by,
});

/**
 * Everything that waits for this person's yes, for whatever counts it or lists it (the top bar, the approvals page and its tab, the
 * access page, Home): one list, so no two of them say another number. `requests` are answered where they're shown, those in a project's
 * secrets and previews there. `others`: their own, and those they said yes to already, which wait for somebody else.
 */
export function useWaiting(every = 5000) {
  const session = useSession();
  const me = session.status === "signed_in" ? session.user : undefined;
  const person = !!me && !me.admin;
  const may = useMayManage();
  const heard = useKnown<Approval[]>(may ? REQUESTS : null, { every, person: true, read: () => approvalsApi.approvals("pending") });
  // An admin's requests have everybody's asks for a role in them.
  const roles = useKnown<Elevation[]>(person ? ASKS : null, { every: 30_000, person: true, read: () => callQuiet(ASKS) });
  const asks = roles.value;
  const [requests, others] = useMemo(() => {
    const all = new Map([...(asks ?? []).map(asRequest), ...(heard.value ?? [])].map((a) => [a.id, a]));
    const done = (a: Approval) => !!me && ((a.method === "ELEVATE" && a.grant_id === `session:${me.id}`) || !!a.approved_by?.includes(me.id));
    return [[...all.values()].filter((a) => !done(a)), [...all.values()].filter(done)];
  }, [asks, heard.value, me]);
  const secrets = useSecretAsks();
  const previews = usePreviewAsks();
  const count = [...secrets, ...previews].reduce((n, p) => n + p.asks.length, requests.length);
  // Of `requests` alone: whether a project's secrets and previews were heard is lib/home-waiting.ts's to say.
  const said = allOf(may ? answerOf(heard) : "here", session.status === "loading" ? "coming" : person ? answerOf(roles) : "here");
  return { requests, others, secrets, previews, count, said, known: heard.value !== undefined, error: heard.error, again: heard.again };
}
