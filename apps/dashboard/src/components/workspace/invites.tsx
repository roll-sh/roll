import { LoadFailed } from "../loading";
import { Building2, Mail } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { Link } from "@/components/link";
import { useSession } from "@/lib/accounts-api";
import { orgsApi, type OrgInvite } from "@/lib/orgs-api";
import { addOrg, loadOrgs } from "@/lib/org-scope";
import { workspaceApi, type Invite } from "@/lib/workspace-api";
import { loadWorkspace } from "@/lib/workspace-store";
import { Portrait } from "../repo/avatar";
import { btn, Connecting, EmptyPanel, ErrorNote, panel, primary } from "../ui";

const when = (ms: number) => new Date(ms).toLocaleDateString(undefined, { month: "short", day: "numeric" });

type Joined = { kind: "project"; project: string } | { kind: "org"; org: string };

/**
 * Invites to projects (docs/members.md) and organisations (docs/orgs.md) for the signed-in person.
 * A project invite's link lands here with `?token=`, an org's with `?org_invite=`: accepting takes
 * this session, signed in as the invited person. Org invites waiting for them can be answered here
 * by their id too; a project's only from its link.
 */
export function Invites({ token: linked, orgToken: orgLinked }: { token?: string; orgToken?: string }) {
  const session = useSession();
  // The links' tokens, kept here and taken out of the address bar (and so out of history, a
  // screenshot or a shared URL) as soon as they're read.
  const [token, setToken] = useState(linked);
  const [orgToken, setOrgToken] = useState(orgLinked);
  useEffect(() => {
    if ((linked || orgLinked) && typeof window !== "undefined") window.history.replaceState(window.history.state, "", window.location.pathname);
  }, [linked, orgLinked]);
  const signedIn = session.status === "signed_in";
  const signedOut = session.status !== "loading" && !signedIn;
  // Opened signed out, the link's invite waits in this tab while they sign in (sign-in comes back
  // to this page without it), then is offered here once and forgotten.
  useEffect(() => {
    if (signedOut && (token || orgToken)) stashLink({ token, orgToken });
    if (!signedIn || token || orgToken) return;
    const kept = takeLink();
    if (kept) {
      setToken(kept.token);
      setOrgToken(kept.orgToken);
    }
  }, [signedIn, signedOut, token, orgToken]);
  const [list, setList] = useState<Invite[] | null>(null);
  const [orgList, setOrgList] = useState<OrgInvite[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [joined, setJoined] = useState<Joined | null>(null);
  const [busy, setBusy] = useState<string | null>(null);

  const load = useCallback(() => {
    workspaceApi.myInvites().then(setList, (e: Error) => setError(e.message));
    orgsApi.myInvites().then(setOrgList, () => setOrgList([]));
  }, []);
  useEffect(() => {
    if (signedIn) load();
  }, [signedIn, load]);

  const answer = async (key: string, fn: () => Promise<Joined | null>) => {
    setBusy(key);
    setError(null);
    try {
      const j = await fn();
      if (j) setJoined(j);
      load();
    } catch (e) {
      setError((e as Error).message);
    }
    setBusy(null);
  };
  const project = (accept: boolean, t: string) =>
    answer(`p:${t}`, async () => {
      if (!accept) {
        await workspaceApi.decline(t);
        return null;
      }
      const m = await workspaceApi.accept(t);
      void loadWorkspace();
      return { kind: "project", project: m.project };
    });
  const org = (accept: boolean, t: string) =>
    answer(`o:${t}`, async () => {
      if (!accept) {
        await orgsApi.decline(t);
        return null;
      }
      const m = await orgsApi.accept(t);
      // Its projects and repositories are theirs to see now, and it's in the switcher.
      const o = await orgsApi.get(m.org).catch(() => null);
      if (o) addOrg(o, true);
      else void loadOrgs();
      void loadWorkspace();
      return { kind: "org", org: o?.name ?? m.org };
    });

  const nothing = list !== null && orgList !== null && list.length === 0 && orgList.length === 0;
  return (
    <div className="mx-auto flex w-full max-w-2xl flex-col gap-4">
      <div>
        <h1 className="text-2xl font-semibold tracking-[-0.04em]">Invites</h1>
        <p className="text-[13px] text-muted">Organisations and projects people have invited you to. Each invite is for you only.</p>
      </div>
      <ErrorNote error={list === null ? null : error} />
      {signedOut && (
        <EmptyPanel>
          <span className="text-[13px] text-muted">
            {token || orgToken ? "Sign in as the person the invite went to: it's here to accept when you're back." : "Sign in as the person the invite went to, then open its link again."}{" "}
            <Link href={`/signin?return_to=${encodeURIComponent("/dashboard/invites")}`} className="text-accent">
              Sign in
            </Link>
          </span>
          <span className="text-[12px] text-subtle">No roll account yet? You need one first: ask whoever invited you to have roll&apos;s admins add your address, or ask to join on the sign-in page.</span>
        </EmptyPanel>
      )}
      {joined && (
        <div role="status" className="rise rounded-xl border border-line bg-panel px-4 py-3 text-[13px]">
          {joined.kind === "org" ? (
            <>
              You&apos;re in {joined.org}.{" "}
              <Link href={`/${joined.org}`} className="text-accent">
                Open {joined.org}
              </Link>
            </>
          ) : (
            <>
              You&apos;re in.{" "}
              <Link href={`/dashboard/projects/${encodeURIComponent(joined.project)}`} className="text-accent">
                Open the project
              </Link>
            </>
          )}
        </div>
      )}
      {signedIn && orgToken && !joined && (
        <section className={`${panel} rise flex flex-col gap-3 p-4`}>
          <h2 className="flex items-center gap-2 text-[14px] font-medium">
            <Building2 className="size-4 text-muted" strokeWidth={1.5} /> This link&apos;s organisation invite
          </h2>
          <p className="text-[13px] text-muted">Accept it to join the organisation with the role it names. Nobody else can use it.</p>
          <div className="flex gap-2">
            <button className={primary} disabled={busy !== null} onClick={() => org(true, orgToken)}>
              {busy === `o:${orgToken}` ? <span className="shimmer">Joining…</span> : "Accept"}
            </button>
            <button className={btn} disabled={busy !== null} onClick={() => org(false, orgToken)}>
              Decline
            </button>
          </div>
        </section>
      )}
      {signedIn && token && !joined && (
        <section className={`${panel} rise flex flex-col gap-3 p-4`}>
          <h2 className="text-[14px] font-medium">This link&apos;s invite</h2>
          <p className="text-[13px] text-muted">Accept it to join the project with the role it names. Nobody else can use it.</p>
          <div className="flex gap-2">
            <button className={primary} disabled={busy !== null} onClick={() => project(true, token)}>
              {busy === `p:${token}` ? <span className="shimmer">Joining…</span> : "Accept"}
            </button>
            <button className={btn} disabled={busy !== null} onClick={() => project(false, token)}>
              Decline
            </button>
          </div>
        </section>
      )}
      {signedIn &&
        (list === null && error ? (
          <LoadFailed what="Your invites" error={error} onRetry={() => (setError(null), load())} />
        ) : list === null || orgList === null ? (
          <div className="text-[13px] text-muted">
            <Connecting shape="lines" rows={2} label="Loading invites…" />
          </div>
        ) : nothing ? (
          !token &&
          !orgToken && (
            <EmptyPanel>
              <Mail className="size-6 text-muted" strokeWidth={1.5} />
              <span className="text-[13px] text-muted">No invites waiting.</span>
            </EmptyPanel>
          )
        ) : (
          <section className={`${panel} overflow-hidden`}>
            <h2 className="border-b border-line px-4 py-2.5 text-[13px] font-medium">Waiting for you</h2>
            <ul className="divide-y divide-line">
              {orgList.map((i) => (
                <li key={i.id} className="flex flex-wrap items-center gap-x-3 gap-y-2 px-4 py-3 text-[13px]">
                  <Portrait name={i.org_name} size={24} org />
                  <span title={i.org_name} className="min-w-0 flex-1 truncate font-medium">
                    {i.org_name}
                  </span>
                  <span className="text-muted">as {i.role}</span>
                  <span className="font-mono text-[12px] text-subtle">until {when(i.expires_at)}</span>
                  <span className="flex gap-2">
                    <button className={`${primary} py-1 text-[12px]`} disabled={busy !== null} onClick={() => org(true, i.id)}>
                      {busy === `o:${i.id}` ? <span className="shimmer">Joining…</span> : "Accept"}
                    </button>
                    <button className={btn} disabled={busy !== null} onClick={() => org(false, i.id)}>
                      Decline
                    </button>
                  </span>
                </li>
              ))}
              {list.map((i) => (
                <li key={i.id} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-4 py-3 text-[13px]">
                  <span title={i.project_name} className="min-w-0 flex-1 truncate font-medium">
                    {i.project_name}
                  </span>
                  <span className="text-muted">as {i.role}</span>
                  <span className="font-mono text-[12px] text-subtle">until {when(i.expires_at)}</span>
                  <span className="w-full text-[12px] text-subtle">Open the link in your invite email to accept or decline it.</span>
                </li>
              ))}
            </ul>
          </section>
        ))}
    </div>
  );
}

/** A link's invite tokens, kept for this tab only while its person signs in. */
const LINK_KEY = "roll.invite-link";
function stashLink(link: { token?: string; orgToken?: string }) {
  try {
    sessionStorage.setItem(LINK_KEY, JSON.stringify(link));
  } catch {
    // Storage blocked: they open the link again after signing in, as the page says without it.
  }
}
function takeLink(): { token?: string; orgToken?: string } | null {
  try {
    const raw = sessionStorage.getItem(LINK_KEY);
    sessionStorage.removeItem(LINK_KEY);
    const v = raw ? (JSON.parse(raw) as { token?: unknown; orgToken?: unknown }) : null;
    const str = (x: unknown) => (typeof x === "string" && x ? x : undefined);
    return v && (str(v.token) || str(v.orgToken)) ? { token: str(v.token), orgToken: str(v.orgToken) } : null;
  } catch {
    return null;
  }
}
