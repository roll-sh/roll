/**
 * The gateway popup's Connect (docs/code/gateway.md, "The public address"): one address for
 * everyone (`https://<owner>-<four letters>.gateway.<domain>`, the same wherever the gateway runs)
 * and a key per person or computer, each with limits of its own. A new key is made on the
 * gateway's computer and sealed to a one-time key of this browser (`oneTimeKey`): it's opened here,
 * shown once, and kept nowhere (the relay and the gateway keep its hash). Revoking a key refuses
 * its next request; no other key notices.
 */

import { MoreHorizontal } from "lucide-react";
import { useMemo, useState } from "react";
import { IDENTITY_COLORS, PUBLIC_KEY_CONTEXT, type GatewayClient, type GatewayKeyMade, type GatewayKeyNew, type IdentityColor, type KeyLimits } from "@/lib/agents-api";
import { oneTimeKey } from "@/lib/agents-seal";
import { compact } from "@/lib/agents-gateway";
import { copyPlain, copySecret } from "@/lib/clipboard";
import { confirmAction } from "@/components/confirm-dialog";
import { Monogram } from "../identity";
import { Menu } from "../menu";
import { ago } from "../shared";
import { cn, Segmented, Switch } from "../ui";
import { Dialog } from "../ui/dialog";
import { useAgents } from "../use-agents";
import type { GatewayView } from "./popup";
import { useUsage } from "./panes";
import { Labeled, message, primaryBtn, Problem, smallBtn, textBtn } from "./shared";

const DAY = 86_400_000;
/** Where `roll connect` asks for a gateway when it isn't told: roll's own. */
const DEFAULT_GATEWAY = "https://gateway.roll.sh";

/** `https://acme-x7k2.gateway.roll.sh` → `https://gateway.roll.sh`, the domain `roll connect` asks. */
export function gatewayDomain(url: string): string {
  try {
    const u = new URL(url);
    return `${u.protocol}//${u.host.split(".").slice(1).join(".")}`;
  } catch {
    return DEFAULT_GATEWAY;
  }
}

/** The command that sets up a computer. It asks for the key (never an argument: that would put
 *  the key in the shell's history and the process list). */
export function connectCommand(url: string): string {
  const domain = gatewayDomain(url);
  return ["roll connect", ...(domain === DEFAULT_GATEWAY ? [] : [`--gateway ${domain}`])].join(" ");
}

const day = (t: number) => new Date(t).toLocaleDateString("en-US", { month: "short", day: "numeric", timeZone: "UTC" });

/** What a key's limits say, in a few words ("Claude only", "until Jan 1", "200K a day"). */
export function limitsWords(l: KeyLimits | undefined, now = Date.now()): string[] {
  if (!l) return [];
  const models = l.models?.length ? (l.models.length === 1 && l.models[0] === "claude-*" ? "Claude only" : l.models.join(", ")) : null;
  const ends = l.expires_at ? (l.expires_at <= now ? "expired" : `until ${day(l.expires_at)}`) : null;
  const daily = l.daily_tokens ? `${compact(l.daily_tokens).replace(/K$/, "k")} a day${l.per_person ? " per person" : ""}` : null;
  return [models, ends, daily].filter((x): x is string => !!x);
}

function colourOf(key: string): IdentityColor {
  let h = 0;
  for (const c of key) h = (h * 31 + c.charCodeAt(0)) >>> 0;
  return IDENTITY_COLORS[h % IDENTITY_COLORS.length];
}

const initial = (name: string) => (name.match(/[A-Za-z0-9]/)?.[0] ?? "?").toUpperCase();

export function ConnectPane({ view }: { view: GatewayView }) {
  const { services, owner } = useAgents();
  const plan = view.plan!;
  const pub = plan.public;
  const keys = (view.info?.clients ?? []).filter((c) => c.public).sort((a, b) => a.created_at - b.created_at);
  const to = useMemo(() => Math.ceil(Date.now() / DAY) * DAY, []);
  const week = useUsage(view, to - 7 * DAY, to, "client", "day");
  const used = useMemo(() => {
    const m = new Map<string, number>();
    for (const r of week.report?.rows ?? []) m.set(r.key, (m.get(r.key) ?? 0) + r.input_tokens + r.output_tokens + r.cache_read_tokens + r.cache_write_tokens);
    return m;
  }, [week.report]);
  const seen = new Map((view.status?.clients_seen ?? []).map((s) => [s.client, s.at]));
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const [making, setMaking] = useState<{ n: number; open: boolean }>({ n: 0, open: false });
  const [limits, setLimits] = useState<GatewayClient | null>(null);
  const [limitsOpen, setLimitsOpen] = useState(false);
  const url = pub?.url;

  const setPublic = async (on: boolean) => {
    if (!services?.gateway) return;
    setBusy(true);
    setProblem(null);
    try {
      view.setPlan(await services.gateway.setPublic(owner, on));
    } catch (e) {
      setProblem(message(e));
    } finally {
      setBusy(false);
    }
  };
  const revoke = async (c: GatewayClient) => {
    if (!services?.gateway) return;
    if (!(await confirmAction(`Revoke ${c.name}'s key? Its next request is refused; every other key keeps working.`, { action: "Revoke", keep: "Keep it" }))) return;
    setProblem(null);
    try {
      await services.gateway.revokeKey(owner, c.id);
    } catch (e) {
      setProblem(message(e));
    }
  };
  const copySetup = async (c: GatewayClient) => {
    if (!url) return;
    try {
      await copyPlain(connectCommand(url));
      setNote(`Copied. On ${c.name}, run it and paste the key when it asks.`);
    } catch (e) {
      setProblem(message(e));
    }
  };
  const openLimits = (c: GatewayClient) => {
    setLimits(c);
    setLimitsOpen(true);
  };

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-start gap-x-6 gap-y-3">
        <div className="min-w-0 flex-1">
          <h3 className="text-[15px] font-semibold tracking-[-0.02em]">Use it from any computer</h3>
          <p className="mt-1 text-[12.5px] text-muted">One address for everyone; each person or computer gets its own key. Revoke a key and only it stops.</p>
        </div>
        <div className="flex shrink-0 items-center gap-4">
          <label className="flex items-center gap-2.5 text-[12.5px] text-muted">
            Public
            <Switch checked={!!pub?.on} disabled={busy || !services?.gateway} onCheckedChange={(on) => void setPublic(on)} aria-label="Its public address answers" />
          </label>
          <button type="button" disabled={!view.live || !services?.gateway} onClick={() => setMaking((m) => ({ n: m.n + 1, open: true }))} className={primaryBtn} title={view.live ? undefined : `${view.hostName} makes keys: it isn't connected`}>
            New key
          </button>
        </div>
      </div>
      {problem && <Problem>{problem}</Problem>}
      <div className="flex items-center gap-4 rounded-xl border border-line-2 bg-panel px-4 py-3 inset-shadow-highlight">
        <span className="shrink-0 font-mono text-[12px] text-subtle">Gateway URL</span>
        {url ? (
          <>
            <span className={cn("min-w-0 flex-1 truncate font-mono text-[13px]", !pub?.on && "text-subtle line-through decoration-subtle/60")}>{url}</span>
            <CopyButton text={url} />
          </>
        ) : (
          <span className="min-w-0 flex-1 text-[12.5px] text-subtle">Turn Public on for its address.</span>
        )}
      </div>
      {pub && !pub.on && <p className="text-[12px] text-subtle">Off: every request to it is refused at once. Its keys are kept for when it's on again.</p>}
      {keys.length ? (
        <ul aria-label="Keys" className="divide-y divide-line rounded-xl border border-line-2 bg-panel px-2 inset-shadow-highlight">
          {keys.map((c) => {
            const tokens = used.get(c.id) ?? 0;
            const last = seen.get(c.id);
            const line = [c.tools?.length ? c.tools.join(", ") : null, c.last4 ? `key …${c.last4}` : null, ...limitsWords(c.limits)].filter(Boolean).join(" · ");
            return (
              <li key={c.id} className="flex items-center gap-1">
                <button type="button" onClick={() => openLimits(c)} aria-label={`${c.name}: usage and limits`} className="flex min-w-0 flex-1 items-center gap-3 rounded-lg px-2 py-3 text-left transition-colors hover:bg-fg/[0.03]">
                  <Monogram text={initial(c.name)} color={colourOf(c.id)} className="size-7" />
                  <span className="min-w-0 flex-1">
                    <span className="block truncate text-[13px]">{c.name}</span>
                    <span className="block truncate text-[12px] text-subtle">{line}</span>
                  </span>
                  <span className="w-24 shrink-0 text-right font-mono text-[12.5px] text-muted tabular-nums max-sm:hidden">{tokens ? `${compact(tokens).replace(/K$/, "k")} tokens` : "–"}</span>
                  <span className="w-20 shrink-0 text-right text-[12px] text-subtle">{last ? ago(last) : "never"}</span>
                </button>
                <Menu
                  label={`${c.name}'s key`}
                  trigger={<MoreHorizontal className="size-3.5" />}
                  items={[
                    { label: "Copy setup", onSelect: () => void copySetup(c), disabled: !url },
                    { label: "Limits", onSelect: () => openLimits(c) },
                    { label: "Revoke", danger: true, onSelect: () => void revoke(c) },
                  ]}
                />
              </li>
            );
          })}
        </ul>
      ) : (
        <p className="rounded-xl border border-dashed border-line-2 px-4 py-6 text-center text-[12.5px] text-muted">No keys yet. Make one for each person or computer that uses it.</p>
      )}
      <p className="text-[12px] text-subtle">{note ?? "Tokens are this week's. Click a row for its usage and limits."}</p>
      <NewKeyDialog key={making.n} open={making.open} onClose={() => setMaking((m) => ({ ...m, open: false }))} url={url} make={(k) => services!.gateway!.newKey(owner, k)} />
      {limits && <LimitsDialog key={limits.id} open={limitsOpen} client={limits} view={view} tokens={used.get(limits.id) ?? 0} last={seen.get(limits.id)} onClose={() => setLimitsOpen(false)} onExited={() => setLimits(null)} />}
    </div>
  );
}

export function CopyButton({ text, secret = false, label = "Copy" }: { text: string; secret?: boolean; label?: string }) {
  const [done, setDone] = useState(false);
  return (
    <button
      type="button"
      onClick={() =>
        void (secret ? copySecret(text) : copyPlain(text)).then(
          () => {
            setDone(true);
            setTimeout(() => setDone(false), 1500);
          },
          () => {},
        )
      }
      className={smallBtn}
      aria-label={label}
    >
      {done ? "Copied" : "Copy"}
    </button>
  );
}

/** A value in a box with Copy (`shown`: what the box shows, when it isn't the whole of it). */
function CopyBox({ label, value, shown, secret, prompt }: { label: string; value: string; shown?: string; secret?: boolean; prompt?: boolean }) {
  return (
    <Labeled label={label}>
      <div className="flex items-center gap-3 rounded-xl border border-line-2 bg-canvas py-2.5 pr-2.5 pl-4">
        <span className="min-w-0 flex-1 font-mono text-[12.5px] break-all">
          {prompt && <span className="mr-2 text-subtle select-none">$</span>}
          {shown ?? value}
        </span>
        <CopyButton text={value} secret={secret} label={`Copy ${label.split(" ·")[0].toLowerCase()}`} />
      </div>
    </Labeled>
  );
}

/** Make a key: a name, then the key once, its URL and the command that sets a computer up. `make`: the relay's `POST …/gateway/keys`. */
export function NewKeyDialog({ open, onClose, url, make }: { open: boolean; onClose: () => void; url: string | undefined; make: (key: GatewayKeyNew) => Promise<GatewayKeyMade> }) {
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const [made, setMade] = useState<{ name: string; key: string; url: string; limits?: KeyLimits } | null>(null);
  const create = async () => {
    const n = name.trim();
    if (!n) return;
    setBusy(true);
    setProblem(null);
    try {
      // A key pair for this one answer: the key comes sealed to it and is opened only here.
      const one = await oneTimeKey();
      const answer = await make({ name: n, seal_key: one.public });
      setMade({ name: answer.client.name, key: await one.open(PUBLIC_KEY_CONTEXT, answer.sealed), url: answer.url || url || "", limits: answer.client.limits });
    } catch (e) {
      setProblem(message(e));
    } finally {
      setBusy(false);
    }
  };
  if (made) {
    const words = limitsWords(made.limits);
    return (
      <Dialog
        open={open}
        onClose={onClose}
        onExited={() => setMade(null)}
        title={`${made.name} is ready`}
        lead="Its own key, for this computer only. Everyone uses the same URL."
        className="w-[min(560px,100%)]"
        footer={
          <>
            <p className="mr-auto flex min-w-0 flex-wrap items-center gap-2 text-[12px] text-subtle">
              {(words.length ? words : ["Every model", "No end date"]).map((w) => (
                <span key={w} className="rounded-full border border-line-2 px-2.5 py-1 text-[12px] text-fg">
                  {w}
                </span>
              ))}
              <span>· change in ⋯</span>
            </p>
            <button type="button" onClick={onClose} className={primaryBtn}>
              Done
            </button>
          </>
        }
      >
        <div className="space-y-4">
          <CopyBox label="Gateway URL" value={made.url} />
          <CopyBox label="Key · shown once" value={made.key} secret />
          <div className="space-y-1.5">
            <CopyBox label="Or set up everything on that computer" value={connectCommand(made.url)} prompt />
            <p className="text-[12px] text-subtle">It asks for the key: paste the one above. It's never on the command line or in the shell's history.</p>
          </div>
        </div>
      </Dialog>
    );
  }
  return (
    <Dialog
      open={open}
      onClose={onClose}
      busy={busy}
      title="New key"
      lead="For one person or computer. Everyone uses the same URL; revoke a key and only it stops."
      footer={
        <>
          <button type="button" onClick={onClose} className={textBtn}>
            Cancel
          </button>
          <button type="button" disabled={busy || !name.trim()} onClick={() => void create()} className={primaryBtn}>
            {busy ? "Making it…" : "Make the key"}
          </button>
        </>
      }
    >
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void create();
        }}
        className="space-y-2"
      >
        <Labeled label="Who or what it's for">
          <input
            autoFocus
            value={name}
            maxLength={64}
            onChange={(e) => setName(e.target.value)}
            placeholder="Lin's laptop"
            aria-label="Who or what it's for"
            className="h-9 w-full rounded-lg border border-line-2 bg-canvas px-3 text-[13px] outline-none placeholder:text-subtle focus:border-accent/60"
          />
        </Labeled>
        {problem && <Problem>{problem}</Problem>}
      </form>
    </Dialog>
  );
}

type ModelChoice = "all" | "claude" | "pick";

const box = "h-9 rounded-lg border border-line-2 bg-canvas px-3 text-[13px] outline-none placeholder:text-subtle focus:border-accent/60";
const field = cn(box, "w-full");

/** The fields that say what a key may do (models, an end date, tokens a day), and what they say
 *  as limits, or why they can't. A per-person budget stays one. */
function useLimitFields(l: KeyLimits) {
  const [models, setModels] = useState<ModelChoice>(!l.models?.length ? "all" : l.models.length === 1 && l.models[0] === "claude-*" ? "claude" : "pick");
  const [patterns, setPatterns] = useState((l.models ?? []).join(", "));
  const [ends, setEnds] = useState(l.expires_at ? new Date(l.expires_at).toISOString().slice(0, 10) : "");
  const [daily, setDaily] = useState(l.daily_tokens ? String(l.daily_tokens) : "");
  const read = (): KeyLimits | string => {
    const picked = patterns.split(/[\s,]+/).filter(Boolean);
    if (models === "pick" && !picked.length) return "Name a model or a pattern (claude-sonnet-*), or pick Every model.";
    const n = daily.trim() ? Number(daily.replace(/[_,\s]/g, "")) : 0;
    if (daily.trim() && (!Number.isInteger(n) || n <= 0)) return "Tokens a day is a whole number, or empty for no limit.";
    return {
      ...(models === "claude" ? { models: ["claude-*"] } : models === "pick" ? { models: picked } : {}),
      ...(ends ? { expires_at: Date.parse(`${ends}T00:00:00Z`) } : {}),
      ...(n ? { daily_tokens: n, ...(l.per_person ? { per_person: true } : {}) } : {}),
    };
  };
  const fields = (
    <>
      <Labeled label="Models">
        <Segmented
          label="Models"
          value={models}
          onChange={setModels}
          options={[
            { value: "all", label: "Every model" },
            { value: "claude", label: "Claude only" },
            { value: "pick", label: "Pick" },
          ]}
        />
        {models === "pick" && <input value={patterns} onChange={(e) => setPatterns(e.target.value)} placeholder="claude-sonnet-*, gpt-5.5" aria-label="Models it may use" className={cn(field, "font-mono text-[12.5px]")} />}
      </Labeled>
      <Labeled label="Ends" hint="It stops working at the start of that day (UTC).">
        <div className="flex items-center gap-2">
          <input type="date" value={ends} onChange={(e) => setEnds(e.target.value)} aria-label="Ends on" className={cn(box, "w-44")} />
          {ends && (
            <button type="button" onClick={() => setEnds("")} className={textBtn}>
              No end date
            </button>
          )}
        </div>
      </Labeled>
      <Labeled label="Tokens a day" hint={l.per_person ? "In, out and cache, counted by the UTC day across every key of its person. Empty: no limit." : "In, out and cache, counted by the UTC day. Empty: no limit."}>
        <input inputMode="numeric" value={daily} onChange={(e) => setDaily(e.target.value)} placeholder="No limit" aria-label="Tokens a day" className={cn(box, "w-44 font-mono")} />
      </Labeled>
    </>
  );
  return { fields, read };
}

/** A key's usage this week and its limits: models, an end date, tokens a day. */
function LimitsDialog({ open, client, view, tokens, last, onClose, onExited }: { open: boolean; client: GatewayClient; view: GatewayView; tokens: number; last?: number; onClose: () => void; onExited: () => void }) {
  const [name, setName] = useState(client.name);
  const limits = useLimitFields(client.limits ?? {});
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const save = async () => {
    if (!view.gw) return;
    const next = limits.read();
    if (typeof next === "string") return setProblem(next);
    setBusy(true);
    setProblem(null);
    try {
      await view.gw.limits(client.id, next, name.trim() && name.trim() !== client.name ? name.trim() : undefined);
      onClose();
    } catch (e) {
      setProblem(message(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Dialog
      open={open}
      onClose={onClose}
      onExited={onExited}
      busy={busy}
      title={client.name}
      lead={`This week: ${tokens ? `${compact(tokens)} tokens` : "no requests"} · last used ${last ? ago(last) : "never"}${client.last4 ? ` · key …${client.last4}` : ""}`}
      footer={
        <>
          <button type="button" onClick={onClose} className={textBtn}>
            Cancel
          </button>
          <button type="button" disabled={busy || !view.live} onClick={() => void save()} className={primaryBtn}>
            {busy ? "Saving…" : "Save"}
          </button>
        </>
      }
    >
      <div className="space-y-4">
        <Labeled label="Name">
          <input value={name} maxLength={64} onChange={(e) => setName(e.target.value)} aria-label="Name" className={field} />
        </Labeled>
        {limits.fields}
        {problem && <Problem>{problem}</Problem>}
      </div>
    </Dialog>
  );
}

/** Members' limits (docs/code/gateway.md, "Members' limits"): what every key of someone who
 *  doesn't manage the gateway may do. Members never set their own; a change reaches their keys on
 *  the gateway's computer, and a daily budget is each person's, across all their keys. */
export function MemberLimits({ view }: { view: GatewayView }) {
  const { services, owner } = useAgents();
  const [editing, setEditing] = useState({ n: 0, open: false });
  const plan = view.plan;
  if (!plan) return null;
  const words = limitsWords(plan.member_limits);
  return (
    <div className="flex items-center gap-3 px-3.5 py-3">
      <span className="min-w-0 flex-1">
        <span className="block text-[13px]">Members&apos; keys</span>
        <span className="block truncate text-[12px] text-subtle">{words.length ? `${words.join(" · ")}${plan.member_limits?.daily_tokens ? " per person" : ""}` : "No limits: every model, no daily cap"}</span>
      </span>
      <button type="button" disabled={!services?.gateway} onClick={() => setEditing((e) => ({ n: e.n + 1, open: true }))} className={smallBtn}>
        Limits
      </button>
      <MemberLimitsDialog
        key={editing.n}
        open={editing.open}
        limits={plan.member_limits ?? {}}
        onClose={() => setEditing((e) => ({ ...e, open: false }))}
        save={async (member_limits) => services?.gateway && view.setPlan(await services.gateway.save(owner, { ...plan, member_limits }))}
      />
    </div>
  );
}

function MemberLimitsDialog({ open, limits, onClose, save }: { open: boolean; limits: KeyLimits; onClose: () => void; save: (l: KeyLimits) => Promise<unknown> }) {
  const fields = useLimitFields({ ...limits, per_person: true });
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const submit = async () => {
    const next = fields.read();
    if (typeof next === "string") return setProblem(next);
    setBusy(true);
    setProblem(null);
    try {
      // The relay makes a budget each person's on their keys.
      await save({ ...next, per_person: undefined });
      onClose();
    } catch (e) {
      setProblem(message(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Dialog
      open={open}
      onClose={onClose}
      busy={busy}
      title="Members' keys"
      lead="What every key of someone who doesn't manage the gateway may do. Members can't change it."
      footer={
        <>
          <button type="button" onClick={onClose} className={textBtn}>
            Cancel
          </button>
          <button type="button" disabled={busy} onClick={() => void submit()} className={primaryBtn}>
            {busy ? "Saving…" : "Save"}
          </button>
        </>
      }
    >
      <div className="space-y-4">
        {fields.fields}
        {problem && <Problem>{problem}</Problem>}
      </div>
    </Dialog>
  );
}
