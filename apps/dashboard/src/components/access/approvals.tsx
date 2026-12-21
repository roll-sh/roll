import { Bell, Hand } from "lucide-react";
import { useEffect, useState } from "react";
import { ELEVATION_REACH_APPROVER } from "@/lib/workspace-elevation";
import { accessApi, accessRequest, clientChange, elevationRequest, approversText, parseApprovers, approvalWhere, askedBecauseText, deciderName, forLabel, gateProgress, productName, rememberChoices, RISKY, rememberable, wholeEnvironment, type Approval, type ChatTarget, type FactorProof, type Remember } from "@/lib/access-api";
import { credentialJSON, passkeyProblem, requestOptions } from "@/lib/webauthn";
import { createIntegrationsApi, type ChatInstall } from "@/lib/integrations-api";
import { ApiError, call } from "@/lib/roll-api";
import { Link } from "@/components/link";
import { useShownOwner } from "../agents/use-connection";
import { btn, Connecting, danger, EmptyPanel, ErrorNote, input, Panel, primary } from "../ui";
import { ClientDiff } from "./client-change";
import { AccessShell, relative, usePoll } from "./shell";
import { useResourceNames } from "./use-names";

/**
 * `/dashboard/access/approvals`: requests waiting on you (an `ask` action), live, with exactly what
 * would run, and what you decided lately. `?id=` (the link in a pending answer) brings one to the
 * top.
 */
export function Approvals({ focus }: { focus?: string }) {
  const pending = usePoll(() => accessApi.approvals("pending"), 2500);
  const { data: me } = usePoll(() => accessApi.me(), 60_000);
  const recent = usePoll(() => accessApi.approvals(), 10_000);
  const refresh = async () => {
    await Promise.all([pending.refresh(), recent.refresh()]);
  };
  const waiting = [...(pending.data ?? [])].sort((a, b) => Number(b.id === focus) - Number(a.id === focus));
  const decided = (recent.data ?? []).filter((a) => a.state !== "pending").slice(0, 30);
  return (
    <AccessShell tab="approvals">
      <div className="space-y-6">
        <NotifyMe />
        <ChatSetting />
        <ErrorNote error={pending.error} />
        {pending.data === null ? (
          !pending.error && <Connecting />
        ) : waiting.length === 0 ? (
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
              <Pending key={a.id} a={a} focused={a.id === focus} refresh={refresh} viewer={deciderName(me)} />
            ))}
          </section>
        )}
        {decided.length > 0 && (
          <Panel title="Decided lately">
            <ul className="divide-y divide-line">
              {decided.map((a) => (
                <li key={a.id} className="flex items-center gap-3 px-5 py-2.5 text-[12px]">
                  <span className={`w-16 shrink-0 ${a.state === "denied" ? "text-danger" : a.state === "expired" ? "text-subtle" : "text-ok"}`}>{a.state}</span>
                  <span className="min-w-0 flex-1 truncate text-muted" title={a.state === "expired" && a.reason ? a.reason : undefined}>
                    {a.summary}
                    {a.state === "expired" && a.reason && <span className="text-subtle"> · {a.reason}</span>}
                  </span>
                  <span className="max-w-[45%] shrink-0 truncate text-subtle">
                    {a.grant_name} · {relative(a.decided_at ?? a.created_at)}
                  </span>
                </li>
              ))}
            </ul>
          </Panel>
        )}
      </div>
    </AccessShell>
  );
}

function Pending({ a, focused, refresh, viewer }: { a: Approval; focused: boolean; refresh: () => Promise<void>; viewer: string | null }) {
  const [busy, setBusy] = useState<"approve" | "deny" | null>(null);
  const [reason, setReason] = useState("");
  const [denying, setDenying] = useState(false);
  const [remember, setRemember] = useState<Remember>("once");
  const [error, setError] = useState<string | null>(null);
  // Approving takes a second factor the person hasn't set up: where they add one.
  const [noFactor, setNoFactor] = useState(false);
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
    setApprovedHere((await accessApi.approve(a.id, remember, proof)).state === "pending");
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
      setError(e instanceof Error ? e.message : String(e));
      setNoFactor(e instanceof ApiError && e.code === "no_second_factor");
    } finally {
      setBusy(null);
    }
  };
  // A client's change is the connection's consent again: approving keeps it, denying revokes it.
  const changed = clientChange(a);
  const destructive = RISKY.includes(a.action) && !changed;
  const { resourceName } = useResourceNames();
  return (
    <article className={`rise rounded-xl border bg-panel p-5 ${focused ? "border-accent/60" : "border-line"}`}>
      <div className="flex flex-wrap items-start gap-3">
        <div className="min-w-0 flex-1 max-sm:basis-full">
          {changed ? (
            <>
              <p className="text-[12px] text-subtle">
                <b className="font-medium text-fg">{a.grant_name}</b> is held: its client changed since you consented
              </p>
              <h2 className="mt-1 truncate font-mono text-[14px]">{changed.client}</h2>
            </>
          ) : (
            <>
              <p className="text-[12px] text-subtle">
                <b className="font-medium text-fg">{a.grant_name}</b> wants to <b className={`font-medium ${destructive ? "text-danger" : "text-fg"}`}>{a.action}</b> in{" "}
                {productName(a.product)}
                {a.tool ? (
                  <>
                    {" "}
                    via <code className="font-mono">{a.tool}</code>
                  </>
                ) : null}
              </p>
              <h2 className="mt-1 truncate font-mono text-[14px]">
                <span title={a.resource ?? undefined}>{a.resource ? resourceName(a.product, a.resource) : productName(a.product)}</span>
                {(approvalWhere(a) || (accessRequest(a) && "every environment")) && <span className="text-muted"> · {approvalWhere(a) || "every environment"}</span>}
              </h2>
            </>
          )}
          {a.also && (
            <p className="mt-1 text-[12px] text-subtle">
              and <b className="font-medium text-fg">{Object.keys(a.also.actions).join(", ")}</b> in {productName(a.also.product)}
              {Array.isArray(a.also.resources) && a.also.resources[0] && "id" in a.also.resources[0] ? (
                <code className="font-mono"> {resourceName(a.also.product, a.also.resources[0].id)}</code>
              ) : null}
              <span> (the route&apos;s own: approving covers it, remembering keeps it)</span>
            </p>
          )}
          {a.flow && (
            <p className="mt-1 text-[12px] text-subtle">
              <b className="font-medium text-fg">Flow guard:</b> {a.flow}. Approving lets this destination through for an hour.
            </p>
          )}
          {a.unusual && (
            <p className="mt-1 text-[12px] text-subtle">
              <b className="font-medium text-fg">Unusual:</b> {a.unusual}. Approving lets it through for the rest of the day.
            </p>
          )}
          {changed ? (
            <p className="mt-1 text-[13px]">
              <span className="text-muted">Approve to keep the connection with the client as it is now, or deny to revoke it.</span>
              <span className="block font-mono text-[11px] text-subtle">
                asked {relative(a.created_at)} · expires {relative(a.expires_at)}
              </span>
            </p>
          ) : elevationRequest(a) ? (
            <p className="mt-1 text-[13px]">
              <span className="text-muted">asks to be {elevationRequest(a)!.role} for {forLabel(elevationRequest(a)!.for)}:</span> {elevationRequest(a)!.reason}
              <span className="block text-[12px] text-subtle">{ELEVATION_REACH_APPROVER}</span>
              <span className="font-mono text-[11px] text-subtle">asked {relative(a.created_at)} · expires {relative(a.expires_at)}</span>
            </p>
          ) : accessRequest(a) ? (
            <p className="mt-1 text-[13px]">
              <span className="text-muted">asks for {forLabel(accessRequest(a)!.for)}:</span> {accessRequest(a)!.reason}
              <span className="font-mono text-[11px] text-subtle"> · asked {relative(a.created_at)} · expires {relative(a.expires_at)}</span>
            </p>
          ) : (
            <p className="mt-1 font-mono text-[11px] [overflow-wrap:anywhere] text-subtle">
              {a.method} {a.path}
              {a.query ? `?${a.query}` : ""} · asked {relative(a.created_at)} · expires {relative(a.expires_at)}
            </p>
          )}
          {a.asked_because && !changed && !elevationRequest(a) && !accessRequest(a) && !a.flow && <AskedBecause a={a} />}
          {a.fresh_factor_required && <p className="mt-1 text-[12px] text-subtle">Approving this takes your passkey, or a code from your authenticator app, for this request only.</p>}
          {gateProgress(a) && (
            <p className="mt-1 text-[12px] text-accent">
              {gateProgress(a)}
              {approvedHere && <span className="text-muted"> · you've approved: it waits for someone else</span>}
            </p>
          )}
        </div>
        <div className="flex shrink-0 flex-wrap gap-2">
          {rememberable(a) && (
            <select
              value={remember}
              onChange={(e) => setRemember(e.target.value as Remember)}
              className={input}
              aria-label="How long this approval also allows the same action on this resource"
              title={`Also allow ${a.action} on ${a.resource}${approvalWhere(a) ? ` (${approvalWhere(a)})` : ""}${a.scope_key ? `, that key in ${wholeEnvironment(a) ? "every folder of the environment" : "this folder and those under it"},` : wholeEnvironment(a) ? ", every folder of the environment," : " and every folder under it"} without asking`}
            >
              {rememberChoices(a).map((r) => (
                <option key={r.value} value={r.value}>
                  {r.label}
                </option>
              ))}
            </select>
          )}
          <button onClick={() => decide(true)} disabled={busy !== null || approvedHere} className={destructive ? danger : primary}>
            {busy === "approve" ? <span className="shimmer">Approving…</span> : "Approve"}
          </button>
          <button onClick={() => (denying ? decide(false) : setDenying(true))} disabled={busy !== null} className={btn}>
            {busy === "deny" ? <span className="shimmer">Denying…</span> : "Deny"}
          </button>
        </div>
      </div>
      {changed && <ClientDiff change={changed} />}
      {a.args !== null && a.args !== undefined && !accessRequest(a) && !elevationRequest(a) && !changed && <Args args={a.args} />}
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
          <button type="submit" disabled={busy !== null || code.length !== 6} className={destructive ? danger : primary}>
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
        <p className="mt-1.5 text-[12px]">
          <Link href="/dashboard/account#passkeys" className="text-accent underline-offset-2 hover:underline">
            Add a passkey or an authenticator app
          </Link>
          , then come back to approve it.
        </p>
      )}
    </article>
  );
}

/** Why it asked (the rule, the policy's agents_ask, a spent quota), and the rule that did: the mail says the why in fixed words only. */
function AskedBecause({ a }: { a: Approval }) {
  const { because, rule } = askedBecauseText(a.asked_because!);
  return (
    <p className="mt-1 text-[12px] break-words text-subtle">
      <span className="text-muted">{because}.</span>
      {rule && <span> {rule}</span>}
    </p>
  );
}

/** Ask the browser for notifications, so a new approval reaches you while roll is in the background. */
function NotifyMe() {
  const [perm, setPerm] = useState<NotificationPermission | "unsupported">("unsupported");
  useEffect(() => setPerm(typeof Notification === "undefined" ? "unsupported" : Notification.permission), []);
  if (perm !== "default") return null;
  return (
    <p className="flex flex-wrap items-center gap-2 text-[12px] text-muted">
      <Bell className="size-3.5" />
      Get a notification when a request starts waiting, while roll is open in the background.
      <button onClick={() => void Notification.requestPermission().then(setPerm)} className={btn}>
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
    <div className="space-y-2 text-[12px] text-muted">
      <p className="flex flex-wrap items-center gap-2">
        {current ? (
          <>
            Approvals are also posted to <b className="font-medium text-fg">#{current.channel}</b> in {name(current.install)}, where{" "}
            {current.approvers.length === 1 ? "one person" : `${current.approvers.length} people`} you named can decide them.
          </>
        ) : (
          "Approvals can be posted to a Slack channel, where the people you name approve or deny them."
        )}
        <button onClick={() => setOpen((o) => !o)} className={btn}>
          {current ? "Change" : "Post to Slack"}
        </button>
        {current && (
          <button onClick={() => void save(null)} className={btn}>
            Stop
          </button>
        )}
      </p>
      {open && (
        <form
          className="rise flex flex-wrap items-center gap-2"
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
      <ErrorNote error={error} />
    </div>
  );
}

/**
 * What a request would do, readable: a push's ref updates as a list, SQL, CQL or a Redis command as
 * code, anything else as its JSON (secrets in it were redacted when it was asked).
 */
function Args({ args }: { args: unknown }) {
  const box = "mt-3 max-h-56 overflow-auto rounded-lg border border-line bg-bg p-3 font-mono text-[11px] leading-relaxed text-muted";
  const o = (args && typeof args === "object" ? args : {}) as Record<string, unknown>;
  if (Array.isArray(o.updates)) {
    const zero = (s: unknown) => typeof s === "string" && /^0+$/.test(s);
    return (
      <ul className={box}>
        {(o.updates as { ref: string; old: string; new: string; action: string }[]).map((u) => (
          <li key={u.ref}>
            <span className={u.action === "delete" || u.action === "deploy" ? "text-danger" : "text-fg"}>{u.action}</span> {u.ref}{" "}
            <span className="text-subtle">{zero(u.old) ? "(new)" : zero(u.new) ? "(deleted)" : `${u.old.slice(0, 8)} → ${u.new.slice(0, 8)}`}</span>
          </li>
        ))}
      </ul>
    );
  }
  // An upstream MCP server's tool: what the agent sends it, in the agent's words (it may have read
  // them anywhere), redacted as roll keeps any request.
  if (typeof o.tool === "string" && o.arguments !== undefined) {
    return (
      <div className={box}>
        <p className="font-sans text-[12px] text-subtle">
          The agent sends <span className="font-mono text-fg">{o.tool}</span> these arguments, in its own words:
        </p>
        <pre className="mt-2 whitespace-pre-wrap text-fg">{JSON.stringify(o.arguments, null, 2)}</pre>
      </div>
    );
  }
  const code = typeof o.sql === "string" ? o.sql : typeof o.query === "string" ? o.query : Array.isArray(o.command) ? (o.command as unknown[]).join(" ") : null;
  if (code !== null) return <pre className={`${box} whitespace-pre-wrap text-fg`}>{code}</pre>;
  return <pre className={box}>{JSON.stringify(args, null, 2)}</pre>;
}
