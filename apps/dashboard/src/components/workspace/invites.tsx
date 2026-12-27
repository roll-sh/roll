import { useNavigate } from "@tanstack/react-router";
import { LoadFailed } from "../loading";
import { Mail } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { Link } from "@/components/link";
import { accountsApi, useSession } from "@/lib/accounts-api";
import { orgsApi, type OrgInvite, type OrgRole } from "@/lib/orgs-api";
import { invitesRead } from "@/lib/home-waiting";
import { addOrg, loadOrgs } from "@/lib/org-scope";
import { useKnown } from "@/lib/known";
import { showNotice } from "@/lib/notice";
import { workspaceApi, type Invite, type RoleRules } from "@/lib/workspace-api";
import { loadWorkspace, workspaceState } from "@/lib/workspace-store";
import { Portrait } from "../repo/avatar";
import { envName } from "../resource/service/words";
import { signOutHere } from "../sign-out-here";
import { btn, Connecting, EmptyPanel, ErrorNote, panel, primary } from "../ui";
import { ProjectIcon } from "./project-icon";
import { list as listed, repoName, youMay } from "./team/words";

const when = (ms: number) => new Date(ms).toLocaleDateString(undefined, { month: "short", day: "numeric" });

/** Sign-in, and back here. `came`: which project's link brought them, as its SHA-256 and never the link: somebody who has to wait to
 * be let into roll shows as waiting in that project, and in no other (docs/members.md, "Invite and accept"). */
const signIn = (came: string | null) => `/signin?return_to=${encodeURIComponent(`/dashboard/invites${came ? `?came=${came}` : ""}`)}`;
const sha256 = async (text: string) => [...new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text)))].map((b) => b.toString(16).padStart(2, "0")).join("");

/** What each role in an organisation is for (docs/orgs.md, "Roles"). */
const ORG_MAY: Record<OrgRole, string> = {
  member: "You see who's in it, and as much of its projects and code as it opens to members.",
  admin: "You manage its people, projects and code.",
  owner: "Everything in it is yours to manage, also who owns it.",
};

/** What a link whose invite is over says, signed in or not. */
const OVER: Record<string, [title: string, why: string]> = {
  revoked: ["This invite was taken back", "Whoever invited you took it back, or sent you a newer one. If there's no newer mail, ask them for a new link."],
  expired: ["This invite has run out", "An invite works for 7 days. Ask whoever invited you for a new link."],
  used: ["This invite was used already", "If that was you, sign in and the project is there."],
};

/** The server takes this invite's id for an answer. An older one takes only its link, and doesn't say who sent it. */
const byId = (i: Invite) => i.inviter !== undefined;

type Joined = { kind: "project"; project: string } | { kind: "org"; org: string };

/**
 * Invites to projects (docs/members.md) and organisations (docs/orgs.md) for the signed-in person.
 * A project invite's link lands here with `?token=`, an org's with `?org_invite=`: accepting takes
 * this session, signed in as the invited person. Those waiting for them can be answered here by
 * their id too; a project's only from its link while the server doesn't take its id.
 */
export function Invites({ token: linked, orgToken: orgLinked }: { token?: string; orgToken?: string }) {
  const session = useSession();
  // The links' tokens, kept here and taken out of the address bar (and so out of history, a
  // screenshot or a shared URL) as soon as they're read.
  const [token, setToken] = useState(linked);
  const [orgToken, setOrgToken] = useState(orgLinked);
  useEffect(() => {
    if (linked || orgLinked || window.location.search.includes("came=")) window.history.replaceState(window.history.state, "", window.location.pathname);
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
  const [came, setCame] = useState<string | null>(null);
  useEffect(() => {
    // Without it (a browser with no crypto here) they sign in all the same.
    if (signedOut && token) void Promise.resolve(token).then(sha256).then(setCame, () => {});
  }, [signedOut, token]);
  const [list, setList] = useState<Invite[] | null>(null);
  const [orgList, setOrgList] = useState<OrgInvite[] | null>(null);
  useEffect(() => invitesRead(orgList, list), [orgList, list]);
  const [error, setError] = useState<string | null>(null);
  /** The last time they were read, they weren't. */
  const [failed, setFailed] = useState(false);
  const [joined, setJoined] = useState<Joined | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const navigate = useNavigate();
  /** The link was answered "not for you, or no longer good": the two are never told apart. */
  const [gone, setGone] = useState(false);
  /** Whether somebody without an account can ask for one: told to them before they sign in. */
  const [beta, setBeta] = useState<boolean | null>(null);
  useEffect(() => {
    if (signedOut) accountsApi.info().then((i) => setBeta(Boolean(i.beta)), () => {});
  }, [signedOut]);
  const usual = useKnown<RoleRules>(signedIn ? "/v1/workspace/roles" : null).value?.developer_default ?? "unprotected";

  const load = useCallback(() => {
    setFailed(false);
    return Promise.all([workspaceApi.myInvites().then(setList, () => setFailed(true)), orgsApi.myInvites().then(setOrgList, () => setFailed(true))]);
  }, []);
  useEffect(() => {
    if (signedIn) void load();
  }, [signedIn, load]);

  const answer = async (key: string, link: boolean, fn: () => Promise<Joined | null>) => {
    setBusy(key);
    setError(null);
    try {
      const j = await fn();
      if (j) setJoined(j);
      await load();
    } catch (e) {
      const ended = (e as { status?: number }).status === 404;
      if (link && ended) setGone(true);
      else setError((e as Error).message);
      // One that's over goes from the list, and no button works on the old one meanwhile.
      if (ended) await load();
    }
    setBusy(null);
  };
  /** Answers the invite on screen: with the link's token, and by its own id where the link turns out to be a dead one. */
  const by = async <T,>(t: string, send: (key: string) => Promise<T>, named: { id: string } | undefined) => {
    try {
      return await send(t);
    } catch (e) {
      if (!named || named.id === t || (e as { status?: number }).status !== 404) throw e;
      return send(named.id);
    }
  };
  const project = (accept: boolean, t: string) =>
    answer(`p:${t}`, t === token, async () => {
      if (!accept) {
        await by(t, workspaceApi.decline, only);
        setToken(undefined); // Answered: the link isn't offered again.
        return null;
      }
      const m = await by(t, workspaceApi.accept, only);
      const later = m.repos?.some((r) => r.state === "later");
      const out = (m.repos ?? []).flatMap((r) => (r.state === "out" ? [r.name ? repoName(r.name) : "a repository"] : []));
      if (out.length) showNotice({ text: `You're in, but not in the code of ${listed(out)}. Ask whoever invited you to let you in there.`, error: true });
      else if (later) showNotice({ text: "You're in. The code follows in a moment." });
      void goIn(m.project).then(() => navigate({ href: `/dashboard/projects/${encodeURIComponent(m.project)}` }));
      return { kind: "project", project: m.project };
    });
  const org = (accept: boolean, t: string) =>
    answer(`o:${t}`, t === orgToken, async () => {
      if (!accept) {
        await (t === orgToken ? by(t, orgsApi.decline, onlyOrg) : orgsApi.decline(t));
        setOrgToken(undefined);
        return null;
      }
      const m = await (t === orgToken ? by(t, orgsApi.accept, onlyOrg) : orgsApi.accept(t));
      // Its projects and repositories are theirs to see now, and it's in the switcher.
      const o = await orgsApi.get(m.org).catch(() => null);
      if (o) addOrg(o, true);
      else void loadOrgs();
      void loadWorkspace();
      return { kind: "org", org: o?.name ?? m.org };
    });

  // Out, and back here as somebody else with the link still in hand.
  const another = async () => {
    setBusy("another");
    stashLink({ token, orgToken });
    if (!(await signOutHere(signIn(token ? await sha256(token).catch(() => null) : null)))) setBusy(null);
  };

  const unread = list === null || orgList === null;
  const nothing = list !== null && orgList !== null && list.length === 0 && orgList.length === 0;
  // A link names nothing itself. One that's theirs and still good is among those waiting: where none waits it's neither, and where only one waits it's that one.
  const linkedTo = token ? list : orgToken ? orgList : null;
  const dead = signedIn && !joined && (token || orgToken) && (gone || linkedTo?.length === 0);
  const [over, setOver] = useState<[string, string] | undefined>();
  const look = token && (signedOut || dead) ? token : null;
  useEffect(() => {
    // Not known (an older server, no connection): the page says what it says without it.
    if (look) workspaceApi.peekInvite(look).then((a) => setOver(OVER[a.state]), () => {});
  }, [look]);
  const offered = signedIn && !joined && !dead && (linkedTo !== null || failed);
  const only = token && !joined && !gone && list?.length === 1 ? list[0] : undefined;
  const onlyOrg = orgToken && !joined && !gone && orgList?.length === 1 ? orgList[0] : undefined;
  const shown = only ? [] : (list ?? []);
  const shownOrgs = onlyOrg ? [] : (orgList ?? []);
  // One white button at a time: only where a single invite waits.
  const accept = shown.length + shownOrgs.length === 1 && !token && !orgToken ? `${primary} py-1 text-[12px]` : btn;
  return (
    <div className="mx-auto flex w-full max-w-2xl flex-col gap-4">
      <div>
        <h1 className="text-2xl font-semibold tracking-[-0.04em]">Invites</h1>
        <p className="text-[13px] text-muted">Organisations and projects people have invited you to. Each invite is for you only.</p>
      </div>
      <ErrorNote error={error ?? (failed && !unread ? "Couldn't load your invites again, so this may be out of date. Reload the page." : null)} />
      {signedOut && (
        <EmptyPanel>
          <h2>{over ? over[0] : token ? "Sign in to see which project you're invited to" : orgToken ? "Sign in to see which organisation invited you" : "Sign in to see your invites"}</h2>
          <p className="max-w-sm text-muted">{over ? over[1] : token || orgToken ? "Use the address it was sent to. It's here when you're back." : "Use the address they were sent to, then open the link in the mail again."}</p>
          <Link href={signIn(token && !over ? came : null)} className={over && over !== OVER.used ? btn : primary}>
            Sign in
          </Link>
          <span className="max-w-sm text-[12px] leading-relaxed text-pretty text-subtle">
            {over
              ? null
              : beta
                ? "No account yet? Sign in the same way to get on the list, and we'll email you when you're let in. An invite runs out after 7 days, so you may need a new link by then."
                : beta === false && "No account yet? Ask whoever invited you to have your address added first."}
          </span>
        </EmptyPanel>
      )}
      {joined && (
        <div role="status" className="rise rounded-xl border border-line bg-panel px-4 py-3 text-[13px]">
          {joined.kind === "org" ? (
            <>
              You&apos;re in {joined.org}.{" "}
              <Link href="/dashboard" className="text-accent">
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
      {dead && (
        <section className={`${panel} rise flex flex-col gap-3 p-4`}>
          <h2 className="min-w-0 text-[14px] font-medium [overflow-wrap:anywhere]">{over && over !== OVER.used ? over[0] : `This link has no invite for ${session.status === "signed_in" ? session.user.email : "you"}`}</h2>
          <p className="text-[13px] text-pretty text-muted">{over && over !== OVER.used ? over[1] : "It was sent to another address, or it was used, taken back or ran out. If it came to another address of yours, sign in with that one. If not, ask whoever invited you for a new link."}</p>
          <div hidden={!!over && over !== OVER.used}>
            <button className={btn} disabled={busy !== null} onClick={another}>
              Sign in with another address
            </button>
          </div>
        </section>
      )}
      {offered && orgToken && (
        <section className={`${panel} rise flex flex-col gap-3 p-4`}>
          <h2 className="flex min-w-0 items-center gap-2.5 text-[14px] font-medium">
            {onlyOrg && <Portrait name={onlyOrg.org_name} size={24} org />}
            <span className="min-w-0 [overflow-wrap:anywhere]">{onlyOrg ? onlyOrg.org_name : "This link's organisation invite"}</span>
          </h2>
          <p className="text-[13px] text-pretty text-muted">
            {onlyOrg ? `You're invited as ${/^[ao]/.test(onlyOrg.role) ? "an" : "a"} ${onlyOrg.role}. ${ORG_MAY[onlyOrg.role]}` : "Accept it to join the organisation with the role it names. Nobody else can use it."}
          </p>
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
      {offered && token && (
        <section className={`${panel} rise flex flex-col gap-3 p-4`}>
          <h2 className="min-w-0 text-[14px] font-medium [overflow-wrap:anywhere]">{only ? only.project_name : "This link's invite"}</h2>
          <p className="text-[13px] text-muted [overflow-wrap:anywhere]">
            {only ? `You're invited as ${/^[ao]/.test(only.role) ? "an" : "a"} ${only.role}. ${youMay(only, usual, envName, only.repos)}${only.code_left_out ? " The code isn't part of this invite." : ""}` : "Accept it to join the project with the role it names. Nobody else can use this link."}
          </p>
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
        (unread && failed ? (
          <LoadFailed what="Your invites" error="Something went wrong on the way." onRetry={load} />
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
          shown.length + shownOrgs.length > 0 && <section className={`${panel} overflow-hidden`}>
            <h2 className="border-b border-line px-4 py-2.5 text-[13px] font-medium">Waiting for you</h2>
            <ul className="divide-y divide-line">
              {shownOrgs.map((i) => (
                <li key={i.id} className="flex flex-wrap items-center gap-x-3 gap-y-2 px-4 py-3 text-[13px]">
                  <Portrait name={i.org_name} size={24} org />
                  <span className="min-w-0 flex-1 font-medium [overflow-wrap:anywhere] max-sm:basis-[calc(100%-2.25rem)]">
                    {i.org_name}
                  </span>
                  <span className="text-muted">as {i.role}</span>
                  <span className="font-mono text-[12px] text-subtle">until {when(i.expires_at)}</span>
                  <span className="flex gap-2 max-sm:w-full">
                    <button className={accept} disabled={busy !== null} onClick={() => org(true, i.id)}>
                      {busy === `o:${i.id}` ? <span className="shimmer">Joining…</span> : "Accept"}
                    </button>
                    <button className={btn} disabled={busy !== null} onClick={() => org(false, i.id)}>
                      Decline
                    </button>
                  </span>
                </li>
              ))}
              {shown.map((i) => byId(i) ? (
                <li key={i.id} className="flex flex-wrap items-center gap-x-3 gap-y-2 px-4 py-3 text-[13px]">
                  <ProjectIcon project={{ id: i.project, name: i.project_name, icon: null }} />
                  <span className="min-w-0 flex-1 font-medium [overflow-wrap:anywhere] max-sm:basis-[calc(100%-2.25rem)]">
                    {i.project_name}
                  </span>
                  <span className="text-muted">as {i.role}</span>
                  <span className="font-mono text-[12px] text-subtle">until {when(i.expires_at)}</span>
                  {/* On a phone the buttons stand below what they answer. */}
                  <span className="flex gap-2 max-sm:order-1 max-sm:w-full">
                    <button className={accept} disabled={busy !== null} onClick={() => project(true, i.id)}>
                      {busy === `p:${i.id}` ? <span className="shimmer">Joining…</span> : "Accept"}
                    </button>
                    <button className={btn} disabled={busy !== null} onClick={() => project(false, i.id)}>
                      Decline
                    </button>
                  </span>
                  <p className="w-full pl-9 text-[12px] text-pretty text-muted [overflow-wrap:anywhere] max-sm:pl-0">
                    {i.inviter && `From ${i.inviter}. `}
                    {youMay(i, usual, envName, i.repos)}
                    {i.code_left_out && " The code isn't part of this invite."}
                  </p>
                </li>
              ) : (
                <li key={i.id} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-4 py-3 text-[13px]">
                  <span className="min-w-0 flex-1 font-medium [overflow-wrap:anywhere] max-sm:basis-full">
                    {i.project_name}
                  </span>
                  <span className="text-muted">as {i.role}</span>
                  <span className="font-mono text-[12px] text-subtle">until {when(i.expires_at)}</span>
                  <span className="text-[12px] text-muted max-sm:w-full">Open the link in the mail to answer</span>
                  {!!i.repos?.length && <p className="w-full text-[12px] text-pretty text-muted [overflow-wrap:anywhere]">{youMay(i, usual, envName, i.repos)}</p>}
                </li>
              ))}
            </ul>
            {shown.some((i) => !byId(i)) && <p className="border-t border-line px-4 py-2.5 text-[12px] text-muted">No mail? Ask whoever invited you for a new link.</p>}
          </section>
        ))}
    </div>
  );
}

/** Reads the projects until `project` is among them, so its page finds it. A read that began before they were in doesn't have it yet. */
async function goIn(project: string) {
  await loadWorkspace();
  if (!workspaceState().projects.some((p) => p.id === project)) await loadWorkspace();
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
