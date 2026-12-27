import { Bell, Hand } from "lucide-react";
import { Fragment, useEffect, useState } from "react";
import { ELEVATION_REACH_APPROVER } from "@/lib/workspace-elevation";
import { accessApi, accessRequest, alsoNeeds, clientChange, elevationRequest, approversText, parseApprovers, approvalWhere, askedBecause, askedBecauseText, deciderName, forLabel, gateProgress, productName, rememberChoices, rememberCovers, rememberable, wholeEnvironment, type Approval, type ChatTarget, type FactorProof, type Remember } from "@/lib/access-api";
import { addPasskeyHere } from "@/lib/passkey-here";
import { credentialJSON, passkeyProblem, passkeysSupported, requestOptions } from "@/lib/webauthn";
import { createIntegrationsApi, type ChatInstall } from "@/lib/integrations-api";
import { ApiError, call } from "@/lib/roll-api";
import { answerHref, asksToBe } from "@/lib/access-approvals";
import { aboutAsk, untold } from "@/lib/access-about";
import { askSaid, type Names, type Said } from "@/lib/access-words";
import { toDo } from "@/lib/reauth";
import { carriedLines, carriedSaid, pathLines, seen, shown } from "@/lib/sent";
import { useWorkspace } from "@/lib/workspace-store";
import { Link } from "@/components/link";
import { SentLines } from "@/components/sent-lines";
import { SlackMark } from "../agents/brand-icons";
import { useShownOwner } from "../agents/use-connection";
import { btn, Connecting, EmptyPanel, ErrorNote, input, Panel, primary } from "../ui";
import { AboutIt } from "./about";
import { Args } from "./args";
import { ClientDiff } from "./client-change";
import { AccessShell, relative, Unread, usePoll } from "./shell";
import { Parts, Saying, useNames, usePeople } from "./names";
import { useWaiting } from "./use-waiting";
import { Asks, useElsewhere, type Elsewhere } from "./waiting-list";

/**
 * `/dashboard/access/approvals`: requests waiting on you (an `ask` action), live, with exactly what
 * would run, and what you decided lately. `?id=` (the link in a pending answer) brings one to the
 * top.
 */
export function Approvals({ focus }: { focus?: string }) {
  const waits = useWaiting(2500);
  const { data: me } = usePoll(() => accessApi.me(), 60_000);
  const recent = usePoll(() => accessApi.approvals(), 10_000);
  const names = useNames(usePeople());
  const refresh = async () => {
    await Promise.all([waits.again(), recent.refresh()]);
  };
  const waiting = [...waits.requests].sort((a, b) => Number(b.id === focus) - Number(a.id === focus));
  // What a project's own page decides has its row here too, so the number is the same everywhere.
  const there = useElsewhere(waits, true);
  const decided = (recent.data ?? []).filter((a) => a.state !== "pending").slice(0, 30);
  const nothing = waits.known && waits.count === 0;
  // The requests come first; how to hear about them is above only when nothing waits.
  const hear = (waits.known || waits.count > 0 || waits.error) && <Hear key="hear" />;
  const list = (
    <Fragment key="list">
      {!waits.known && !waits.count ? (
        !waits.error && <Connecting />
      ) : waits.count === 0 ? (
        <EmptyPanel>
          <Hand className="size-6 text-muted" />
          <h2 className="text-[15px] font-medium">Nothing waits for you</h2>
          <p className="max-w-md text-[13px] text-muted">
            When a token or an MCP client tries an action you set to <em>ask</em> (dropping a database, revealing a secret,
            landing on main), it waits here until you approve or deny it.
          </p>
        </EmptyPanel>
      ) : (
        <section className="space-y-3" aria-label="Waiting for you">
          {waiting.map((a) => (
            <Pending key={a.id} a={a} focused={a.id === focus} refresh={refresh} viewer={deciderName(me)} names={names} />
          ))}
          {there.map((e) => (
            <InProject key={e.key} e={e} />
          ))}
        </section>
      )}
    </Fragment>
  );
  return (
    <AccessShell tab="approvals">
      <div className="space-y-6">
        <Unread
          reads={[
            { what: "what waits for you", error: waits.error?.message ?? null, refresh: waits.again, shown: waits.known },
            { what: "what was decided", ...recent, shown: recent.data !== null },
          ]}
        />
        {/* Keyed, so a half-typed Slack form stays when a request comes in and the two change places. */}
        {nothing ? [hear, list] : [list, hear]}
        {waits.others.length > 0 && (
          <Panel title="Waiting for somebody else">
            <ul className="divide-y divide-line">
              {waits.others.map((a) => (
                <li key={a.id} className="flex items-baseline gap-3 px-5 py-2.5 text-[13px] text-muted">
                  <span className="min-w-0 flex-1 leading-5 [overflow-wrap:anywhere]">
                    <span className="font-medium text-fg">{a.grant_name}</span> <Asks a={a} about={null} names={names} />
                    {a.approved_by?.length ? <span className="text-subtle"> · you said yes already</span> : null}
                  </span>
                  <span className="shrink-0 text-[12px] text-subtle">{relative(a.created_at)}</span>
                </li>
              ))}
            </ul>
          </Panel>
        )}
        {decided.length > 0 && (
          <Panel title="Decided lately">
            <ul className="divide-y divide-line">
              {decided.map((a) => (
                <li key={a.id} className="flex items-baseline gap-3 px-5 py-2.5 text-[13px] text-muted">
                  <span className="min-w-0 flex-1 leading-5 [overflow-wrap:anywhere]" title={a.summary || undefined}>
                    <Saying {...decidedSaid(a, names)} />
                    {a.reason && <span className="text-subtle"> · {a.reason}</span>}
                  </span>
                  <span className="shrink-0 text-[12px] text-subtle">{relative(a.decided_at ?? a.created_at)}</span>
                </li>
              ))}
            </ul>
          </Panel>
        )}
      </div>
    </AccessShell>
  );
}

/** One that's decided in its project: what it is, and the way there. */
function InProject({ e: { who, says, about, project, href, at } }: { e: Elsewhere }) {
  return (
    <article className="rise rounded-xl border border-line bg-panel p-5">
      <div className="flex flex-wrap items-start gap-3">
        <div className="min-w-0 flex-1 space-y-1 max-sm:basis-full">
          <h2 className="text-[14px] leading-5 text-muted [overflow-wrap:anywhere]">
            <span className="font-medium text-fg">{who}</span> <Parts of={says} href={href} />
          </h2>
          <div className="text-[13px]">
            <AboutIt about={about} />
          </div>
          {at !== undefined && <p className="text-[12px] text-subtle">asked {relative(at)}</p>}
        </div>
        <Link href={href} className={`${btn} max-sm:min-h-10`}>
          Open in {project.name}
        </Link>
      </div>
    </article>
  );
}

/** A decided ask as a sentence. A role, a rule and a changed client aren't requests of a route: they have words of their own. */
function decidedSaid(a: Approval, names: Names): Said {
  const said = askSaid(a, names);
  const role = asksToBe(a, names.project(a.resource ?? ""))?.replace("asks", "asked");
  const special = role ?? (clientChange(a) ? "changed since it was consented to" : accessRequest(a) ? "asked for one more rule for a while" : null);
  return special ? { ...said, parts: [{ name: a.grant_name }, ` ${special}`] } : said;
}

function Pending({ a, focused, refresh, viewer, names }: { a: Approval; focused: boolean; refresh: () => Promise<void>; viewer: string | null; names: Names }) {
  const [busy, setBusy] = useState<"approve" | "deny" | null>(null);
  const [reason, setReason] = useState("");
  const [denying, setDenying] = useState(false);
  const [remember, setRemember] = useState<Remember>("once");
  const [error, setError] = useState<string | null>(null);
  // Approving takes a second factor the person hasn't set up: they add a passkey here, and it goes on.
  const [noFactor, setNoFactor] = useState(false);
  const [added, setAdded] = useState(false);
  // Approved here, and roll's policy asks someone else too: this person's part is done.
  const [approvedNow, setApprovedHere] = useState(false);
  const approvedHere = approvedNow || Boolean(viewer && a.approved_by?.includes(viewer));
  // Approving takes a code from the authenticator app (the person has no passkey): asked here.
  const [askCode, setAskCode] = useState(false);
  const [code, setCode] = useState("");
  /** Approve with a fresh proof bound to this approval, when it takes one: a passkey, else a code. */
  const approve = async (proof?: FactorProof) => {
    if (!proof && a.fresh_factor_required) {
      const start = await accessApi.startFactor(a.id);
      if (start.factor === "totp") return setAskCode(true);
      let used: PublicKeyCredential | null;
      try {
        used = (await navigator.credentials.get({ publicKey: requestOptions(start.passkey.publicKey) })) as PublicKeyCredential | null;
      } catch (e) {
        throw new Error(passkeyProblem(e));
      }
      if (!used) throw new Error("No passkey was used.");
      proof = { passkey: { id: start.passkey.id, credential: credentialJSON(used) } };
    }
    setApprovedHere((await toDo(`Approve what ${a.grant_name} asks`, () => accessApi.approve(a.id, remember, proof))).state === "pending");
    setAskCode(false);
    setCode("");
  };
  const decide = async (yes: boolean, proof?: FactorProof) => {
    setBusy(yes ? "approve" : "deny");
    setError(null);
    try {
      if (yes) await approve(proof);
      else await accessApi.deny(a.id, reason.trim() || undefined);
      await refresh();
    } catch (e) {
      const none = e instanceof ApiError && e.code === "no_second_factor";
      setNoFactor(none);
      setError(none ? null : e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };
  /** Add the passkey this takes, then approve with it: the proof is a fresh one of its own. */
  const addAndApprove = async () => {
    setBusy("approve");
    setError(null);
    try {
      await addPasskeyHere();
    } catch (e) {
      setError(passkeyProblem(e));
      return setBusy(null);
    }
    setNoFactor(false);
    setAdded(true);
    await decide(true);
  };
  // A client's change is the connection's consent again: approving keeps it, denying revokes it.
  const changed = clientChange(a);
  const known = useWorkspace();
  const about = aboutAsk(a, known);
  // A role's ask, in a project they see.
  const there = known.projects.find((p) => p.id === a.resource);
  return (
    <article className={`rise rounded-xl border bg-panel p-5 ${focused ? "border-accent/60" : "border-line"}`}>
      <div className="flex flex-wrap items-start gap-3">
        <div className="min-w-0 flex-1 max-sm:basis-full">
          {changed ? (
            <>
              <p className="text-[12px] text-subtle">
                <b className="font-medium text-fg">{a.grant_name}</b> is held: its client changed since you consented
              </p>
              <h2 className="mt-1 font-mono text-[14px] wrap-anywhere">{changed.client}</h2>
            </>
          ) : (
            <h2 className="text-[14px] leading-5 text-muted [overflow-wrap:anywhere]">
              <span className="font-medium text-fg">{a.grant_name}</span> <Asks a={a} about={about} names={names} />
            </h2>
          )}
          {about && (
            <div className="mt-1 text-[13px]">
              <AboutIt about={about} />
            </div>
          )}
          <SentLines label="Which one" lines={untold(a, about, names)} className="mt-1" />
          {carriedSaid(a.carries).map((said) => (
            <p key={said} className="mt-1 text-[13px] text-fg wrap-anywhere">
              {said}.
            </p>
          ))}
          {accessRequest(a) && !a.environment && <p className="mt-1 text-[12px] text-subtle">In every environment.</p>}
          {alsoNeeds(a).map((r, i, all) => {
            const on = Array.isArray(r.resources) ? r.resources[0] : undefined;
            return (
              <p key={i} className="mt-1 text-[13px] text-muted">
                and to <b className="font-medium text-fg">{Object.keys(r.actions).join(" and ")}</b> in {productName(r.product)}
                {on && "id" in on && <span className="text-fg"> {names.thing(r.product, on.id) ?? on.id}</span>}
                {r.environments?.length ? <> · {r.environments.join(", ")}</> : null}
                {i === all.length - 1 && <span className="text-subtle">. One yes covers all of it.</span>}
              </p>
            );
          })}
          {a.flow && (
            <p className="mt-1 text-[12px] text-subtle">
              <b className="font-medium text-fg">Flow guard:</b> {a.flow}.
            </p>
          )}
          {a.unusual && (
            <p className="mt-1 text-[12px] text-subtle">
              <b className="font-medium text-fg">Unusual:</b> {a.unusual}. {a.asked_because?.after_yes}
            </p>
          )}
          {changed ? (
            <p className="mt-1 text-[13px]">
              <span className="text-muted">Approve to keep the connection with the client as it is now, or deny to revoke it.</span>
              <span className="block text-[12px] text-subtle">
                asked {relative(a.created_at)} · expires {relative(a.expires_at)}
              </span>
            </p>
          ) : elevationRequest(a) ? (
            <p className="mt-1 text-[13px]">
              <span className="text-muted">For {forLabel(elevationRequest(a)!.for)}:</span> {elevationRequest(a)!.reason}
              <span className="block text-[12px] text-subtle">{ELEVATION_REACH_APPROVER}</span>
              <span className="text-[12px] text-subtle">asked {relative(a.created_at)} · expires {relative(a.expires_at)}</span>
              {there && (
                <Link href={answerHref(a, () => true)} className="mt-1 block w-fit text-[12px] text-accent hover:underline">
                  Open in {there.name}
                </Link>
              )}
            </p>
          ) : accessRequest(a) ? (
            <p className="mt-1 text-[13px]">
              <span className="text-muted">asks for {forLabel(accessRequest(a)!.for)}:</span> {accessRequest(a)!.reason}
              <span className="text-[12px] text-subtle"> · asked {relative(a.created_at)} · expires {relative(a.expires_at)}</span>
            </p>
          ) : (
            <p className="mt-1 text-[12px] text-subtle">
              asked {relative(a.created_at)} · expires {relative(a.expires_at)}
            </p>
          )}
          {a.asked_because && !changed && !elevationRequest(a) && !accessRequest(a) && !a.flow && !a.unusual && <p className="mt-1 text-[12px] text-subtle">{askedBecause(a.asked_because.kind)}.</p>}
          {a.fresh_factor_required && <p className="mt-1 text-[12px] text-subtle">Approving this takes your passkey, or a code from your authenticator app, for this request only.</p>}
          {gateProgress(a) && (
            <p className="mt-1 text-[12px] text-accent">
              {gateProgress(a)}
              {approvedHere && <span className="text-muted"> · you've approved: it waits for someone else</span>}
            </p>
          )}
        </div>
        <div className="flex shrink-0 flex-wrap gap-2 max-sm:[&>*]:min-h-10">
          {rememberable(a) && (
            <select
              value={remember}
              onChange={(e) => setRemember(e.target.value as Remember)}
              className={input}
              aria-label={a.flow ? "How long this approval also allows the same call" : "How long this approval also allows the same action on this resource"}
              title={a.flow ? "Also allow the same call, with the same arguments, without asking" : `Also allow ${a.action} on ${(a.resource && names.thing(a.product, a.resource)) ?? a.resource}${approvalWhere(a) ? ` (${approvalWhere(a)})` : ""}${a.scope_key ? `, that key in ${wholeEnvironment(a) ? "every folder of the environment" : "this folder and those under it"},` : wholeEnvironment(a) ? ", every folder of the environment," : " and every folder under it"} without asking`}
            >
              {rememberChoices(a).map((r) => (
                <option key={r.value} value={r.value}>
                  {r.label}
                </option>
              ))}
            </select>
          )}
          <button onClick={() => decide(true)} disabled={busy !== null || approvedHere} className={primary}>
            {busy === "approve" ? <span className="shimmer">Approving…</span> : "Approve"}
          </button>
          <button onClick={() => (denying ? decide(false) : setDenying(true))} disabled={busy !== null} className={btn}>
            {busy === "deny" ? <span className="shimmer">Denying…</span> : "Deny"}
          </button>
        </div>
      </div>
      {rememberable(a) && rememberCovers(a, remember) && <p className="mt-2 text-[12px] text-fg [overflow-wrap:anywhere]">{rememberCovers(a, remember)}</p>}
      {changed && <ClientDiff change={changed} />}
      {!accessRequest(a) && !elevationRequest(a) && !changed && (
        <Args args={a.args} names={names} first={[...pathLines(a, a.resource, a.environment), ...(a.query ? [{ name: "in its address", value: seen(a.query), said: false }] : []), ...carriedLines(a.carries)]} />
      )}
      {!accessRequest(a) && !elevationRequest(a) && !changed && <Details a={a} names={names} />}
      {askCode && (
        <form
          className="mt-3 flex gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            if (code.trim()) void decide(true, { totp: code.trim() });
          }}
        >
          <input
            autoFocus
            inputMode="numeric"
            autoComplete="one-time-code"
            aria-label="Code from your authenticator app"
            placeholder="Code from your authenticator app"
            value={code}
            onChange={(e) => setCode(e.target.value.replace(/\D/g, "").slice(0, 6))}
            className={`${input} w-full font-mono tracking-[0.15em]`}
          />
          <button type="submit" disabled={busy !== null || code.length !== 6} className={primary}>
            Approve
          </button>
        </form>
      )}
      {denying && (
        <input
          autoFocus
          value={reason}
          onChange={(e) => setReason(e.target.value)}
          onKeyDown={(e) => e.key === "Enter" && decide(false)}
          placeholder="Why (the agent sees this; optional). Enter to deny."
          maxLength={500}
          className={`${input} mt-3 w-full`}
        />
      )}
      <ErrorNote error={error} />
      {noFactor && (
        <div className="rise mt-3 space-y-2 rounded-lg border border-line-2 bg-raised p-3 text-[13px] text-muted">
          <p>Approving this takes a passkey, and you don&apos;t have one yet. A passkey is your fingerprint, your face or this device&apos;s PIN.</p>
          <p className="flex flex-wrap items-center gap-x-3 gap-y-2">
            {passkeysSupported() && (
              <button onClick={() => void addAndApprove()} disabled={busy !== null} className={primary}>
                {busy === "approve" ? <span className="shimmer">Adding…</span> : "Add a passkey and approve"}
              </button>
            )}
            <Link href="/dashboard/account" className="text-[12px] text-accent underline-offset-2 hover:underline">
              Use an authenticator app instead
            </Link>
          </p>
        </div>
      )}
      {added && error && <p className="mt-1.5 text-[12px] text-muted">Your passkey is added. Press Approve to go on.</p>}
    </article>
  );
}

/** The request exactly as it runs, and the rule that asked, folded away: for whoever wants to check. */
function Details({ a, names }: { a: Approval; names: Names }) {
  const rule = a.asked_because && askedBecauseText(a.asked_because, (id) => names.project(id) ?? id, (product, id) => names.thing(product, id) ?? id).rule;
  return (
    <details className="mt-2 text-[12px] text-subtle">
      <summary className="w-fit cursor-pointer list-none rounded-md transition-colors hover:text-fg [&::-webkit-details-marker]:hidden">Details</summary>
      <div className="mt-1 space-y-1 [overflow-wrap:anywhere]">
        <p className="font-mono">
          {a.method} {shown(a.path ?? a.route ?? "")}
          {a.query ? `?${shown(a.query)}` : ""}
          {a.tool && ` · ${a.tool}`}
        </p>
        {rule && <p>{rule}</p>}
        {a.args !== null && a.args !== undefined && (
          <pre className="max-h-56 overflow-auto rounded-lg border border-line-2 bg-raised p-3 leading-relaxed whitespace-pre-wrap text-muted">{shown(JSON.stringify(a.args, null, 2))}</pre>
        )}
      </div>
    </details>
  );
}

/** How to hear about a request: this browser's notifications, and a Slack channel. One quiet row. */
function Hear() {
  return (
    <div className="flex flex-wrap items-center gap-x-6 gap-y-2 text-[12px] text-muted empty:hidden">
      <NotifyMe />
      <ChatSetting />
    </div>
  );
}

/** Ask the browser for notifications, so a new approval reaches you while roll is in the background. */
function NotifyMe() {
  const [perm, setPerm] = useState<NotificationPermission | "unsupported">("unsupported");
  useEffect(() => setPerm(typeof Notification === "undefined" ? "unsupported" : Notification.permission), []);
  if (perm !== "default") return null;
  return (
    <p className="flex items-center gap-2 max-sm:w-full">
      <Bell className="size-3.5 shrink-0" />
      <span className="min-w-0 max-sm:flex-1">Get a notification while roll is open in the background.</span>
      <button onClick={() => void Notification.requestPermission().then(setPerm)} className={`${btn} shrink-0 max-sm:min-h-10`}>
        Notify me
      </button>
    </p>
  );
}

const integrations = createIntegrationsApi(call);

/**
 * Post approvals to a Slack channel too (roll code's chat ops: docs/permissions.md, "Approvals in
 * chat"); the people the install allows can then approve or deny from Slack.
 */
function ChatSetting() {
  const shown = useShownOwner();
  const [current, setCurrent] = useState<ChatTarget | null | undefined>(undefined);
  const [installs, setInstalls] = useState<ChatInstall[]>([]);
  const [install, setInstall] = useState("");
  const [channel, setChannel] = useState("");
  const [approvers, setApprovers] = useState("");
  const [open, setOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    accessApi
      .notify()
      .then((n) => {
        setCurrent(n.chat);
        setInstall(n.chat?.install ?? "");
        setChannel(n.chat?.channel ?? "");
        setApprovers(n.chat ? approversText(n.chat) : "");
      })
      .catch(() => setCurrent(null));
  }, []);
  useEffect(() => {
    if (!shown?.owner) return;
    integrations
      .list(shown.owner)
      .then((i) => setInstalls(i.slack.installs))
      .catch(() => setInstalls([]));
  }, [shown?.owner]);
  const save = async (chat: ChatTarget | null) => {
    setError(null);
    try {
      await accessApi.setNotify(chat);
      setCurrent(chat);
      setOpen(false);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };
  if (current === undefined) return null;
  const name = (id: string) => installs.find((i) => i.id === id)?.team_name ?? id;
  return (
    <>
      <p className="flex items-center gap-2 max-sm:w-full">
        <SlackMark className="size-3.5 shrink-0" />
        {current ? (
          <span className="min-w-0 max-sm:flex-1">
            Approvals are also posted to <b className="font-medium text-fg">#{current.channel}</b> in {name(current.install)}, where{" "}
            {current.approvers.length === 1 ? "one person" : `${current.approvers.length} people`} you named can decide them.
          </span>
        ) : (
          <span className="min-w-0 max-sm:flex-1">Post requests to a Slack channel, where people you name decide.</span>
        )}
        <button onClick={() => setOpen((o) => !o)} aria-expanded={open} className={`${btn} shrink-0 max-sm:min-h-10`}>
          {current ? "Change" : "Post to Slack"}
        </button>
        {current && (
          <button onClick={() => void save(null)} className={`${btn} shrink-0 max-sm:min-h-10`}>
            Stop
          </button>
        )}
      </p>
      {open && (
        <form
          className="rise flex w-full flex-wrap items-center gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            const { approvers: ids, people } = parseApprovers(approvers);
            if (install && channel.trim() && ids.length) void save({ install, channel: channel.trim().replace(/^#/, ""), approvers: ids, ...(Object.keys(people).length ? { people } : {}) });
          }}
        >
          <select value={install} onChange={(e) => setInstall(e.target.value)} className={input} aria-label="Slack workspace">
            <option value="">{installs.length ? "Slack workspace…" : "Connect Slack in the agents' integrations first"}</option>
            {installs.map((i) => (
              <option key={i.id} value={i.id}>
                {i.team_name}
              </option>
            ))}
          </select>
          <input value={channel} onChange={(e) => setChannel(e.target.value)} placeholder="Channel id (C0123…)" className={`${input} font-mono text-[12px]`} aria-label="Channel id" />
          <input
            value={approvers}
            onChange={(e) => setApprovers(e.target.value)}
            placeholder="Who may decide: Slack member ids (U0123…, U0456=usr_… links an account)"
            className={`${input} min-w-64 flex-1 font-mono text-[12px]`}
            aria-label="Approvers' Slack member ids"
          />
          <button type="submit" disabled={!install || !channel.trim() || parseApprovers(approvers).approvers.length === 0} className={primary}>
            Save
          </button>
        </form>
      )}
      {error && (
        <div className="w-full">
          <ErrorNote error={error} />
        </div>
      )}
    </>
  );
}
