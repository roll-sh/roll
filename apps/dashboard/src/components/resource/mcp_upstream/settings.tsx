import { useEffect, useRef, useState } from "react";
import { ArrowRight, Check, Copy } from "lucide-react";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { inTurn, onlyMine } from "@/lib/only-mine";
import { accountsApi, type SsoConnection } from "@/lib/accounts-api";
import { copySecret } from "@/lib/clipboard";
import { useKnown } from "@/lib/known";
import { gatewayApi, hookUrlProblem, lastErrorText, NO_LIMITS, RETENTION_DEFAULT, RETENTION_MAX, SENSITIVE_KINDS, type Limits, type SensitiveKind, type Upstream } from "@/lib/mcp-gateway-api";
import { formatCount } from "@/lib/format-count";
import { useViewer } from "@/lib/viewer";
import { workspace } from "@/lib/workspace-store";
import { Exact } from "../../workspace/exact";
import { unread } from "../../workspace/trouble";
import { usePageAddress } from "../address";
import { useOpenCard } from "../open";
import { AddLine, Amount, DeleteForGood, Line, Lines, Pick, Setting, SettingsPage, useKept } from "../settings";
import { Button } from "../states";
import { showNotice } from "@/lib/notice";
import { useShownOnce } from "../here";
import { setServer, useCalls, useOpenServer } from "./data";
import { Theirs } from "./theirs";
import { dated, sentence, when } from "./words";

type Kept = ReturnType<typeof useKept>;
export function Settings() {
  const { up, manages } = useOpenServer();
  const { card, close, remove } = useOpenCard();
  const viewer = useViewer();
  const kept = useKept();
  const about = { id: "about", title: "About", children: <About /> };
  if (!manages) return <SettingsPage kept={kept} sections={[about]} />;
  // Only roll's own operator joins a company's sign-in to a server.
  const operator = viewer.status === "signed_in" && viewer.admin;
  return (
    <SettingsPage
      kept={kept}
      sections={[
        { id: "limits", title: "Limits", children: <Limit kept={kept} /> },
        { id: "privacy", title: "Privacy", children: <Privacy kept={kept} /> },
        { id: "check", title: "Your own check", children: <Hook kept={kept} /> },
        ...(operator && up.auth === "oauth" ? [{ id: "company", title: "Company sign-in", children: <Company kept={kept} /> }] : []),
        about,
        {
          id: "remove",
          title: "Remove",
          last: true,
          children: (
            <DeleteForGood
              name={card.name}
              what="server"
              verb="Remove"
              says={`Its tools leave every agent${up.auth === "oauth" ? ", everybody's sign-in ends" : ""} and the calls that were kept go with it. ${up.stdio ? `roll runs it in the app mcp-${up.name}, which is deleted too.` : `Nothing changes at ${card.name} itself.`}`}
              done={async () => {
                await gatewayApi.remove(up.id);
                close();
                if (remove) remove();
                else workspace.forget("mcp_upstream", up.id);
              }}
            />
          ),
        },
      ]}
    />
  );
}

/** Shown at once, saved, and with the way back, unless it can't bring back what went (`gone`). */
function useChange(kept: Kept) {
  const { up } = useOpenServer();
  return (to: Partial<Upstream>, send: (to: Partial<Upstream>) => Promise<unknown>, say?: string, gone?: boolean) => {
    const was = Object.fromEntries(Object.keys(to).map((k) => [k, up[k as keyof Upstream]])) as Partial<Upstream>;
    const show = (p: Partial<Upstream>) => setServer(up.id, (u) => ({ ...u, ...p }));
    show(to);
    void kept.save(() => send(to), {
      say,
      undo: gone
        ? undefined
        : () => {
            show(was);
            return send(was);
          },
      back: () => show(was),
    });
  };
}

function Limit({ kept }: { kept: Kept }) {
  const { up, detail } = useOpenServer();
  const { card } = useOpenCard();
  const limits = up.limits ?? NO_LIMITS;
  /** Only this one is sent, also on the way back: somebody else may have changed the other meanwhile. */
  const set = (which: keyof Limits, n: number | null) => {
    const show = (v: number | null) => setServer(up.id, (u) => ({ ...u, limits: { ...(u.limits ?? NO_LIMITS), [which]: v } }));
    const send = (v: number | null) => {
      show(v);
      return gatewayApi.limit(up.id, { [which]: v });
    };
    // Whole calls, as many as the server takes.
    const fit = n == null ? null : Math.min(100_000, Math.max(1, Math.round(n)));
    void kept.save(() => send(fit), { say: "Counts from the next call", undo: () => send(limits[which]), back: () => show(limits[which]) });
  };
  const s = detail.value?.stats;
  const bad = s ? ([[s.tool_errors, "failed"], [s.unreachable, "got no answer"], [s.limited, "over a limit"]] as const).filter(([n]) => n > 0).map(([n, what]) => `${formatCount(n)} ${what}`) : [];
  return (
    <>
      <Setting name="All calls together" hint="More than that are refused, and the agent is told to wait." control={<Amount label="All calls together" value={limits.calls_per_minute} unit="a minute" onChange={(n) => set("calls_per_minute", n)} />} />
      <Setting name={up.auth === "oauth" ? "Each person" : "Each token"} control={<Amount label={up.auth === "oauth" ? "Each person" : "Each token"} value={limits.per_caller_per_minute} unit="a minute" onChange={(n) => set("per_caller_per_minute", n)} />} />
      {s && (
        <Setting
          name={`The last ${s.window_minutes} minutes`}
          hint={
            s.calls
              ? `${formatCount(s.calls)} ${s.calls === 1 ? "call" : "calls"}${bad.length ? `, ${bad.join(", ")}` : ", all answered"}.${s.p95_ms != null ? ` 95 of 100 took under ${formatCount(s.p95_ms)} ms.` : ""} Counted by the one roll server that answered you.`
              : "No calls. Counted by the one roll server that answered you."
          }
        >
          {s.last_error && s.last_error_at && <Said at={s.last_error_at} own={"text" in s.last_error ? s.last_error.text : undefined} name={card.name} />}
        </Setting>
      )}
    </>
  );
}
/** Why a call last failed. The outside server's own words can be about anybody's call, so they're asked for. */
function Said({ at, own, name }: { at: number; own?: string; name: string }) {
  const { up } = useOpenServer();
  const read = async () => {
    const last = (await gatewayApi.upstream(up.id)).stats?.last_error;
    return last ? lastErrorText(last) : "Nothing any more.";
  };
  return (
    <div className="mu-said">
      <span>
        The last one failed at {when(at)}. {own && sentence(own)}
      </span>
      {own === undefined && <Theirs name={name} read={read} />}
    </div>
  );
}

function Privacy({ kept }: { kept: Kept }) {
  const { up } = useOpenServer();
  const { card } = useOpenCard();
  const change = useChange(kept);
  const { go } = usePageAddress();
  const days = up.recording?.retention_days ?? 0;
  const before = !!useCalls(up, true).value?.list.length;
  const mask = up.mask ?? [];
  const [asks, asked] = useState(0);
  /** They're saved as one list, and somebody else may have hidden another meanwhile: only this one changes. */
  const hide = (kind: SensitiveKind, on: boolean) => {
    const to = on ? [...mask, kind] : mask.filter((k) => k !== kind);
    const send = ({ mask: next = [] }: Partial<Upstream>) =>
      inTurn(`mask of ${up.id}`, async () => {
        const all = onlyMine(next === to ? mask : to, next, (await gatewayApi.upstream(up.id)).mask ?? []);
        await gatewayApi.setMask(up.id, all);
        setServer(up.id, (u) => ({ ...u, mask: all }));
      });
    change({ mask: to }, send, on ? "Hidden from the next answer" : "Shown again");
  };
  const keep = async (n: number) => {
    let gone = false;
    if (n) {
      // The number counts for what's kept already too, also when keeping was off in between.
      const older = await gatewayApi.recordingsBefore(up.id, Date.now() - n * 86_400_000).then((r) => r.records.length, () => null);
      if (older !== 0) {
        const which = older === null ? "Calls that are older" : older === 1 ? "The one call that's older" : `${older === 200 ? "The 200 or more" : `The ${older}`} calls that are older`;
        const sure = await confirmAction(`Keep calls for ${n} ${n === 1 ? "day" : "days"}? ${which} can't be opened any more and ${older === 1 ? "is" : "are"} deleted. That can't be undone.`, { action: "Remove the older ones", danger: true });
        // Whatever was typed goes back to what it is.
        if (!sure) return asked((k) => k + 1);
        gone = true;
      }
    }
    change({ recording: n ? { set_at: Date.now(), set_by: up.recording?.set_by ?? "", ...up.recording, retention_days: n } : null }, (p) => (p.recording ? gatewayApi.setRecording(up.id, p.recording.retention_days) : gatewayApi.stopRecording(up.id)), n ? `Calls are kept for ${n} ${n === 1 ? "day" : "days"}` : "Nothing more is kept", gone);
  };
  return (
    <>
      <Setting
        name="Keep calls"
        hint={
          up.auth === "oauth"
            ? "Who called what, and how it went. What a call sent and got is never kept here, since it's made with a person's own sign-in."
            : days
              ? "Who called what, how it went, and what it sent and got. Admins can open one, and the audit log says who did."
              : "Nothing is kept now. Once it's on, roll keeps who called what, how it went, and what everybody's calls sent and got. Admins can open one, and the audit log says who did."
        }
        control={
          <>
            {days > 0 && <Amount key={asks} label="How long calls are kept" value={days} unit={days === 1 ? "day" : "days"} none="Don't keep" onChange={(n) => void keep(n == null ? 0 : Math.min(RETENTION_MAX, Math.max(1, Math.round(n))))} />}
            <Switch checked={days > 0} aria-label="Keep calls" onCheckedChange={(v) => void keep(v ? RETENTION_DEFAULT : 0)} />
          </>
        }
      >
        {!days && before && (
          <button type="button" className="ls-add" onClick={() => go({ place: "calls", show: "kept" })}>
            <ArrowRight />
            What was kept before stays until its time is over
          </button>
        )}
      </Setting>
      <Setting name="Hide in answers" hint={`Agents get dots in its place, and so does whatever is kept. Found by its shape, so ${card.name} can still send some in a form nobody expects.`}>
        <Lines>
          {SENSITIVE_KINDS.map(({ kind, label, masked }) => {
            return (
              <Line key={kind}>
                <b>{label}</b>
                <span className="ls-gap" />
                <code className="ls-less">{masked}</code>
                <Switch size="sm" checked={mask.includes(kind)} aria-label={`Hide ${label.toLowerCase()}`} onCheckedChange={(v) => hide(kind, v)} />
              </Line>
            );
          })}
        </Lines>
      </Setting>
    </>
  );
}

const origin = (url: string) => {
  try {
    return new URL(url).origin;
  } catch {
    return url;
  }
};
/** An address of theirs that's asked about every call. */
function Hook({ kept }: { kept: Kept }) {
  const { up, detail, byOf } = useOpenServer();
  const { card } = useOpenCard();
  const [secret, show] = useShownOnce<string>("its secret");
  const s = detail.value?.stats;
  const set = (url: string) =>
    kept.save(
      async () => {
        const made = await gatewayApi.setHook(up.id, url.trim());
        setServer(up.id, (u) => ({ ...u, hook: made.hook }));
        show(made.secret, {
          name: `${origin(url).replace(/^https:\/\//, "")}, asked about every call of ${card.name},`,
          unseen: "its secret",
          end: () => gatewayApi.removeHook(up.id).then(() => setServer(up.id, (u) => ({ ...u, hook: null }))),
        });
      },
      { say: `${origin(url).replace(/^https:\/\//, "")} is asked from the next call` },
    );
  const drop = async () => {
    if (!(await confirmAction("Stop asking? Calls go through without your check from the next one on, and its secret stops working.", { action: "Stop asking" }))) return;
    void kept.save(
      async () => {
        await gatewayApi.removeHook(up.id);
        setServer(up.id, (u) => ({ ...u, hook: null }));
        show(undefined);
      },
      { say: "Calls go through without it" },
    );
  };
  const refused = [s?.hook_denied && `${formatCount(s.hook_denied)} refused`, s?.hook_redacted && `${formatCount(s.hook_redacted)} answers changed`, s?.hook_failed && `${formatCount(s.hook_failed)} stopped because it didn't answer`].filter(Boolean);
  return (
    <Setting name="Ask your own server about every call" hint="It can let a call through, refuse it or hide a part of the answer. When it doesn't answer, the call is refused.">
      {up.hook ? (
        <Lines>
          <Line>
            <b data-wide>{up.hook.origin.replace(/^https:\/\//, "")}</b>
            <span className="ls-less">
              Since {dated(up.hook.set_at)}, by {byOf(up.hook.set_by)}
            </span>
            <span className="ls-gap" />
            <button className="ls-button" onClick={() => void drop()}>
              Stop asking
            </button>
          </Line>
        </Lines>
      ) : null}
      {secret && <Once value={secret} done={() => show(undefined)} />}
      {refused.length > 0 && <p>{refused.join(", ")} since this roll server started.</p>}
      {s?.last_hook_failure && (
        <p>
          It last failed at {when(s.last_hook_failure.at)}. {sentence(s.last_hook_failure.text)}
        </p>
      )}
      <AddLine hint="https://checks.example.com/mcp" check={(v) => hookUrlProblem(v)?.replace("A hook is an https URL.", "It needs an address that starts with https://") ?? undefined} add={(url) => void set(url)}>
        {up.hook ? "Use another address" : "Add an address"}
      </AddLine>
    </Setting>
  );
}
function Once({ value, done }: { value: string; done: () => void }) {
  const [copied, set] = useState(false);
  const here = useRef<HTMLDivElement>(null);
  useEffect(() => void here.current!.scrollIntoView({ block: "nearest" }), []);
  return (
    <div className="mu-once" role="status" ref={here}>
      <p>
        <b>Its secret</b> Check each question&apos;s signature with it. It&apos;s only shown now.
      </p>
      <div className="mu-code">
        <pre>{value}</pre>
        <Button onClick={() => void copySecret(value).then(() => set(true), () => {})}>
          {copied ? <Check /> : <Copy />}
          {copied ? "Copied" : "Copy"}
        </Button>
        <Button onClick={done}>Done</Button>
      </div>
    </div>
  );
}

/** People who sign in to roll through their company are signed in here too. */
function Company({ kept }: { kept: Kept }) {
  const { up, detail } = useOpenServer();
  const { card } = useOpenCard();
  const ema = up.oauth?.ema ?? null;
  const ways = useKnown<SsoConnection[]>("sso", { read: () => accountsApi.ssoConnections() });
  const usable = (ways.value ?? []).filter((c) => c.ema || c.id === ema?.connection);
  const wrong = !ways.value && ways.error ? unread(ways.error) : undefined;
  const s = detail.value?.stats;
  const set = async (id: string) => {
    if (!id && !(await confirmAction(`Turn the company sign-in off? Everybody it signed in at ${card.name} is signed out there, and signs in for themselves.`, { action: "Turn it off", danger: true }))) return;
    void kept.save(
      async () => {
        const next = await gatewayApi.setEma(up.id, id || null);
        setServer(up.id, (u) => ({ ...u, oauth: next.oauth }));
      },
      { say: id ? "They're signed in here from now on" : "Everybody signs in for themselves" },
    );
  };
  return (
    <Setting
      name={`Signs people in at ${card.name}`}
      hint={wrong ? `Couldn't read who signs in through a company. ${wrong.says}` : ways.value && !usable.length ? "No single sign-on does this yet. It's turned on there first, under Single sign-on." : "Whoever signs in to roll with it needs no sign-in of their own here."}
      control={wrong ? <button type="button" className="ls-button" data-quiet onClick={() => void ways.again()}>Try again</button> : usable.length > 0 && <Pick label="The company's sign-in" value={ema?.connection ?? ""} options={[["", "Nobody"] as const, ...usable.map((c) => [c.id, c.name] as const)]} onChange={(id) => void set(id)} />}
    >
      {wrong?.exact && <Exact text={wrong.exact} />}
      {!!s?.ema_refusals && s.last_ema_refusal && (
        <p>
          {formatCount(s.ema_refusals)} got no sign-in here, the last at {when(s.last_ema_refusal.at)}. {s.last_ema_refusal.text}
        </p>
      )}
    </Setting>
  );
}

function About() {
  const { up, byOf, manages } = useOpenServer();
  const c = up.credential;
  const facts: (readonly [string, string | null | undefined])[] = [
    ["Address", up.origin],
    ["Sign-in", up.auth === "oauth" ? `Everybody's own${up.oauth?.issuer ? `, at ${up.oauth.issuer.replace(/^https?:\/\//, "")}` : ""}` : up.project ? "The project's key" : "One key, of whoever runs this roll"],
    ["Asks for", up.oauth?.scopes],
    ["Key", c && `${!c.ref ? "Kept by roll" : manages ? c.ref : "A secret of the project"}, sent as ${c.header}${c.scheme ? ` ${c.scheme}` : ""}`],
    ["App", up.service ? `${up.service.environment}, at ${up.service.path}` : up.stdio && `mcp-${up.name}, which roll runs`],
    ["Protocol", up.protocol],
    ["Added", `${dated(up.created_at)}, by ${byOf(up.created_by)}`],
  ];
  return (
    <Lines>
      {facts.map(
        ([name, says]) =>
          says && (
            <Line key={name}>
              <span>{name}</span>
              <span className="ls-gap" />
              <b data-wide title={says}>
                {says}
              </b>
            </Line>
          ),
      )}
    </Lines>
  );
}
