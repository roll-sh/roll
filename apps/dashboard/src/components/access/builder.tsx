import { Check, ChevronRight, Hand } from "lucide-react";
import { Fragment, useEffect, useId, useRef, useState } from "react";
import {
  accessApi,
  ACTION_HELP,
  ACTIONS,
  DAYS,
  describeRule,
  draftOf,
  hasEnvironments,
  needsProject,
  nextEffect,
  presetRules,
  productName,
  rulesOf,
  SUB_RESOURCES,
  toolValueProblem,
  type Action,
  type Catalog,
  type Draft,
  type Effect,
  type Hours as HoursT,
  type Preset,
  type Quota as QuotaT,
  type Rule,
} from "@/lib/access-api";
import { tabName } from "@/lib/consent";
import { gatewayApi } from "@/lib/mcp-gateway-api";
import { loadInventory, resourcesByProduct } from "@/lib/workspace-resources";
import { useWorkspace } from "@/lib/workspace-store";
import { Collapse } from "../agents/animated-height";
import { input } from "../ui";
import { PresetLines } from "./preset-lines";
import { Select } from "./select";

const listed = new Intl.ListFormat("en-US");
const ENVIRONMENTS = ["development", "staging", "production", "preview"];

/**
 * The permission builder (docs/permissions.md): start from a preset, then choose where it applies
 * (everything, or one workspace project, optionally only some environments) and, per product,
 * which actions run (✓) and which wait for your approval (ask). The new token and the OAuth
 * consent screen both use it.
 */
export function Builder({
  catalog,
  rules,
  onChange,
  askOtherwise = false,
  start = null,
}: {
  catalog: Catalog;
  rules: Rule[];
  onChange: (rules: Rule[], preset: string | null) => void;
  /** Whether what the rules don't allow asks instead (the summary's last line). */
  askOtherwise?: boolean;
  /** The preset `rules` started from, when the page picked one. */
  start?: string | null;
}) {
  const ws = useWorkspace();
  const draft = draftOf(rules);
  const [preset, setPreset] = useState<string | null>(start);
  const picked = catalog.presets.find((p) => p.id === preset);
  // Narrowed to some environments, a rule for one of these would match nothing (roll refuses it).
  const without = draft?.environments.length ? rules.filter((r) => !hasEnvironments(r.product)).map((r) => r.product) : [];
  // A preset that means nothing without a project, and none picked: no rules until there is one.
  const waiting = rules.length === 0 && picked && needsProject(picked) ? picked : undefined;
  const [limits, setLimits] = useState(Boolean(draft?.hours || draft?.quota));
  // What this rolld runs, and any product the rules name already (so editing never drops one).
  const products = ["*", ...catalog.products, ...rules.map((r) => r.product).filter((p) => p !== "*" && !catalog.products.includes(p))].filter((p, i, all) => all.indexOf(p) === i);
  // Every product's resources by name, for "only these" (what this rolld runs).
  const [canvas, setCanvas] = useState<Record<string, { id: string; name: string }[]>>({});
  useEffect(() => {
    loadInventory()
      .then((inv) => setCanvas(resourcesByProduct(inv)))
      .catch(() => {});
  }, []);
  // The MCP servers roll fronts aren't on a canvas: the gateway lists the ones the caller reaches.
  const [upstreams, setUpstreams] = useState<{ id: string; name: string }[]>([]);
  useEffect(() => {
    gatewayApi
      .upstreams()
      .then((l) => setUpstreams(l.map((u) => ({ id: u.id, name: u.name }))))
      .catch(() => {});
  }, []);
  // Secrets' resources are the workspace's projects themselves (no canvas kind of their own).
  const inventory = { ...canvas, mcp: upstreams, secrets: ws.projects.map((p) => ({ id: p.id, name: p.name })) };

  // Pressing one that asks for a project goes to the question.
  const which = useRef<HTMLSelectElement>(null);
  const [asked, setAsked] = useState(0);
  useEffect(() => {
    if (asked) which.current?.focus();
  }, [asked]);
  const apply = (p: Preset) => {
    const next = presetRules(p, draft?.project ?? undefined);
    setPreset(p.id);
    onChange(next, p.id);
    if (next.length === 0) setAsked((n) => n + 1);
  };
  const edit = (d: Draft) => {
    setPreset(null);
    onChange(rulesOf(d), null);
  };

  return (
    <div className="space-y-5">
      <fieldset>
        <legend className="mb-2 text-[12px] text-subtle">Start from</legend>
        <div className="flex flex-wrap gap-1.5">
          {catalog.presets.map((p) => (
            <button
              key={p.id}
              type="button"
              onClick={() => apply(p)}
              aria-pressed={preset === p.id}
              title={p.description}
              className={`rounded-full border px-3 py-1 text-[12.5px] max-sm:min-h-10 transition-colors duration-150 ${preset === p.id ? "border-fg text-fg" : "border-line text-muted hover:border-line-2 hover:text-fg"}`}
            >
              {tabName(p)}
            </button>
          ))}
        </div>
        {picked && (
          <div className="pt-1">
            <PresetLines preset={picked} />
          </div>
        )}
      </fieldset>

      {waiting ? (
        <label className="block max-w-sm space-y-1.5">
          <span className="block text-[12px]">Which project?</span>
          <Select ref={which} value="" onChange={(e) => onChange(presetRules(waiting, e.target.value), waiting.id)} className={`${input} w-full`}>
            <option value="" disabled>
              Pick a project
            </option>
            {ws.projects.map((p) => (
              <option key={p.id} value={p.id}>
                {p.name}
              </option>
            ))}
            <option value="*">Every project, including new ones</option>
          </Select>
        </label>
      ) : draft === null ? (
        <div className="space-y-1.5">
          <p className="text-[12px] text-subtle">These rules are more specific than the builder shows; pick a preset to start over.</p>
          {rules.map((r, i) => (
            <p key={i} className="rounded-lg border border-line-2 bg-raised px-3 py-2 text-[12px] text-muted">
              {describeRule(r)}
            </p>
          ))}
        </div>
      ) : (
        <>
          <fieldset className="grid gap-4 sm:grid-cols-2">
            <label className="block space-y-1.5">
              <span className="block text-[12px] text-subtle">Where</span>
              <Select
                value={draft.project ?? ""}
                onChange={(e) => edit({ ...draft, project: e.target.value || null })}
                className={`${input} w-full`}
              >
                <option value="">Every resource, including new ones</option>
                {ws.projects.map((p) => (
                  <option key={p.id} value={p.id}>
                    Only project {p.name}
                  </option>
                ))}
              </Select>
            </label>
            <div className="space-y-1.5">
              <span className="block text-[12px] text-subtle">Environments</span>
              <div className="flex flex-wrap gap-1.5">
                {ENVIRONMENTS.map((env) => {
                  const on = draft.environments.includes(env);
                  return (
                    <button
                      key={env}
                      type="button"
                      aria-pressed={on}
                      onClick={() => edit({ ...draft, environments: on ? draft.environments.filter((e) => e !== env) : [...draft.environments, env] })}
                      className={`rounded-full border px-2.5 py-1 text-[12px] max-sm:min-h-10 max-sm:px-3 transition-colors duration-150 ${
                        on ? "border-fg text-fg" : "border-line text-muted hover:border-line-2"
                      }`}
                    >
                      {env}
                    </button>
                  );
                })}
              </div>
              <span className="block text-[12px] text-subtle">
                {!draft.environments.length ? "Any environment." : without.length ? `${listed.format(without.map(productName))} ${without.length === 1 ? "has" : "have"} no environments, so this reaches nothing there. Use a second token for that.` : "Only resources in these environments."}
              </span>
            </div>
          </fieldset>

          <Matrix draft={draft} products={products} inventory={inventory} onChange={edit} />

          <div>
            <button type="button" onClick={() => setLimits(!limits)} aria-expanded={limits} className="flex items-center gap-1 max-sm:min-h-10 text-[12px] text-muted transition-colors hover:text-fg">
              <ChevronRight className={`size-3.5 transition-transform duration-150 ${limits ? "rotate-90" : ""}`} /> Hours and daily limits
              {!limits && (draft.hours || draft.quota) && <span className="text-accent">set</span>}
            </button>
            <Collapse open={limits}>
              <fieldset className="grid gap-4 pt-3 sm:grid-cols-2">
                <Hours hours={draft.hours} onChange={(hours) => edit({ ...draft, hours })} />
                <Quota draft={draft} onChange={(quota) => edit({ ...draft, quota })} />
              </fieldset>
            </Collapse>
          </div>
        </>
      )}
      {!waiting && <Summary rules={rules} askOtherwise={askOtherwise} inventory={inventory} projectName={(id) => ws.projects.find((p) => p.id === id)?.name ?? id} />}
    </div>
  );
}

function Matrix({
  draft,
  products,
  inventory,
  onChange,
}: {
  draft: Draft;
  products: string[];
  inventory: Record<string, { id: string; name: string }[]>;
  onChange: (d: Draft) => void;
}) {
  const [open, setOpen] = useState<string | null>(null);
  // Everything, and the products with rules of their own; the rest are a pick away.
  const [added, setAdded] = useState<string[]>([]);
  const own = (p: string) => p === "*" || added.includes(p) || Object.keys(draft.matrix[p] ?? {}).length > 0 || Boolean(draft.ids[p]?.length);
  const rows = products.filter(own);
  const rest = products.filter((p) => !own(p));
  const setIds = (product: string, ids: string[]) => {
    const next = { ...draft.ids };
    if (ids.length) next[product] = ids;
    else delete next[product];
    onChange({ ...draft, ids: next });
  };
  const set = (product: string, action: Action, effect: Effect | undefined) => {
    const row = { ...draft.matrix[product] };
    if (effect) row[action] = effect;
    else delete row[action];
    onChange({ ...draft, matrix: { ...draft.matrix, [product]: row } });
  };
  return (
    <div className="overflow-hidden rounded-lg border border-line">
      {/* The table scrolls sideways on a phone and fades where it runs off; its key stays put. */}
      <div className="scroll-fade-x overflow-x-auto">
      <table className="w-full min-w-[560px] border-collapse text-[12px]">
        <thead>
          <tr className="border-b border-line text-subtle">
            <th className="px-3 py-2 text-left font-normal">Product</th>
            <th className="px-2 py-2 text-left font-normal">Which</th>
            {ACTIONS.map((a) => (
              <th key={a} className="px-2 py-2 text-center font-normal" title={ACTION_HELP[a]}>
                {a}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map((p) => (
            <Fragment key={p}>
            <tr className={`border-b border-line last:border-0 ${p === "*" ? "bg-fg/[0.02]" : ""}`}>
              <td className="px-3 py-1.5 text-muted">{productName(p)}</td>
              <td className="px-2 py-1">
                {p === "*" ? (
                  <span className="text-subtle">{draft.project ? "the project" : "all"}</span>
                ) : (
                  <button
                    type="button"
                    onClick={() => setOpen(open === p ? null : p)}
                    aria-expanded={open === p}
                    className="min-h-6 flex items-center gap-1 rounded-md px-1.5 py-0.5 text-muted hover:bg-fg/[0.04] hover:text-fg"
                  >
                    <ChevronRight className={`size-3.5 transition-transform duration-150 ${open === p ? "rotate-90" : ""}`} />
                    {draft.ids[p]?.length ? `${draft.ids[p].length} chosen` : draft.project ? "the project" : "all"}
                  </button>
                )}
              </td>
              {ACTIONS.map((a) => {
                const e = draft.matrix[p]?.[a];
                return (
                  <td key={a} className="px-2 py-1 text-center">
                    <button
                      type="button"
                      onClick={() => set(p, a, nextEffect(e))}
                      aria-label={`${productName(p)} ${a}: ${e ?? "off"}`}
                      title={`${ACTION_HELP[a]}: ${e === "allow" ? "allowed" : e === "ask" ? "asks you first" : "not allowed"}. Click to change.`}
                      className={`inline-grid h-6 w-12 place-items-center rounded-md border max-sm:h-10 transition-colors duration-150 ${
                        e === "allow"
                          ? "border-fg/40 bg-fg/10 text-fg"
                          : e === "ask"
                            ? "border-accent/50 text-accent"
                            : "border-line text-subtle hover:border-line-2"
                      }`}
                    >
                      {e === "allow" ? <Check className="size-3.5" /> : e === "ask" ? <Hand className="size-3.5" /> : "–"}
                    </button>
                  </td>
                );
              })}
            </tr>
            {open === p && (
              <tr className="border-b border-line bg-fg/[0.015]">
                <td colSpan={ACTIONS.length + 2} className="px-3 py-2.5">
                  <Pick product={p} chosen={draft.ids[p] ?? []} known={inventory[p] ?? []} onChange={(ids) => setIds(p, ids)} />
                  {p === "secrets" && <Keys keys={draft.keys ?? []} onChange={(keys) => onChange({ ...draft, keys: keys.length ? keys : undefined })} />}
                </td>
              </tr>
            )}
            </Fragment>
          ))}
        </tbody>
      </table>
      </div>
      {rest.length > 0 && (
        <div className="border-t border-line px-3 py-2">
          <Select within="inline-block" value="" onChange={(e) => e.target.value && setAdded([...added, e.target.value])} aria-label="Set one product apart" className="h-7 rounded-md border border-line bg-panel px-2 text-[12px] text-muted outline-none focus:border-line-2">
            <option value="">Set one product apart…</option>
            {rest.map((p) => (
              <option key={p} value={p}>
                {productName(p)}
              </option>
            ))}
          </Select>
        </div>
      )}
      <p className="flex flex-wrap gap-x-4 gap-y-1 border-t border-line px-3 py-2 text-[12px] text-subtle">
        <span className="flex items-center gap-1">
          <Check className="size-3.5" /> runs
        </span>
        <span className="flex items-center gap-1 text-accent">
          <Hand className="size-3.5" /> waits for your approval
        </span>
        <span>– not allowed. "Everything" covers every product, including ones added later.</span>
      </p>
    </div>
  );
}

/** "Only these": a product's resources to tick by name, or ids typed (products the inventory doesn't list). */
function Pick({ product, chosen, known, onChange }: { product: string; chosen: string[]; known: { id: string; name: string }[]; onChange: (ids: string[]) => void }) {
  const [text, setText] = useState("");
  const toggle = (id: string) => onChange(chosen.includes(id) ? chosen.filter((c) => c !== id) : [...chosen, id]);
  const extra = chosen.filter((c) => !known.some((k) => k.id === c));
  return (
    <div className="space-y-2">
      <p className="text-[12px] text-subtle">
        {chosen.length ? `Only these ${productName(product)} resources, wherever they are.` : `Every ${productName(product)} resource the place above covers. Tick some to narrow it.`}
      </p>
      {known.length > 0 && (
        <div className="flex flex-wrap gap-1.5">
          {known.map((k) => (
            <label key={k.id} className={`flex cursor-pointer items-center gap-1.5 rounded-md border px-2 py-1 ${chosen.includes(k.id) ? "border-fg/40 text-fg" : "border-line text-muted"}`}>
              <input type="checkbox" checked={chosen.includes(k.id)} onChange={() => toggle(k.id)} className="size-3" />
              {k.name}
              {k.name !== k.id && <span className="font-mono text-[11px] text-subtle">{k.id}</span>}
            </label>
          ))}
        </div>
      )}
      {PARTS[product] && known.map((k) => <Parts key={k.id} product={product} of={k} chosen={chosen} toggle={toggle} />)}
      <form
        className="flex flex-wrap items-center gap-1.5"
        onSubmit={(e) => {
          e.preventDefault();
          const ids = text.split(/[\s,]+/).filter(Boolean);
          if (ids.length) onChange([...new Set([...chosen, ...ids])]);
          setText("");
        }}
      >
        {extra.map((id) => (
          <button key={id} type="button" onClick={() => toggle(id)} className="min-h-6 rounded-md border border-fg/40 px-2 py-0.5 font-mono text-[12px] text-fg" title="Remove">
            {id} ×
          </button>
        ))}
        <input
          value={text}
          onChange={(e) => setText(e.target.value)}
          placeholder={product === "search" ? "cl_… or cl_…/logs-*" : product === "secrets" ? "prj_… or prj_…/key" : "Add by id"}
          title={
            product === "search"
              ? "A cluster, or some of its indices: cl_…/logs-* (only through their index routes)"
              : product === "secrets"
                ? "A project, or some of its encryption keys: prj_…/payments or prj_…/pay-* (only through their own routes: encrypt, sign, HMAC)"
                : undefined
          }
          className={`${input} h-7 w-44 font-mono text-[12px]`}
          aria-label={`${productName(product)} resource ids`}
        />
      </form>
    </div>
  );
}

/** "Only between": every rule holds only in this window of the week; outside it they don't match. */
function Hours({ hours, onChange }: { hours: HoursT | undefined; onChange: (hours: HoursT | undefined) => void }) {
  const tz = () => Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
  return (
    <div className="space-y-1.5">
      <label className="flex items-center gap-2 text-[12px] text-subtle">
        <input type="checkbox" checked={!!hours} onChange={(e) => onChange(e.target.checked ? { days: ["mon", "tue", "wed", "thu", "fri"], from: "09:00", to: "18:00", tz: tz() } : undefined)} />
        Only between
      </label>
      {hours && (
        // Wide enough for a 12-hour clock's AM/PM, which the browser draws by locale; the days on
        // a row of their own so the week never breaks in two.
        <div className="space-y-1.5">
          <div className="flex flex-wrap items-center gap-1.5">
            <input type="time" value={hours.from} onChange={(e) => onChange({ ...hours, from: e.target.value })} className={`${input} h-7 w-32 font-mono text-[12px]`} aria-label="From" />
            <span className="text-[12px] text-subtle">and</span>
            <input type="time" value={hours.to} onChange={(e) => onChange({ ...hours, to: e.target.value })} className={`${input} h-7 w-32 font-mono text-[12px]`} aria-label="To" />
            <input value={hours.tz} onChange={(e) => onChange({ ...hours, tz: e.target.value })} className={`${input} h-7 w-40 font-mono text-[12px]`} aria-label="Time zone" placeholder="Europe/Berlin" />
          </div>
          <div className="flex flex-wrap items-center gap-1" role="group" aria-label="Days">
            {DAYS.map((d) => {
              const on = hours.days?.includes(d) ?? true;
              const days = on ? (hours.days ?? [...DAYS]).filter((x) => x !== d) : DAYS.filter((x) => x === d || hours.days?.includes(x));
              return (
                <button
                  key={d}
                  type="button"
                  aria-pressed={on}
                  disabled={on && days.length === 0}
                  onClick={() => onChange({ ...hours, days: days.length === DAYS.length ? undefined : days })}
                  className={`min-h-6 rounded-full border px-2 py-0.5 text-[12px] transition-colors duration-150 ${on ? "border-fg text-fg" : "border-line text-muted hover:border-line-2"}`}
                >
                  {d}
                </button>
              );
            })}
          </div>
        </div>
      )}
      <span className="block text-[12px] text-subtle">{hours ? "Outside these hours the rules don't match (an end before the start runs past midnight)." : "Any time."}</span>
    </div>
  );
}

/** "At most N a day": a count per allowed action on every rule that allows it; past it, the rule asks. */
function Quota({ draft, onChange }: { draft: Draft; onChange: (quota: QuotaT | undefined) => void }) {
  const allowed = ACTIONS.filter((a) => Object.values(draft.matrix).some((m) => m[a] === "allow"));
  const set = (a: Action, n: number | undefined) => {
    const next: QuotaT = { ...draft.quota, [a]: n };
    if (n === undefined) delete next[a];
    onChange(Object.keys(next).length ? next : undefined);
  };
  if (!allowed.length) return null;
  return (
    <div className="space-y-1.5">
      <span className="block text-[12px] text-subtle">At most a day</span>
      <div className="flex flex-wrap items-center gap-1.5">
        {allowed.map((a) => (
          <label key={a} className="flex items-center gap-1 text-[12px] text-subtle">
            {a}
            <input
              type="number"
              min={1}
              value={draft.quota?.[a] ?? ""}
              placeholder="any"
              onChange={(e) => set(a, e.target.value ? Math.max(1, Math.floor(Number(e.target.value))) : undefined)}
              className={`${input} h-7 w-20 font-mono text-[12px]`}
              aria-label={`At most this many ${a} requests a day`}
            />
          </label>
        ))}
      </div>
      <span className="block text-[12px] text-subtle">{draft.quota ? "Past the count, a request asks a person instead (counts start again at 00:00 UTC)." : "No daily limit."}</span>
    </div>
  );
}

/** A secrets rule's keys: only these keys of its folders, never a folder's whole list. */
function Keys({ keys, onChange }: { keys: string[]; onChange: (keys: string[]) => void }) {
  const [text, setText] = useState("");
  return (
    <form
      className="mt-2.5 flex flex-wrap items-center gap-1.5 border-t border-line pt-2.5"
      onSubmit={(e) => {
        e.preventDefault();
        const add = text.split(/[\s,]+/).filter((k) => /^[A-Za-z_][A-Za-z0-9_]{0,255}$/.test(k));
        if (add.length) onChange([...new Set([...keys, ...add])]);
        setText("");
      }}
    >
      <span className="text-[12px] text-subtle">{keys.length ? "Only these keys:" : "Every key of the folders it reaches. Name keys to narrow it:"}</span>
      {keys.map((k) => (
        <button key={k} type="button" onClick={() => onChange(keys.filter((x) => x !== k))} className="min-h-6 rounded-md border border-fg/40 px-2 py-0.5 font-mono text-[12px] text-fg" title="Remove">
          {k} ×
        </button>
      ))}
      <input value={text} onChange={(e) => setText(e.target.value)} placeholder="STRIPE_KEY" className={`${input} h-7 w-40 font-mono text-[12px]`} aria-label="Secrets keys" />
    </form>
  );
}

/** One named part: its name, and for an MCP server's tool the argument whose values a rule may name under it. */
interface Part {
  name: string;
  arg?: string;
}

/** Named parts of a resource a rule can narrow to (`SUB_RESOURCES`): what each is, and how to list them. */
const PARTS: Record<string, { one: string; note: string; load: (id: string) => Promise<Part[]> }> = {
  // Listing a cluster's indices wakes it, so it waits until asked.
  search: {
    one: "index",
    note: "a token with only these reaches them through their index routes, never the cluster itself.",
    load: (id) => accessApi.searchIndices(id).then((l) => l.filter((i) => !i.index.startsWith(".")).map((i) => ({ name: i.index }))),
  },
  secrets: {
    one: "key",
    note: "a token with only these uses them (encrypt, decrypt, sign, verify), never the project's secrets or other keys.",
    load: (id) => accessApi.encryptionKeys(id).then((l) => l.map((k) => ({ name: k.name }))),
  },
  // What the operator pinned for the server, by the tool's own name there.
  mcp: {
    one: "tool",
    note: "a token with only these calls them, never the server's other tools or ones it's given later.",
    load: (id) => gatewayApi.upstreams().then((l) => (l.find((u) => u.id === id)?.tools ?? []).map((t) => ({ name: t.name, arg: t.resource_arg }))),
  },
};

/**
 * Some named parts of a resource, ticked by name (`cl_1/logs-a`, `prj_1/payments`,
 * `mcpu_1/search`): loaded when opened. A pattern (`cl_1/logs-*`) is typed in "Add by id".
 */
function Parts({ product, of, chosen, toggle }: { product: string; of: { id: string; name: string }; chosen: string[]; toggle: (id: string) => void }) {
  const [names, setNames] = useState<Part[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const parts = PARTS[product];
  const kind = SUB_RESOURCES[product];
  const load = () => {
    setError(null);
    parts
      .load(of.id)
      .then((l) => setNames(l.sort((a, b) => a.name.localeCompare(b.name))))
      .catch((e) => setError(e instanceof Error ? e.message : String(e)));
  };
  if (names === null) {
    return (
      <p className="text-[12px] text-subtle">
        <button type="button" onClick={load} className="text-accent hover:underline">
          Only some {kind} of {of.name}…
        </button>
        {error && <span className="text-danger"> {error}</span>}
      </p>
    );
  }
  return (
    <div className="space-y-1">
      <p className="text-[12px] text-subtle">
        {kind[0].toUpperCase() + kind.slice(1)} of {of.name}: {parts.note}
      </p>
      <div className="flex flex-wrap gap-1.5">
        {names.length === 0 && <span className="text-[12px] text-subtle">None yet.</span>}
        {names.map(({ name: n }) => {
          const id = `${of.id}/${n}`;
          return (
            <label key={id} className={`flex cursor-pointer items-center gap-1.5 rounded-md border px-2 py-1 font-mono text-[12px] ${chosen.includes(id) ? "border-fg/40 text-fg" : "border-line text-muted"}`}>
              <input type="checkbox" checked={chosen.includes(id)} onChange={() => toggle(id)} className="size-3" aria-label={`${of.name} ${parts.one} ${n}`} />
              {n}
            </label>
          );
        })}
      </div>
      {names.map((p) => p.arg && <Values key={p.name} of={of} tool={p.name} arg={p.arg} chosen={chosen} toggle={toggle} />)}
    </div>
  );
}

/**
 * The values of a tool's resource argument a rule names (`mcpu_1/create_issue:acme/site`): the
 * operator marked the argument, and whoever makes the token types the values it may be called
 * for, one at a time. Ticking the tool itself is every value.
 */
function Values({ of, tool, arg, chosen, toggle }: { of: { id: string; name: string }; tool: string; arg: string; chosen: string[]; toggle: (id: string) => void }) {
  const [text, setText] = useState("");
  const problemId = useId();
  const prefix = `${of.id}/${tool}:`;
  const mine = chosen.filter((c) => c.startsWith(prefix));
  const value = text.trim();
  const problem = value ? toolValueProblem(value) : null;
  return (
    <form
      className="flex flex-wrap items-center gap-1.5"
      onSubmit={(e) => {
        e.preventDefault();
        if (!value || problem) return;
        if (!chosen.includes(prefix + value)) toggle(prefix + value);
        setText("");
      }}
    >
      <span className="text-[12px] text-subtle">
        <span className="font-mono">{tool}</span> {mine.length ? `only for ${arg}:` : `takes a ${arg}. Name values to allow only those:`}
      </span>
      {mine.map((c) => (
        <button key={c} type="button" onClick={() => toggle(c)} className="min-h-6 rounded-md border border-fg/40 px-2 py-0.5 font-mono text-[12px] text-fg" title="Remove">
          {c.slice(prefix.length)} ×
        </button>
      ))}
      <input value={text} onChange={(e) => setText(e.target.value)} placeholder="acme/site or acme/*" className={`${input} h-7 w-44 font-mono text-[12px]`} aria-label={`${of.name} ${tool} ${arg} values`} aria-invalid={Boolean(problem)} aria-describedby={problem ? problemId : undefined} spellCheck={false} autoComplete="off" />
      {problem && <span id={problemId} className="text-[12px] text-danger">{problem}</span>}
    </form>
  );
}

/** What the token can do, in words, with resources by name; and what happens to the rest. */
function Summary({
  rules,
  askOtherwise,
  inventory,
  projectName,
}: {
  rules: Rule[];
  askOtherwise: boolean;
  inventory: Record<string, { id: string; name: string }[]>;
  projectName: (id: string) => string;
}) {
  const resourceName = (product: string, id: string) => inventory[product]?.find((r) => r.id === id)?.name ?? id;
  return (
    <div className="space-y-1 rounded-lg border border-line px-3 py-2.5 text-[12px]">
      <p className="text-subtle">This token can</p>
      {rules.length === 0 ? (
        <p className="text-muted">do nothing yet.</p>
      ) : (
        rules.map((r, i) => (
          <p key={i} className="text-muted">
            {describeRule(r, projectName, resourceName)}
          </p>
        ))
      )}
      <p className="text-subtle">{askOtherwise ? "Anything else waits for your approval." : "Anything else is refused."}</p>
    </div>
  );
}
