import { useNavigate } from "@tanstack/react-router";
import { OctagonX, Users } from "lucide-react";
import { useEffect, useMemo, useState, type ReactNode } from "react";
import { AppShell } from "@/components/app-shell";
import { OrgModelAccess, useSharing } from "@/components/agents/gateway/sharing";
import { Segmented } from "@/components/agents/ui/toggle-group";
import { Select } from "@/components/agents/ui/select";
import { Link } from "@/components/link";
import { Switch } from "@/components/ui";
import { agentsApi } from "@/lib/agents-api";
import { viewerBots, type BotOptions, type MemberSetup, type OwnerBotSettings, type Pool, type Seat } from "@/lib/bots-api";
import { effectiveDefault, gatewayOf, type BotForCredential } from "@/lib/bot-credential";
import { providerName } from "@/lib/bot-state";
import { useOrgs } from "@/lib/org-scope";
import { ago } from "@/lib/time";
import { ChoiceList, Failed, field, FirstRun, H1, LEAD, NoBotsHere, Rows, SavedNote, Section, sheet, solid, Tabs, Tag, useLoad, useWho, type ChoiceOption } from "./app-ui";
import { errorText } from "@/lib/error-text";
import { AuditLog, Group } from "./bot-settings";
import { BotsCrumb } from "./expanded";
import { useNow } from "./clock";
import { defaultText, EndpointSelect, MEANS, NO_GATEWAY, Preview } from "./credential-picker";
import { readOwnerContext } from "./owner-context";
import { CreatePool, PoolView } from "./pool";
import { POOL_TERMS } from "./pool-rent";

import type { OwnerTab } from "@/lib/bots-tabs";

const settingsHref = (owner: string, tab?: OwnerTab) => `/dashboard/bots/settings?owner=${encodeURIComponent(owner)}${tab && tab !== "pay" ? `&tab=${tab}` : ""}`;

/** A turn of an org's bot left on "Inherit": what the owner's choices come to, decided the way a turn is. */
const INHERITING: BotForCredential = { handle: "bot", state: "active", personal: false, owner_user: null, credential: "inherit", endpoint_id: null, teammates: "ask_owner", provider: "claude", estop: false };

/**
 * Bots' settings for one owner (docs/code/bots.md §3.1, §3.3, §6): how its bots pay (the default,
 * what unattended work runs on, what an asker with no plan is offered, members' own bots, a
 * second person, the emergency stop), its pool, the member's own part ("You"),
 * seat usage and the owner's audit log. Admins change them; everyone else reads them.
 */
export function OwnerSettings({ owner: asked, tab }: { owner: string | undefined; tab: OwnerTab }) {
  const who = useWho();
  const navigate = useNavigate();
  const { orgs, status: orgStatus } = useOrgs();
  const owners = useMemo(() => [...(who.handle ? [{ name: who.handle, label: `@${who.handle}`, org: false, admin: true }] : []), ...orgs.map((o) => ({ name: o.name, label: o.display_name || o.name, org: true, admin: o.role === "admin" || o.role === "owner" }))], [who.handle, orgs]);
  const owner = asked ?? owners.find((o) => o.org)?.name ?? who.handle ?? "";
  const me = owners.find((o) => o.name.toLowerCase() === owner.toLowerCase());
  const org = me ? me.org : owner !== who.handle;
  const [version, setVersion] = useState(0);
  const ctx = useLoad(who.status === "in" && owner && orgStatus !== "loading" ? () => readOwnerContext(owner, org, version > 0) : null, [owner, org, who.status, orgStatus, version]);
  const admin = ctx.data?.options?.manage ?? me?.admin ?? false;
  const tabs: { id: OwnerTab; label: string }[] = [
    { id: "pay", label: "Paying" },
    ...(org ? [{ id: "pool" as const, label: "Pool" }, { id: "you" as const, label: "You" }] : []),
    ...(org && admin ? [{ id: "seats" as const, label: "Seats" }] : []),
    ...(admin ? [{ id: "audit" as const, label: "Activity" }] : []),
  ];
  const current = tabs.some((t) => t.id === tab) ? tab : "pay";
  const refresh = () => setVersion((v) => v + 1);

  // Nobody signs in again where the admin has model access of their own: it's offered before anything else.
  const { sharing, reload: readSharing } = useSharing(agentsApi.gateway, owner, org && admin && !!ctx.data);

  const crumb = <BotsCrumb parts={["Settings"]} />;
  if (who.status === "out")
    return (
      <AppShell crumb={crumb}>
        <div className={`${sheet} mx-auto max-w-3xl px-6 py-8 text-[13px] text-muted`}>Sign in to see bots&apos; settings.</div>
      </AppShell>
    );
  return (
    <AppShell crumb={crumb}>
      <div className="mx-auto max-w-3xl space-y-6">
        <header className="flex flex-wrap items-end justify-between gap-4">
          <div className="min-w-0">
            <h1 className={H1}>Bots</h1>
            <p className={`${LEAD} mt-1.5 max-w-[60ch]`}>{org ? `What ${me?.label ?? owner}'s bots run on, and who pays.` : "What your own bots run on."}</p>
          </div>
          {owners.length > 1 && (
            <Select
              label="Whose settings"
              value={me?.name ?? owner}
              onChange={(o) => void navigate({ href: settingsHref(o, current === "audit" ? "audit" : "pay") })}
              options={owners.map((o) => ({ value: o.name, label: o.label, hint: o.org ? (o.admin ? "An org · you're an admin" : "An org") : "Yours" }))}
              className="w-56"
            />
          )}
        </header>
        <Tabs tabs={tabs} current={current} href={(t) => settingsHref(owner, t)} label="Settings" />
        <div key={`${owner}:${current}`} className="bot-arrive">
          {org && admin && (current === "pay" || current === "you") && <OrgModelAccess gw={agentsApi.gateway} owner={owner} sharing={sharing} onChanged={() => (refresh(), readSharing())} className="mb-6" />}
          {who.status === "loading" || ctx.status === "loading" ? (
            <Rows n={5} />
          ) : ctx.status === "absent" ? (
            <NoBotsHere />
          ) : ctx.status === "error" ? (
            <Failed what="the settings" error={ctx.error} onRetry={refresh} />
          ) : !ctx.data ? (
            <NoBotsHere />
          ) : current === "pay" ? (
            <HowBotsPay owner={owner} org={org} admin={admin} settings={ctx.data.settings} pool={ctx.data.pool} options={ctx.data.options} onSaved={refresh} />
          ) : current === "pool" ? (
            <PoolTab owner={owner} label={me?.label ?? owner} admin={admin} pool={ctx.data.pool} options={ctx.data.options} viewer={who.handle} onChanged={refresh} />
          ) : current === "you" ? (
            <YouTab owner={owner} viewer={who.handle} label={me?.label ?? owner} pool={ctx.data.pool} options={ctx.data.options} />
          ) : current === "seats" ? (
            <Seats owner={owner} />
          ) : (
            <AuditLog owner={owner} read={(before) => viewerBots.ownerAudit(owner, before)} />
          )}
        </div>
      </div>
    </AppShell>
  );
}

// ── How bots pay ──

type PayFields = Pick<OwnerBotSettings, "default_credential" | "default_endpoint" | "unattended" | "unattended_endpoint" | "asker_fallback" | "personal_bots" | "personal_work" | "second_person" | "digest_hour" | "tz" | "agents_per_turn">;
const PAY_KEYS: (keyof PayFields)[] = ["default_credential", "default_endpoint", "unattended", "unattended_endpoint", "asker_fallback", "personal_bots", "personal_work", "second_person", "digest_hour", "tz", "agents_per_turn"];

export function HowBotsPay({ owner, org, admin, settings, pool, options, onSaved }: { owner: string; org: boolean; admin: boolean; settings: OwnerBotSettings; pool: Pool | null; options: BotOptions | null; onSaved: () => void }) {
  const pick = (s: OwnerBotSettings) => Object.fromEntries(PAY_KEYS.map((k) => [k, s[k]])) as PayFields;
  const [saved, setSaved] = useState(settings);
  const [v, setV] = useState<PayFields>(() => pick(settings));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [savedAt, setSavedAt] = useState<number | null>(null);
  const now = useNow(false, Math.floor(Date.now() / 1000));
  const dirty = PAY_KEYS.some((k) => v[k] !== saved[k]);
  const draft: OwnerBotSettings = { ...saved, ...v };
  const gateway = gatewayOf(saved);
  const auto = effectiveDefault({ org, settings: { ...draft, default_credential: "auto" }, pool, gateway });
  const autoText = defaultText(auto, org, null);
  const set = (p: Partial<PayFields>) => setV((x) => ({ ...x, ...p }));

  const noGateway = admin ? NO_GATEWAY : "No model gateway runs here yet. An admin can set it up in Agents.";
  const defaults: ChoiceOption<OwnerBotSettings["default_credential"]>[] = [
    {
      value: "auto",
      label: `Auto: ${autoText}`,
      badge: <Tag>Recommended</Tag>,
      means: org ? "The pool when the org has one, else the model gateway when there is one, else each asker's own plan." : "The model gateway when you have one, else your own plan.",
    },
    ...(org ? [{ value: "pool" as const, label: "The org's pool", means: MEANS.pool, disabled: !pool, why: `This org has no pool yet. ${admin ? "Make one" : "An admin can make one"} in Pool.` }] : []),
    { value: "gateway" as const, label: "Model gateway", means: MEANS.gateway, disabled: gateway === false, why: noGateway },
    ...(org ? [{ value: "asker_plan" as const, label: "Each asker's plan", means: MEANS.asker_plan }] : [{ value: "owner_plan" as const, label: "Your plan", means: MEANS.owner_plan(null) }]),
    {
      value: "endpoint",
      label: "A key or endpoint",
      means: MEANS.endpoint,
      more: (
        <span className="block space-y-2">
          <EndpointSelect value={v.default_endpoint} onChange={(id) => set({ default_endpoint: id })} options={options} />
          <span className="block text-[12px] leading-snug text-subtle">{MEANS.credits}</span>
        </span>
      ),
    },
  ];

  const unattended: ChoiceOption<OwnerBotSettings["unattended"]>[] = [
    {
      value: "auto",
      label: "Automatic",
      badge: <Tag>Recommended</Tag>,
      means: org ? "The pool when the org has one, else the model gateway, else the default key, else it waits until someone asks." : "The model gateway when you have one, else the default key, else it waits until you ask.",
    },
    ...(org ? [{ value: "pool" as const, label: "The org's pool", means: "Runs on the pool. When every account is limited, the pool's own rule decides.", disabled: !pool, why: `This org has no pool yet.${admin ? "" : " An admin can make one in Pool."}` }] : []),
    { value: "gateway" as const, label: "Model gateway", means: MEANS.gateway, disabled: gateway === false, why: noGateway },
    { value: "endpoint", label: "A key or endpoint", means: "Every unattended turn costs money on the key.", more: <EndpointSelect value={v.unattended_endpoint} onChange={(id) => set({ unattended_endpoint: id })} options={options} /> },
  ];
  // A key's setting outlives the key: known only once the keys were read.
  const gone = (id: string | null) => Boolean(id && options && !options.endpoints.some((e) => e.id === id));
  const keyed = (id: string | null) => {
    const name = options?.endpoints.find((e) => e.id === id)?.name;
    return name ? `Key '${name}'` : gone(id) ? "A key that was deleted" : "A key";
  };
  const onKey = (id: string | null, means: string) => (gone(id) ? "An admin can pick another." : means);
  const offered = v.asker_fallback ? `Offered ${keyed(v.asker_fallback).replace(/^\w/, (c) => c.toLowerCase())}` : "Offered nothing";
  /** For whoever may read these and not change them: what counts, in words, with nothing to press. */
  const stands: [name: string, value: ReactNode, means: ReactNode][] = [
    v.default_credential === "endpoint" ? ["What bots run on", keyed(v.default_endpoint), onKey(v.default_endpoint, "When someone asks a bot that's left on Inherit. Every turn costs money on the key.")] : ["What bots run on", choiceLabel(defaults, v.default_credential) || "The org's own plan", choiceMeans(defaults, v.default_credential)],
    v.unattended === "endpoint" ? ["When no one asked", keyed(v.unattended_endpoint), onKey(v.unattended_endpoint, "Every unattended turn costs money on the key.")] : ["When no one asked", choiceLabel(unattended, v.unattended), choiceMeans(unattended, v.unattended)],
    ...(org
      ? ([
          ["Someone with no plan", offered, NO_PLAN],
          ...RULES.map(([key, name, means]) => [name, v[key] ? "Yes" : "No", means]),
        ] as [string, string, string][])
      : []),
    [AT_ONCE, v.agents_per_turn || "None", "They run on its own computer, with its own plan or key."],
  ];
  const [open, setOpen] = useState<string | null>(null);
  const fold = (id: string, title: string, value: ReactNode, children: ReactNode) => (
    <Group id={id} title={title} value={value} open={open === id} onToggle={() => setOpen((o) => (o === id ? null : id))} wide>
      {children}
    </Group>
  );
  const comes = fold("preview", "What it comes to", "Each case, and which setting decides it", <Preview bot={{ ...INHERITING, personal: false }} ctx={{ org, settings: draft, pool, options, home: null, settingsHref: settingsHref(owner) }} />);

  return (
    <form
      className="space-y-8"
      onSubmit={async (e) => {
        e.preventDefault();
        setBusy(true);
        setError(null);
        try {
          const s = await viewerBots.saveSettings(owner, v);
          setSaved(s);
          setV(pick(s));
          setSavedAt(Date.now());
          onSaved();
        } catch (err) {
          setError(errorText(err) === "no_pool" ? "This org has no pool. Make one first, or pick something else." : errorText(err));
        } finally {
          setBusy(false);
        }
      }}
    >
      {org && !pool && !gateway && !options?.endpoints.length && (
        <FirstRun
          face={{ owner, handle: "pay", avatar: { kind: "generated", seed: `${owner}-pay` } }}
          size={64}
          title="Nothing pays for this org's bots yet"
          action={
            admin ? (
              <Link href={settingsHref(owner, "pool")} className={solid}>
                Make a pool
              </Link>
            ) : (
              <Link href={settingsHref(owner, "you")} className={solid}>
                Set up your plan
              </Link>
            )
          }
        >
          {admin
            ? "Until the org has a pool of its members' plans or a key, a bot runs only for people who set up their own plan for bots. A pool is the quickest way to start."
            : "Until an admin makes a pool or adds a key, a bot runs only for people who set up their own plan for bots, so it can run for you once you have."}
        </FirstRun>
      )}
      {!admin && <p className="rounded-lg border border-line bg-fg/[0.02] px-3.5 py-2.5 text-[12.5px] text-muted">Only {org ? "the org's admins" : "you"} can change these.</p>}
      {admin ? (
        <>
          <Section title="What bots run on" lead="When someone asks a bot that's left on Inherit.">
            <ChoiceList name="default-credential" label="What bots run on by default" value={v.default_credential} onChange={(d) => set({ default_credential: d, default_endpoint: d === "endpoint" ? (v.default_endpoint ?? options?.endpoints[0]?.id ?? null) : v.default_endpoint })} options={defaults} />
          </Section>
          <div className="divide-y divide-line border-y border-line">
            {fold(
              "unattended",
              "When no one asked",
              choiceLabel(unattended, v.unattended),
              <>
                <p className="mb-3 text-[12.5px] text-muted">Schedules, failed checks, a lead planning. These never use a person&apos;s plan.</p>
                <ChoiceList name="unattended" label="What unattended work runs on" value={v.unattended} onChange={(u) => set({ unattended: u, unattended_endpoint: u === "endpoint" ? (v.unattended_endpoint ?? v.default_endpoint ?? options?.endpoints[0]?.id ?? null) : v.unattended_endpoint })} options={unattended} />
              </>,
            )}
            {org &&
              fold(
                "fallback",
                "Someone with no plan",
                offered,
                <div className="space-y-2">
                  <p className="text-[12.5px] text-muted">{NO_PLAN}</p>
                  <Select
                    label="A key offered to them"
                    value={v.asker_fallback ?? ""}
                    onChange={(id) => set({ asker_fallback: id || null })}
                    options={[{ value: "", label: "Offer nothing", hint: "They set up their plan in You first" }, ...(options?.endpoints ?? []).map((e) => ({ value: e.id, label: `Offer key '${e.name}'`, hint: e.kind }))]}
                    className="max-w-sm"
                  />
                </div>,
              )}
            {org &&
              fold(
                "rules",
                "Rules",
                [v.personal_bots ? "Members' own bots allowed" : "No members' own bots", v.second_person ? "a second person approves" : null].filter(Boolean).join(" · "),
                <div className={`${sheet} divide-y divide-line`}>
                  {RULES.map(([key, name, means]) => (
                    <Toggle key={key} label={name} means={means} checked={v[key]} onChange={(b) => set({ [key]: b })} />
                  ))}
                </div>,
              )}
            {fold(
              "agents",
              "Agents",
              v.agents_per_turn ? `${v.agents_per_turn} at once a turn` : "Bots start none",
              <div className={`${sheet} space-y-2.5 px-4 py-3.5`}>
                <p className="text-[13px]">{AT_ONCE}</p>
                <Segmented
                  label={AT_ONCE}
                  value={String(v.agents_per_turn ?? 2)}
                  onChange={(n) => set({ agents_per_turn: Number(n) })}
                  options={["0", "1", "2", "3", "4"].map((n) => ({ value: n, label: n }))}
                />
                <p className="text-[12px] leading-relaxed text-subtle">A bot's turn can split its work across agents on its own computer, with its own plan or key. They count where that plan's live sessions count, and they stop when the turn ends. A manager starts none.</p>
              </div>,
            )}
            {comes}
          </div>
          {/* No digest hour here: roll keeps `digest_hour` but sends no digest message (there's no
              feed for it), so offering its hour would promise one. The day is read on Needs you. */}
        </>
      ) : (
        <div className="divide-y divide-line border-y border-line">
          <dl className="divide-y divide-line">
            {stands.map(([name, value, means]) => (
              <div key={name} className="grid grid-cols-[auto_1fr] items-baseline gap-x-6 gap-y-0.5 py-3">
                <dt className="text-[13px] font-medium">{name}</dt>
                <dd className="min-w-0 text-right text-[13px] text-muted">{value}</dd>
                {means && <dd className="col-span-full max-w-[62ch] text-[12.5px] leading-snug text-pretty text-subtle">{means}</dd>}
              </div>
            ))}
          </dl>
          {comes}
        </div>
      )}
      <EmergencyStop owner={owner} org={org} admin={admin} settings={saved} onChanged={(s) => setSaved(s)} now={now} />
      {admin && (
        <div className={`sticky bottom-4 z-10 flex items-center justify-between gap-3 rounded-xl border border-line-2 bg-sheet/95 px-4 py-2.5 shadow-pop backdrop-blur transition-[opacity,translate] duration-200 ease-out ${dirty || error ? "translate-y-0 opacity-100" : "pointer-events-none translate-y-2 opacity-0"}`}>
          <span className={`text-[12.5px] ${error ? "text-danger" : "text-muted"}`}>{error ?? "Unsaved changes. Turns that start after you save use them."}</span>
          <span className="flex items-center gap-2">
            <button type="button" onClick={() => (setV(pick(saved)), setError(null))} className="h-7 rounded-lg px-2.5 text-[12.5px] text-muted hover:text-fg">
              Discard
            </button>
            <button type="submit" disabled={busy || !dirty} className={solid}>
              {busy ? <span className="shimmer">Saving…</span> : "Save"}
            </button>
          </span>
        </div>
      )}
      <div className="flex items-center justify-between text-[12px] text-subtle">
        <span>{saved.updated_by && saved.updated_at ? `Last changed by @${saved.updated_by}, ${ago(saved.updated_at, now)}` : ""}</span>
        <SavedNote at={savedAt} />
      </div>
    </form>
  );
}

const AT_ONCE = "Agents a bot may start at once";
const NO_PLAN = "When bots run on each asker's plan, someone who hasn't set one up can be offered a key instead, once.";
const RULES = [
  ["personal_bots", "Members' own bots", "Members' personal bots may work in this org's repositories, with what each member may do there."],
  ["personal_work", "Members' own work", "This org's bots may make things in a member's own space, for them and on their yes. The org pays for that work."],
  ["second_person", "A second person", "A bot's change lands only after a writer other than whoever asked for it approves it."],
] as const;

/** What a choice means, or why it can't be had now (a pool that was deleted stays chosen). */
const choiceMeans = <T extends string>(options: ChoiceOption<T>[], value: T) => {
  const o = options.find((o) => o.value === value);
  return o?.disabled && o.why ? o.why : o?.means;
};
const choiceLabel = <T extends string>(options: ChoiceOption<T>[], value: T) => options.find((o) => o.value === value)?.label ?? "";

function Toggle({ label, means, checked, onChange }: { label: string; means: string; checked: boolean; onChange: (b: boolean) => void }) {
  return (
    <label className="flex items-start gap-4 px-4 py-3.5">
      <span className="min-w-0 flex-1">
        <span className="block text-[13px] font-medium">{label}</span>
        <span className="mt-0.5 block text-[12.5px] leading-snug text-muted">{means}</span>
      </span>
      <Switch checked={checked} onChange={onChange} aria-label={label} />
    </label>
  );
}

/** Every bot of the owner stopped at once: any member turns it on, only an admin turns it off (a person's own: they do both). */
function EmergencyStop({ owner, org, admin, settings, onChanged, now }: { owner: string; org: boolean; admin: boolean; settings: OwnerBotSettings; onChanged: (s: OwnerBotSettings) => void; now: number }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const on = settings.estop;
  const flip = async () => {
    setBusy(true);
    setError(null);
    try {
      onChanged(await viewerBots.estopAll(owner, !on));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className={`flex flex-wrap items-center gap-4 rounded-xl border px-4 py-3.5 transition-colors duration-200 ${on ? "border-danger/45 bg-danger/[0.06]" : "border-line-2 bg-sheet"}`}>
      <OctagonX className={`size-4 shrink-0 ${on ? "text-danger" : "text-subtle"}`} />
      <span className="min-w-0 flex-1">
        <span className="block text-[13px] font-medium">{on ? "Every bot is stopped" : "Emergency stop"}</span>
        <span className="mt-0.5 block text-[12.5px] leading-snug text-muted">
          {on
            ? `@${settings.estop_by ?? "someone"} stopped them${settings.estop_at ? ` ${ago(settings.estop_at, now)}` : ""}. Running turns ended; nothing starts until ${org ? "an admin turns" : "you turn"} this off.`
            : org
              ? "Stops every bot here at once: running turns end and nothing new starts. Any member can turn it on; only an admin turns it off."
              : "Stops every bot of yours at once, and any bot working in your repositories: running turns end and nothing new starts until you turn it off."}
        </span>
        {error && <span className="mt-1 block text-[12px] text-danger">{error}</span>}
      </span>
      {(admin || !on) && (
        <button
          type="button"
          disabled={busy}
          onClick={() => void flip()}
          className={`inline-flex h-7 max-sm:h-9 items-center rounded-lg px-2.5 text-[12.5px] font-medium transition-colors duration-150 disabled:opacity-50 outline-none focus-visible:ring-2 focus-visible:ring-accent/60 ${on ? "border border-line-2 text-fg hover:bg-fg/[0.05]" : "bg-danger-fill text-white hover:opacity-90"}`}
        >
          {busy ? <span className="shimmer">{on ? "Starting…" : "Stopping…"}</span> : on ? "Turn bots back on" : "Stop every bot"}
        </button>
      )}
    </div>
  );
}

// ── Pool ──

function PoolTab({ owner, label, admin, pool, options, viewer, onChanged }: { owner: string; label: string; admin: boolean; pool: Pool | null; options: BotOptions | null; viewer: string | null; onChanged: () => void }) {
  const [p, setP] = useState(pool);
  useEffect(() => setP(pool), [pool]);
  if (!p)
    return admin ? (
      <CreatePool org={owner} options={options} onMade={(n) => (setP(n), onChanged())} />
    ) : (
      <div className={`${sheet} px-6 py-8 text-center`}>
        <Users className="mx-auto size-4 text-subtle" />
        <p className="mt-2 text-[13.5px] font-medium">No pool here</p>
        <p className="mx-auto mt-1 max-w-sm text-[12.5px] leading-relaxed text-muted">An admin can make one. Then you can add your own account to it, if you want to.</p>
      </div>
    );
  return <PoolView org={owner} label={label} pool={p} admin={admin} viewer={viewer} options={options} onGone={() => (setP(null), onChanged())} />;
}

// ── You ──

function YouTab({ owner, viewer, label, pool }: { owner: string; viewer: string | null; label: string; pool: Pool | null; options: BotOptions | null }) {
  const me = useLoad(() => viewerBots.me(owner), [owner]);
  // A member's plan runs on one of their own computers, never the org's (400 `not_your_home`): the
  // homes are the person's own options, not the org's.
  const own = useLoad(viewer ? () => viewerBots.options(viewer) : null, [viewer]);
  const mine = (pool?.accounts ?? []).filter((a) => a.member === viewer).length;
  if (me.status === "loading") return <Rows n={3} />;
  if (me.status === "absent") return <NoBotsHere />;
  if (me.status === "error") return <Failed what="your setup" error={me.error} onRetry={() => void me.reload()} />;
  return (
    <div className="space-y-10">
      <Section title="Your plan for bots" lead={`When ${label}'s bots run on each asker's plan, your turns run here: the official app, signed in as you. roll never sees or stores your sign-in.`}>
        <MyPlan owner={owner} setup={me.data} options={own.data} onSaved={(s) => me.set(s)} />
      </Section>
      <Section title="Your accounts in the pool" lead={pool ? "Add your own account, set how much of it bots may use, or take it out." : "This org has no pool."}>
        {pool ? (
          <p className="text-[13px]">
            {mine ? `${mine} of yours.` : "None of yours yet."}{" "}
            <Link href={settingsHref(owner, "pool")} className="text-accent hover:underline">
              Open the pool
            </Link>
          </p>
        ) : (
          <p className="text-[13px] text-muted">An admin can make one in Pool.</p>
        )}
        {pool && !mine && <p className="mt-2 max-w-[62ch] text-[12px] leading-snug text-subtle">{POOL_TERMS}</p>}
      </Section>
    </div>
  );
}

function MyPlan({ owner, setup, options, onSaved }: { owner: string; setup: MemberSetup; options: BotOptions | null; onSaved: (s: MemberSetup) => void }) {
  // Only a computer of the person's own: a private sandbox for a member's plan isn't built.
  const homes = (options?.homes ?? []).filter((h) => h.home.kind === "machine");
  const keyOf = (h: MemberSetup["home"] | BotOptions["homes"][number]["home"] | null) => (!h ? "" : h.kind === "machine" ? `machine:${h.id}` : `sandbox:${"size" in h && h.size ? h.size : ""}`);
  const [home, setHome] = useState(keyOf(setup.home));
  const [providers, setProviders] = useState(setup.providers);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [savedAt, setSavedAt] = useState<number | null>(null);
  const picked = homes.find((h) => keyOf(h.home) === home);
  const dirty = home !== keyOf(setup.home) || providers.join() !== setup.providers.join();
  const save = async (stop = false) => {
    setBusy(true);
    setError(null);
    try {
      const s = await viewerBots.setMe(owner, stop || !picked ? { home: null, providers: [] } : { home: picked.home, providers });
      onSaved(s);
      setHome(keyOf(s.home));
      setProviders(s.providers);
      setSavedAt(Date.now());
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className={`${sheet} space-y-4 px-4 py-4`}>
      <div className="flex flex-wrap items-center gap-3">
        <Select
          label="Where your turns run"
          value={home}
          onChange={(k) => {
            setHome(k);
            const h = homes.find((x) => keyOf(x.home) === k);
            setProviders((h?.providers ?? []).filter((p) => p.auth === "ready").map((p) => p.id).slice(0, 1));
          }}
          placeholder="Not set up"
          options={homes.map((h) => ({ value: keyOf(h.home), label: h.label, hint: h.online ? "Your computer · online" : "Offline" }))}
          className="w-72"
        />
        {setup.home && !setup.home_online && <Tag>Offline now</Tag>}
      </div>
      {!homes.length && !setup.home && (
        <p className="text-[12.5px] leading-relaxed text-muted">
          No computer of yours is connected yet. Run <span className="font-mono text-[12px]">roll agent up</span> on yours, signed in as you, with the Claude or ChatGPT app signed in there.
        </p>
      )}
      {picked && (
        <fieldset className="space-y-2">
          <legend className="mb-1.5 text-[12.5px] font-medium">Which of your plans bots may use</legend>
          {picked.providers.map((p) => (
            <label key={p.id} className="flex items-center gap-3 text-[13px]">
              <input type="checkbox" checked={providers.includes(p.id)} disabled={p.auth !== "ready"} onChange={(e) => setProviders((xs) => (e.target.checked ? [...xs, p.id] : xs.filter((x) => x !== p.id)))} className="accent-[var(--fg)]" />
              <span className={p.auth === "ready" ? "" : "text-muted"}>{providerName(p.id)}</span>
              <span className="text-[12px] text-subtle">{p.auth === "ready" ? "Signed in" : p.auth === "missing" ? "Not signed in there. Sign in with the app on that computer first." : "Not checked yet"}</span>
            </label>
          ))}
        </fieldset>
      )}
      <div className="flex flex-wrap items-center justify-between gap-3 border-t border-line pt-3">
        <span className={`text-[12px] ${error ? "text-danger" : "text-subtle"}`}>{error ?? (setup.home ? "Teammates' bots can ask to run on it; your own bots use it as their person's plan." : "Without one, a turn you ask for on Each asker's plan doesn't run.")}</span>
        <span className="flex items-center gap-2">
          <SavedNote at={savedAt} />
          {setup.home && (
            <button type="button" disabled={busy} onClick={() => void save(true)} className="h-7 max-sm:h-9 rounded-lg px-2.5 text-[12.5px] text-muted hover:text-danger">
              Stop offering it
            </button>
          )}
          <button type="button" disabled={busy || !dirty || !picked || !providers.length} onClick={() => void save()} className={solid}>
            {busy ? <span className="shimmer">Saving…</span> : setup.home ? "Save" : "Use it for bots"}
          </button>
        </span>
      </div>
    </div>
  );
}

// ── Seats ──

const month = (offset: number) => {
  const d = new Date();
  d.setUTCDate(1);
  d.setUTCMonth(d.getUTCMonth() - offset);
  return d.toISOString().slice(0, 7);
};
const monthLabel = (m: string) => new Date(`${m}-01T00:00:00Z`).toLocaleDateString("en-US", { month: "long", year: "numeric", timeZone: "UTC" });
const compact = (n: number) => (n >= 1_000_000 ? `${(n / 1_000_000).toFixed(1)}M` : n >= 1000 ? `${(n / 1000).toFixed(1)}k` : String(n));

function Seats({ owner }: { owner: string }) {
  const [m, setM] = useState(month(0));
  const seats = useLoad(() => viewerBots.seats(owner, m), [owner, m]);
  const rows: Seat[] = seats.data ?? [];
  const total = rows.reduce((a, s) => a + s.turns_asked, 0);
  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <p className="max-w-[56ch] text-[12.5px] text-muted">Per member: turns they asked for, what those ran on, time and tokens. No message or transcript is read for this.</p>
        <Select label="Month" value={m} onChange={setM} options={[0, 1, 2].map((i) => ({ value: month(i), label: monthLabel(month(i)) }))} className="w-44" />
      </div>
      {seats.status === "loading" ? (
        <Rows n={3} />
      ) : seats.status === "absent" ? (
        <p className="text-[13px] text-muted">Only the org&apos;s admins see seat usage.</p>
      ) : seats.status === "error" ? (
        <Failed what="seat usage" error={seats.error} onRetry={() => void seats.reload()} />
      ) : !rows.length ? (
        <div className={`${sheet} px-6 py-8 text-center text-[13px] text-muted`}>No one asked a bot for anything in {monthLabel(m)}.</div>
      ) : (
        <div className={`${sheet} scroll-fade-x overflow-x-auto`}>
          <table className="w-full min-w-[640px] border-collapse text-[12.5px]">
            <thead>
              <tr className="border-b border-line text-left text-[11.5px] text-subtle">
                <th className="px-4 py-2 font-normal">Member</th>
                <th className="px-3 py-2 text-right font-normal">Turns</th>
                <th className="px-3 py-2 font-normal">Ran on</th>
                <th className="px-3 py-2 text-right font-normal">Minutes</th>
                <th className="px-3 py-2 text-right font-normal">Tokens</th>
                <th className="px-3 py-2 font-normal">Bots</th>
                <th className="px-4 py-2 font-normal">Pool accounts</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-line">
              {rows.map((s) => {
                const other = Math.max(0, s.turns_asked - s.turns_own_plan - s.turns_pool);
                return (
                  <tr key={s.member}>
                    <td className="px-4 py-2.5 font-medium">@{s.member}</td>
                    <td className="px-3 py-2.5 text-right font-mono tabular-nums">{s.turns_asked}</td>
                    <td className="px-3 py-2.5">
                      <span className="flex items-center gap-2" title={`${s.turns_own_plan} on their own plan, ${s.turns_pool} on the pool${other ? `, ${other} on a key` : ""}`}>
                        <span className="flex h-1.5 w-20 overflow-hidden rounded-full bg-line">
                          <span className="bg-fg/70" style={{ width: `${(s.turns_own_plan / Math.max(1, s.turns_asked)) * 100}%` }} />
                          <span className="bg-fg/35" style={{ width: `${(s.turns_pool / Math.max(1, s.turns_asked)) * 100}%` }} />
                        </span>
                        <span className="text-[11.5px] whitespace-nowrap text-subtle">
                          {s.turns_own_plan} own · {s.turns_pool} pool
                        </span>
                      </span>
                    </td>
                    <td className="px-3 py-2.5 text-right font-mono tabular-nums">{s.minutes}</td>
                    <td className="px-3 py-2.5 text-right font-mono tabular-nums">{compact(s.tokens)}</td>
                    <td className="px-3 py-2.5 font-mono text-[11.5px] text-muted">{s.bots.length ? s.bots.map((b) => `@${b}`).join(" ") : "—"}</td>
                    <td className="px-4 py-2.5">
                      {s.pool_accounts.length ? (
                        <span className="flex gap-1">
                          {s.pool_accounts.map((a) => (
                            <span key={a.id} title={a.state.replace("_", " ")} className={`size-2 rounded-full ${a.state === "ready" ? "bg-ok" : a.state === "signed_out" ? "bg-danger" : "bg-fg/40"}`} />
                          ))}
                        </span>
                      ) : (
                        <span className="text-subtle">—</span>
                      )}
                    </td>
                  </tr>
                );
              })}
            </tbody>
            <tfoot>
              <tr className="border-t border-line text-[12px] text-muted">
                <td className="px-4 py-2">{rows.length} members</td>
                <td className="px-3 py-2 text-right font-mono tabular-nums">{total}</td>
                <td colSpan={5} />
              </tr>
            </tfoot>
          </table>
        </div>
      )}
    </div>
  );
}
