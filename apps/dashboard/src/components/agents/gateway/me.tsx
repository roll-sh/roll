/**
 * "Your model access" (docs/code/gateway.md): a person's own page on an owner's gateway, for the
 * owner, its org's admins and its members. Their numbers this week, the accounts they connected
 * (theirs alone to sign in again, pause and remove; everyone on the gateway uses them), their keys
 * for the public address, what they used and what their keys allow. Of everyone else only totals:
 * the relay never sends this page another person's email, key or usage (`GET …/gateway/me`).
 *
 * It sits in the gateway popup's frame. Whoever manages the gateway switches to Whole gateway (the
 * popup) from its header; a member sees only this.
 */

import { KeyRound, MoreHorizontal, Sparkle, X } from "lucide-react";
import { useCallback, useEffect, useMemo, useState } from "react";
import type { GatewayAccount, GatewayClient, GatewayMe, SubscriptionProvider } from "@/lib/agents-api";
import { useSession } from "@/lib/accounts-session";
import { DEMO_OWNER } from "@/lib/agents-client";
import type { GatewayApi } from "@/lib/agents-gateway-api";
import { compact, usd } from "@/lib/agents-gateway";
import { showAgents } from "@/lib/agents-surface";
import { codeShell } from "@/lib/code-shell";
import { gatewaySigninsAt, MODEL_PROVIDERS, signinName, type ModelProvider } from "@/lib/model-access";
import { confirmAction } from "@/components/confirm-dialog";
import { Portrait } from "@/components/repo/avatar";
import { AccountLogo, modelLogo } from "../account-logos";
import { Menu } from "../menu";
import { ACCOUNT_STATE, MarkChip, SubscriptionSignIn, tileClass } from "../model-access";
import { ago } from "../shared";
import { cn, Popover, PopoverPopup, PopoverTrigger, Segmented, Select } from "../ui";
import { Dialog, DialogSheet, DialogTitle } from "../ui/dialog";
import { connectCommand } from "@/lib/gateway-connect";
import { CopyButton, limitsWords, NewKeyDialog } from "./keys";
import { Bar, Big, ModelMark, Panel, pct } from "./panes";
import { closeGatewayMe, openGatewayPopup, useGatewayMe, type GatewayTab } from "./popup-state";
import { message, primaryBtn, Problem, textBtn } from "./shared";

/** At most this many owners are asked for a page (the person's own and their orgs). */
const MAX_OWNERS = 8;
const POLL_MS = 20_000;

export default function GatewayMeSheet({ api, agentsOwner }: { api: GatewayApi; agentsOwner: string | null }) {
  const now = useGatewayMe();
  return (
    <DialogSheet
      open={now.open}
      onClose={closeGatewayMe}
      label="Your model access"
      viewportClassName="fixed inset-0 z-[125] grid place-items-center p-2 sm:p-6"
      className="flex h-[min(820px,100%)] w-[min(1180px,100%)] min-w-0 flex-col overflow-hidden rounded-2xl border border-line-2 bg-sheet text-fg shadow-sheet inset-shadow-highlight"
    >
      <MePage api={api} asked={now.owner} agentsOwner={agentsOwner} open={now.open} />
    </DialogSheet>
  );
}

/** The owners whose gateway may be the person's: the one asked for, else the agents' owner, their own and their orgs. */
function useOwners(asked: string | undefined, agentsOwner: string | null): string[] | null {
  const [list, setList] = useState<string[] | null>(asked ? [asked] : null);
  useEffect(() => {
    if (asked) return void setList([asked]);
    const base = agentsOwner ? [agentsOwner] : [];
    if (agentsOwner === DEMO_OWNER) return void setList(base);
    let live = true;
    codeShell.info().then(
      ({ auth }) => {
        const own = auth?.caller.owner ? [auth.caller.owner] : [];
        live && setList([...new Set([...base, ...own, ...Object.keys(auth?.caller.orgs ?? {})])].slice(0, MAX_OWNERS));
      },
      () => live && setList(base),
    );
    return () => {
      live = false;
    };
  }, [asked, agentsOwner]);
  return list;
}

type Found = GatewayMe | Error | null;

function MePage({ api, asked, agentsOwner, open }: { api: GatewayApi; asked: string | undefined; agentsOwner: string | null; open: boolean }) {
  const owners = useOwners(asked, agentsOwner);
  const session = useSession();
  const handle = session.status === "signed_in" ? session.user.handle : "";
  const [pages, setPages] = useState<Map<string, Found> | null>(null);
  const [picked, setPicked] = useState<string | null>(null);
  const load = useCallback(async () => {
    if (!owners) return;
    const got = await Promise.all(owners.map(async (o) => [o, await api.me(o).catch((e: unknown) => (e instanceof Error ? e : new Error(String(e))))] as const));
    setPages(new Map(got));
  }, [api, owners]);
  useEffect(() => {
    if (!open) return;
    void load();
    const t = window.setInterval(() => void load(), POLL_MS);
    return () => window.clearInterval(t);
  }, [open, load]);
  const found = owners?.filter((o) => { const p = pages?.get(o); return p && !(p instanceof Error); }) ?? [];
  const owner = picked && found.includes(picked) ? picked : asked ?? (agentsOwner && found.includes(agentsOwner) ? agentsOwner : found[0]);
  const page = owner ? pages?.get(owner) : undefined;
  const me = page && !(page instanceof Error) ? page : null;
  const failed = page instanceof Error ? page : !found.length ? [...(pages?.values() ?? [])].find((p): p is Error => p instanceof Error) : undefined;

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <header className="flex items-center gap-3 border-b border-line px-4 py-3.5 sm:px-5">
        {me ? (
          <Portrait name={handle || me.name} size={36} />
        ) : (
          <span className="size-9 shrink-0 rounded-full bg-fg/[0.06]" aria-hidden />
        )}
        <div className="min-w-0 flex-1">
          <DialogTitle className="text-[15px] font-[590] tracking-[-0.02em]">Your model access</DialogTitle>
          <p className="mt-0.5 truncate text-[12px] text-muted">{me ? who(me) : pages ? " " : "Looking for your gateway…"}</p>
        </div>
        {found.length > 1 && !asked && <Select label="Whose gateway" className="w-36 max-sm:hidden" value={owner ?? found[0]} onChange={setPicked} options={found.map((o) => ({ value: o, label: o }))} />}
        {me?.manages && owner === agentsOwner && (
          <Segmented
            label="Show"
            value="you"
            onChange={(v) => v === "gateway" && wholeGateway()}
            options={[
              { value: "you", label: "You" },
              { value: "gateway", label: "Whole gateway" },
            ]}
          />
        )}
        <button type="button" onClick={closeGatewayMe} aria-label="Close" className="grid size-8 shrink-0 place-items-center rounded-lg text-subtle transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg">
          <X className="size-4" strokeWidth={1.75} />
        </button>
      </header>
      <div className="min-h-0 flex-1 overflow-y-auto">
        {me && owner ? (
          <Body me={me} owner={owner} api={api} reload={load} switchable={me.manages && owner === agentsOwner} />
        ) : failed ? (
          <div className="p-6">
            <Problem>{message(failed)}</Problem>
          </div>
        ) : pages ? (
          <div className="grid place-items-center px-6 py-16 text-center">
            <p className="text-[14px] font-medium">No model access yet</p>
            <p className="mt-1 max-w-sm text-[12.5px] text-muted">None of your teams has set up a gateway. Whoever manages one sets it up from the agents&apos; canvas, and then you connect your own accounts and computers here.</p>
          </div>
        ) : (
          <div className="space-y-3 p-6" aria-busy>
            <div className="h-16 w-1/2 rounded-xl bg-fg/[0.04]" />
            <div className="h-48 rounded-xl bg-fg/[0.04]" />
          </div>
        )}
      </div>
    </div>
  );
}

/** "Ada · member of acme · through the acme gateway on ai-server". */
function who(me: GatewayMe): string {
  const where = me.role === "owner" ? `your gateway on ${me.host}` : `${me.role} of ${me.owner} · through the ${me.owner} gateway on ${me.host}`;
  return [me.name, where, me.live ? null : `${me.host} isn't connected`].filter(Boolean).join(" · ");
}

/** The gateway's popup, over the agents: whoever manages it. */
function wholeGateway(tab: GatewayTab = "overview") {
  closeGatewayMe();
  showAgents();
  openGatewayPopup(tab);
}

function Body({ me, owner, api, reload, switchable }: { me: GatewayMe; owner: string; api: GatewayApi; reload: () => Promise<void>; switchable: boolean }) {
  const [problem, setProblem] = useState<string | null>(null);
  const act = async (f: () => Promise<unknown>) => {
    setProblem(null);
    try {
      await f();
    } catch (e) {
      setProblem(message(e));
    }
    await reload();
  };
  return (
    <div className="grid gap-5 p-4 sm:p-6 lg:grid-cols-[minmax(0,1fr)_minmax(0,380px)]">
      <div className="min-w-0 space-y-5">
        <Numbers me={me} />
        {problem && <Problem>{problem}</Problem>}
        <Accounts me={me} owner={owner} api={api} act={act} reload={reload} switchable={switchable} />
      </div>
      <div className="min-w-0 space-y-5">
        <Computers me={me} owner={owner} api={api} act={act} reload={reload} switchable={switchable} />
        <Used me={me} />
        <Limits me={me} />
      </div>
    </div>
  );
}

function Numbers({ me }: { me: GatewayMe }) {
  const u = me.usage;
  const change = u && u.last_week_requests ? Math.round(((u.requests - u.last_week_requests) / u.last_week_requests) * 100) : null;
  const away = me.live ? "" : `${me.host} isn't connected`;
  const paid = !u ? "" : u.requests && !u.api_key_cost_micros ? "you paid $0: subscriptions" : u.api_key_cost_micros ? `${usd(u.api_key_cost_micros)} of it on API keys` : "nothing yet";
  return (
    <dl className="flex flex-wrap gap-x-10 gap-y-4 lg:gap-x-14">
      <Big label="Your tokens this week" value={u ? compact(u.tokens) : "–"} line={u ? `${pct(u.tokens, u.everyone_tokens)} of everyone's` : away} />
      <Big label="Requests" value={u ? u.requests.toLocaleString("en-US") : "–"} line={u ? (change === null ? "none last week" : change === 0 ? "same as last week" : `${change > 0 ? "+" : ""}${change}% on last week`) : ""} />
      <Big label="Worth at list prices" value={u ? usd(u.cost_micros) : "–"} line={paid} />
    </dl>
  );
}

type Act = (f: () => Promise<unknown>) => Promise<void>;

/** The providers a Google account signs in to; the others are subscriptions of their own. */
const GOOGLE: readonly SubscriptionProvider[] = ["gemini-cli", "antigravity"];

const resting = (a: GatewayAccount) => (a.state === "cooling" && a.cooling_until && a.cooling_until > Date.now() ? Math.max(1, Math.ceil((a.cooling_until - Date.now()) / 60_000)) : null);
const dotOf = (a: GatewayAccount) => (a.state === "cooling" ? "bg-accent" : a.state === "failed" || a.state === "signed_out" ? "bg-danger" : a.state === "paused" ? "bg-faint" : "bg-ok");

function Accounts({ me, owner, api, act, reload, switchable }: { me: GatewayMe; owner: string; api: GatewayApi; act: Act; reload: () => Promise<void>; switchable: boolean }) {
  const [again, setAgain] = useState<{ provider: ModelProvider; open: boolean; n: number } | null>(null);
  const share = new Map((me.usage?.accounts ?? []).map((s) => [s.key, s.tokens]));
  const all = me.usage?.accounts_tokens ?? 0;
  const providers = MODEL_PROVIDERS.filter((p) => me.signins.includes(p.id));
  const signins = useMemo(() => gatewaySigninsAt(api, owner, me.seal_key, me.host), [api, owner, me.seal_key, me.host]);
  const remove = async (a: GatewayAccount) => {
    const name = `${signinName(a.provider)}${a.email ? ` (${a.email})` : ""}`;
    if (!(await confirmAction(`Remove ${name}? The gateway signs out of it; everyone stops using it.`, { action: "Remove", danger: true }))) return;
    await act(() => api.removeAccount(owner, a.id));
  };
  return (
    <section aria-label="Your accounts" className="rounded-xl border border-line-2 bg-panel inset-shadow-highlight">
      <div className="flex flex-wrap items-baseline gap-x-3 gap-y-0.5 px-4 pt-3.5 pb-1">
        <h3 className="text-[13px] font-semibold tracking-[-0.01em]">Your accounts</h3>
        <p className="text-[12px] text-subtle">you connected them and manage them; everyone on the gateway shares them</p>
      </div>
      {me.accounts.length ? (
        <ul className="divide-y divide-line px-4">
          {me.accounts.map((a) => {
            const used = share.get(a.id) ?? 0;
            const rest = resting(a);
            const failing = a.state === "failed" || a.state === "signed_out";
            const provider = MODEL_PROVIDERS.find((p) => p.id === a.provider);
            return (
              <li key={a.id} className="flex items-center gap-3 py-3">
                <span className="relative shrink-0">
                  <MarkChip provider={a.provider} />
                  <span aria-hidden className={cn("absolute -right-0.5 -bottom-0.5 size-2 rounded-full ring-2 ring-(--panel)", dotOf(a))} />
                </span>
                <div className="min-w-0 flex-1">
                  <p className="truncate text-[13px]">
                    {signinName(a.provider)}
                    {a.email && <span className="text-muted"> · {a.email}</span>}
                  </p>
                  <p className={cn("truncate text-[12px]", failing ? "text-danger" : "text-subtle")}>{failing ? (a.error ?? "Signed out: sign in again") : a.label ? `${a.label} subscription` : "Subscription"}</p>
                </div>
                <span className="w-32 shrink-0 text-right text-[12px] text-muted max-sm:hidden">{a.state === "paused" ? "paused" : rest ? `resting ${rest} min` : failing ? ACCOUNT_STATE[a.state] : `${pct(used, all)} of the week`}</span>
                <span className="w-20 shrink-0 sm:w-36">
                  <Bar share={all ? used / all : 0} className={rest ? "bg-accent/70" : a.state === "paused" ? "bg-faint" : "bg-muted"} />
                </span>
                <Menu
                  label={`${signinName(a.provider)} ${a.email ?? ""}`.trim()}
                  trigger={<MoreHorizontal className="size-3.5" />}
                  items={[
                    provider && me.signins.includes(a.provider) ? { label: "Sign in again", disabled: !me.live, onSelect: () => setAgain((x) => ({ provider, open: true, n: (x?.n ?? 0) + 1 })) } : null,
                    { label: a.state === "paused" ? "Resume" : "Pause", disabled: !me.live || a.state === "signed_out", onSelect: () => void act(() => api.pauseAccount(owner, a.id, a.state !== "paused")) },
                    { label: "Remove", danger: true, disabled: !me.live, onSelect: () => void remove(a) },
                  ]}
                />
              </li>
            );
          })}
        </ul>
      ) : (
        <p className="px-4 py-3 text-[12.5px] text-muted">You haven&apos;t connected an account. One you connect is yours to manage, and everyone on the gateway uses it.</p>
      )}
      {me.others.length > 0 && (
        <p className="flex items-center gap-2 border-t border-line px-4 py-2.5 text-[12px] text-subtle">
          <span aria-hidden className="inline-flex items-center gap-1.5">
            {[...new Set(me.others.map((o) => o.provider))].slice(0, 6).map((p) => (
              <AccountLogo key={p} provider={p} className="size-3.5" />
            ))}
          </span>
          And {me.others.length} {me.others.length === 1 ? "account" : "accounts"} others connected
        </p>
      )}
      <div className="border-t border-line px-4 pt-3 pb-4">
        <p className="pb-2 text-[12px] text-subtle">{me.accounts.length ? "Connect another" : "Connect one"}</p>
        {providers.length || (me.manages && switchable) ? (
          <ul aria-label="Providers" className="grid grid-cols-[repeat(auto-fill,minmax(168px,1fr))] gap-2">
            {providers.map((p) => (
              <li key={p.id} className="min-w-0">
                <ConnectTile provider={p} n={me.accounts.filter((a) => a.provider === p.id).length} disabled={!me.live} signins={signins} onClosed={() => void reload()} />
              </li>
            ))}
            {me.manages && switchable && (
              <li className="min-w-0">
                <button type="button" onClick={() => wholeGateway("accounts")} className={tileClass}>
                  <span aria-hidden className="grid size-8 shrink-0 place-items-center rounded-lg border border-line-2 bg-panel-2 text-fg inset-shadow-highlight">
                    <KeyRound className="size-4" strokeWidth={1.5} />
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className="block truncate text-[13px] font-[510] tracking-[-0.01em]">API key</span>
                    <span className="mt-0.5 block truncate text-[11.5px] text-subtle">Any provider</span>
                  </span>
                </button>
              </li>
            )}
          </ul>
        ) : (
          <p className="text-[12.5px] text-subtle">{me.host} runs a roll too old to sign in subscriptions.</p>
        )}
      </div>
      {again && (
        <Dialog open={again.open} onClose={() => setAgain({ ...again, open: false })} onExited={() => (setAgain(null), void reload())} title={`Sign in to ${again.provider.name} again`} lead="The same account, signed in afresh. It stays yours.">
          <SubscriptionSignIn key={again.n} signins={signins} provider={again.provider} onAgain={() => setAgain({ ...again, open: false })} who="Everyone on the gateway uses it again from their next request." />
        </Dialog>
      )}
    </section>
  );
}

/** A provider's tile: its mark, its name, and how many of yours it has; it opens its sign-in. */
function ConnectTile({ provider, n, disabled, signins, onClosed }: { provider: ModelProvider; n: number; disabled: boolean; signins: ReturnType<typeof gatewaySigninsAt>; onClosed: () => void }) {
  const [open, setOpen] = useState(false);
  const [round, setRound] = useState(0);
  return (
    <Popover
      open={open}
      onOpenChange={(o) => {
        setOpen(o);
        if (o) setRound((r) => r + 1);
        else onClosed();
      }}
    >
      <PopoverTrigger
        render={
          <button type="button" disabled={disabled} aria-label={`Connect ${provider.name}`} className={tileClass}>
            <MarkChip provider={provider.id} />
            <span className="min-w-0 flex-1">
              <span className="block truncate text-[13px] font-[510] tracking-[-0.01em]">{provider.name}</span>
              <span className={cn("mt-0.5 block truncate text-[11.5px]", n ? "text-ok" : "text-subtle")}>{n ? `${n} connected` : GOOGLE.includes(provider.id) ? "Google account" : "Subscription"}</span>
            </span>
          </button>
        }
      />
      <PopoverPopup side="bottom" align="start" sideOffset={8} aria-label={`Connect ${provider.name}`} className="w-[320px] flex-col p-1.5 text-[12.5px]">
        <div className="space-y-1.5">
          <div className="flex items-center gap-2 px-1.5 pt-1">
            <AccountLogo provider={provider.id} className="size-4 text-fg" />
            <p className="min-w-0 flex-1 truncate text-[13px] font-[590] tracking-[-0.01em]">{n ? `Add another ${provider.name} account` : `Connect ${provider.name}`}</p>
          </div>
          <SubscriptionSignIn key={round} signins={signins} provider={provider} onAgain={() => setRound((r) => r + 1)} who="It's yours to manage; everyone on the gateway uses it from their next request." />
        </div>
      </PopoverPopup>
    </Popover>
  );
}

function Computers({ me, owner, api, act, reload, switchable }: { me: GatewayMe; owner: string; api: GatewayApi; act: Act; reload: () => Promise<void>; switchable: boolean }) {
  const [making, setMaking] = useState<{ n: number; open: boolean }>({ n: 0, open: false });
  const [limits, setLimits] = useState<{ client: GatewayClient; open: boolean } | null>(null);
  const seen = new Map(me.keys_seen.map((s) => [s.client, s.at]));
  const revoke = async (c: GatewayClient) => {
    if (!(await confirmAction(`Revoke ${c.name}'s key? Its next request is refused; your other keys keep working.`, { action: "Revoke", keep: "Keep it" }))) return;
    await act(() => api.revokeKey(owner, c.id));
  };
  return (
    <Panel
      title="Your computers"
      action={
        <button type="button" disabled={!me.url || !me.live} title={!me.url ? "The gateway's public address is off" : !me.live ? `${me.host} makes keys: it isn't connected` : undefined} onClick={() => setMaking((m) => ({ n: m.n + 1, open: true }))} className={primaryBtn}>
          New key
        </button>
      }
    >
      {me.keys.length ? (
        <ul aria-label="Your keys" className="divide-y divide-line px-4">
          {me.keys.map((c) => {
            const last = seen.get(c.id);
            const line = [c.tools?.length ? c.tools.join(", ") : null, c.last4 ? `key …${c.last4}` : null, last ? ago(last) : "never used"].filter(Boolean).join(" · ");
            return (
              <li key={c.id} className="flex items-center gap-3 py-3">
                <span aria-hidden className="grid size-8 shrink-0 place-items-center rounded-lg border border-line-2 bg-panel-2 text-muted inset-shadow-highlight">
                  <KeyRound className="size-3.5" strokeWidth={1.5} />
                </span>
                <span className="min-w-0 flex-1">
                  <span className="block truncate text-[13px]">{c.name}</span>
                  <span className="block truncate text-[12px] text-subtle">{line}</span>
                </span>
                <Menu
                  label={`${c.name}'s key`}
                  trigger={<MoreHorizontal className="size-3.5" />}
                  items={[
                    { label: "Limits", onSelect: () => setLimits({ client: c, open: true }) },
                    { label: "Revoke", danger: true, onSelect: () => void revoke(c) },
                  ]}
                />
              </li>
            );
          })}
        </ul>
      ) : (
        <p className="px-4 py-2 text-[12.5px] text-muted">No keys yet. A key lets a computer of yours (Claude Code, Codex, opencode) reach the gateway&apos;s models.</p>
      )}
      <div className="flex min-w-0 items-center gap-2 border-t border-line px-4 py-3 text-[12px] text-subtle">
        {me.url ? (
          <>
            <span className="min-w-0 flex-1 truncate">
              <span className="font-mono text-muted">{me.url}</span> · <span className="font-mono text-fg">{connectCommand(me.url)}</span> sets one up
            </span>
            <CopyButton text={me.url} label="Copy the gateway URL" />
          </>
        ) : (
          <span>{switchable ? "The public address is off: turn it on in Whole gateway, Connect." : `The public address is off: ask an admin of ${me.owner} to turn it on.`}</span>
        )}
      </div>
      <NewKeyDialog key={making.n} open={making.open} onClose={() => (setMaking((m) => ({ ...m, open: false })), void reload())} url={me.url} make={(k) => api.newKey(owner, k)} />
      {limits && (
        <Dialog
          open={limits.open}
          onClose={() => setLimits({ ...limits, open: false })}
          onExited={() => setLimits(null)}
          title={limits.client.name}
          lead={`Key …${limits.client.last4 ?? ""} · what it may do`}
          footer={
            <>
              {switchable ? (
                <button type="button" onClick={() => wholeGateway("connect")} className={cn(textBtn, "mr-auto")}>
                  Change them in Whole gateway
                </button>
              ) : (
                <p className="mr-auto text-[12px] text-subtle">An admin of {me.owner} changes them.</p>
              )}
              <button type="button" onClick={() => setLimits({ ...limits, open: false })} className={primaryBtn}>
                Done
              </button>
            </>
          }
        >
          <Pills words={limitsWords(limits.client.limits).length ? limitsWords(limits.client.limits) : ["Every model", "No end date", "No daily cap"]} />
        </Dialog>
      )}
    </Panel>
  );
}

function Used({ me }: { me: GatewayMe }) {
  const models = me.usage?.models ?? [];
  const top = models[0]?.tokens ?? 0;
  return (
    <Panel title="What you used" action={<span className="text-[12px] text-subtle">this week</span>}>
      {models.length ? (
        <ul className="space-y-0.5 px-4 pt-1 pb-3">
          {models.map((m) => (
            <li key={m.key} className="flex items-center gap-3 py-1.5">
              <span aria-hidden className="grid size-6 shrink-0 place-items-center rounded-md border border-line-2 bg-panel-2 text-fg">
                {modelLogo(m.key) ? <ModelMark model={m.key} className="size-3.5" /> : <Sparkle className="size-3 text-subtle" strokeWidth={1.5} />}
              </span>
              <span className="min-w-0 flex-1 truncate text-[13px]">{m.key}</span>
              <span className="w-24 shrink-0">
                <Bar share={top ? m.tokens / top : 0} className="bg-accent" />
              </span>
              <span className="w-14 shrink-0 text-right font-mono text-[12.5px] tabular-nums">{compact(m.tokens)}</span>
            </li>
          ))}
        </ul>
      ) : (
        <p className="px-4 pt-1 pb-3.5 text-[12.5px] text-muted">{me.usage ? "Nothing through your keys this week." : me.live ? "Make a key and use it: what it asks for shows here." : `${me.host} isn't connected.`}</p>
      )}
    </Panel>
  );
}

function Limits({ me }: { me: GatewayMe }) {
  const words = me.manages
    ? ["Every model", "No daily cap", `${me.role === "owner" ? "Owner" : "Admin"}: unlimited`]
    : me.keys.length
      ? [...new Set(me.keys.flatMap((k) => keyWords(k.limits)))]
      : [];
  return (
    <Panel title="Your limits">
      <div className="px-4 pt-1 pb-3.5">
        {words.length ? <Pills words={words} /> : <p className="text-[12.5px] text-muted">Each key has its own: an admin of {me.owner} sets them.</p>}
        {!me.manages && words.length > 0 && <p className="mt-2 text-[12px] text-subtle">Set on your keys by an admin of {me.owner}.</p>}
      </div>
    </Panel>
  );
}

/** A key's limits in words, with what it has none of said too ("Every model", "No daily cap"). */
function keyWords(l: Parameters<typeof limitsWords>[0]): string[] {
  const words = limitsWords(l);
  return [l?.models?.length ? null : "Every model", ...words, l?.daily_tokens ? null : "No daily cap"].filter((x): x is string => !!x);
}

function Pills({ words }: { words: string[] }) {
  return (
    <p className="flex flex-wrap gap-2">
      {words.map((w) => (
        <span key={w} className="rounded-full border border-line-2 px-2.5 py-1 text-[12px]">
          {w}
        </span>
      ))}
    </p>
  );
}

