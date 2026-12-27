import { AlertTriangle, KeyRound, Plus, X } from "lucide-react";
import { useEffect, useId, useState, type ReactNode, type TextareaHTMLAttributes } from "react";
import { GITHUB_ACTIONS_ISSUER, isProduction, issuerForm, issuerRules, parseRelations, parseRouteBudgets, parseSubset, PREVIEW_OIDC_AUDIENCE, previewsApi, relationLines, routeBudgetLines, subsetEstimateLine, subsetLines, unmaskedNote, type IssuerRow, type MaskSuggestion, type MaskSuggestions, type PageState, type PreviewBypass, type PreviewDatabase, type PreviewHook, type PreviewJob, type PreviewSettings, type Relation, type ResourceRule, type SettingsPatch, type SubsetEstimate, type SubsetRule } from "@/lib/previews-api";
import { sourceOf } from "@/lib/own-stars";
import { askOf, type RevealAsk } from "@/lib/reveal-ask";
import { ApiError, ROLL_API } from "@/lib/roll-api";
import { keepable } from "@/lib/secret-names";
import { needsApproval, secretsApi } from "@/lib/secrets-api";
import type { PlacedResource } from "@/lib/workspace-api";
import { KIND_LABEL, resourceKey } from "@/lib/workspace-resources";
import { Dialog } from "../agents/ui/dialog";
import { errorText } from "./previews-common";
import { Flows } from "./preview-flows";
import { LastingAsks } from "./preview-lasting";
import { askedOnce, endsLinks, goSooner, losesOf, sessionsGone } from "./preview-loses";
import { SeedBase, type SeedBaseSaid } from "./preview-seed-base";
import { SuggestPreview } from "./preview-suggest";
import { Connecting, enterSubmits, Switch } from "../ui";
import { copyPlain } from "@/lib/clipboard";
import { confirmAction } from "../confirm-dialog";
import { useShownOnce } from "../resource/here";

const field = "rounded-lg border border-line-2 bg-canvas px-2.5 outline-none transition-colors focus:border-accent/60";
const GIB = 1024 ** 3;

/** The project's preview rules (docs/previews.md `Settings`): saved as a patch of what changed. */
/** The page states field's JSON (empty: none); anything that isn't a list goes to roll as is,
 * which says what's wrong with it. */
function parseStates(text: string): PageState[] {
  if (!text.trim()) return [];
  try {
    return JSON.parse(text) as PageState[];
  } catch {
    return [{ name: "", page: "", steps: [] }];
  }
}

/** Why a JSON field won't parse (the parser's words), or null when it does or is empty. */
export function jsonProblem(text: string): string | null {
  if (!text.trim()) return null;
  try {
    JSON.parse(text);
    return null;
  } catch (e) {
    return e instanceof Error ? e.message : String(e);
  }
}

/** The flows' sign-ins field's JSON (empty: none): service → {page, steps}. Anything that isn't an
 * object goes to roll as one service with no steps, which roll refuses and says why. */
export function parseLogins(text: string): Record<string, { page: string; steps: PageState["steps"] }> {
  if (!text.trim()) return {};
  try {
    const v = JSON.parse(text);
    if (v && typeof v === "object" && !Array.isArray(v)) return v;
  } catch {}
  return { "": { page: "", steps: [] } };
}

export function PreviewSettingsDialog({
  projectId,
  resources,
  names,
  settings,
  unread,
  open,
  onClose,
  onSaved,
}: {
  projectId: string;
  /** The project's data resources (not repos). */
  resources: PlacedResource[];
  names: Map<string, string>;
  settings: PreviewSettings | null;
  /** In the form's place where the rules couldn't be read: never a form with the defaults in it. */
  unread?: ReactNode;
  open: boolean;
  onClose: () => void;
  onSaved: (s: PreviewSettings) => void;
}) {
  const [key, setKey] = useState(0);
  // What roll said about the saved seed.base: kept here, so the form a save leaves open starts
  // again on the rules as saved, with it beside the switch.
  const [seedBase, setSeedBase] = useState<SeedBaseSaid | null>(null);
  // What the rules wait on in roll secrets, kept here too: a save can start the form again.
  const [asks, setAsks] = useState<RevealAsk[]>([]);
  // And what it said of rules it saved.
  const [warnings, setWarnings] = useState<string[]>([]);
  return (
    <Dialog
      open={open}
      onClose={onClose}
      onExited={() => {
        setKey((k) => k + 1);
        setSeedBase(null);
        setAsks([]);
        setWarnings([]);
      }}
      title="Preview rules"
      lead="Which pull requests get a preview, how their data is branched, and when they sleep and go."
      className="w-[min(600px,100%)]"
    >
      {settings ? (
        <Form
          key={key}
          projectId={projectId}
          resources={resources}
          names={names}
          saved={settings}
          onDone={onClose}
          onSaved={onSaved}
          seedBase={seedBase}
          asks={asks}
          onAsks={setAsks}
          warnings={warnings}
          onWarnings={setWarnings}
          onSeedBase={(said) => {
            setSeedBase(said);
            if (said.saved) setKey((k) => k + 1);
          }}
        />
      ) : (
        unread ?? <div className="text-[13.5px] text-subtle"><Connecting shape="lines" rows={2} label="Loading…" /></div>
      )}
    </Dialog>
  );
}

/** A comma- or space-separated list. */
const words = (text: string) =>
  text
    .split(/[\s,]+/)
    .map((w) => w.trim())
    .filter(Boolean);

/** Whether two rules say the same. rolld leaves out a rule that's empty, so nothing and left out are one. */
function sameRule(a: unknown, b: unknown): boolean {
  const none = (v: unknown) => v == null || (typeof v === "object" && Object.keys(v).length === 0);
  if (none(a) || none(b)) return none(a) && none(b);
  if (typeof a !== "object" || typeof b !== "object") return a === b;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  const [x, y] = [a as Record<string, unknown>, b as Record<string, unknown>];
  return [...new Set([...Object.keys(x), ...Object.keys(y)])].every((k) => sameRule(x[k], y[k]));
}

/**
 * The fields that changed, as the API's patch (`resources` and `env` go whole). Never one nobody touched:
 * it would put back what it was when the form opened, over what somebody else saved since.
 */
export function settingsPatch(a: PreviewSettings, b: PreviewSettings): SettingsPatch {
  const changed = (was: object, is: object) => Object.fromEntries(Object.entries(is).filter(([k, v]) => !sameRule((was as Record<string, unknown>)[k], v)));
  const patch: Record<string, unknown> = changed(a, b);
  for (const k of ["secrets", "github", "checks"] as const) if (patch[k]) patch[k] = changed(a[k] ?? {}, b[k]);
  return patch as SettingsPatch;
}

function Form({
  projectId,
  resources,
  names,
  saved,
  onDone,
  onSaved,
  seedBase,
  onSeedBase,
  asks,
  onAsks,
  warnings,
  onWarnings,
}: {
  projectId: string;
  resources: PlacedResource[];
  names: Map<string, string>;
  saved: PreviewSettings;
  onDone: () => void;
  onSaved: (s: PreviewSettings) => void;
  seedBase: SeedBaseSaid | null;
  /** The lasting approvals the rules wait on in roll secrets (`LastingAsks`). */
  asks: RevealAsk[];
  onAsks: (asks: RevealAsk[]) => void;
  /** What roll said of the rules it saved. */
  warnings: string[];
  onWarnings: (warnings: string[]) => void;
  onSeedBase: (said: SeedBaseSaid) => void;
}) {
  const [s, setS] = useState(saved);
  const budget = s.checks.budget ?? { load_ms: 0, bytes: 0 };
  const [branches, setBranches] = useState(saved.branches.join(", "));
  const [paths, setPaths] = useState(saved.paths.join(", "));
  const [ignorePaths, setIgnorePaths] = useState(saved.ignore_paths.join(", "));
  const [skipAuthors, setSkipAuthors] = useState((saved.skip_authors ?? []).join(", "));
  const [egressHosts, setEgressHosts] = useState((saved.egress_hosts ?? []).join(", "));
  const [pages, setPages] = useState((saved.checks.pages ?? []).join(", "));
  const [signers, setSigners] = useState((saved.sign_off_people ?? []).map((h) => `@${h}`).join(", "));
  const [widths, setWidths] = useState((saved.checks.widths ?? []).join(", "));
  const [openapi, setOpenapi] = useState(saved.checks.openapi ?? "");
  const [storybook, setStorybook] = useState(saved.checks.storybook ?? "");
  const [storyRuns, setStoryRuns] = useState(saved.checks.story_runs ?? 1);
  const [endpoints, setEndpoints] = useState((saved.checks.endpoints ?? []).join(", "));
  const [routeBudgets, setRouteBudgets] = useState(routeBudgetLines(saved.checks.budget?.routes));
  // Selectors can hold commas: one per line.
  const [hide, setHide] = useState((saved.checks.hide ?? []).join("\n"));
  const [states, setStates] = useState(saved.checks.states?.length ? JSON.stringify(saved.checks.states, null, 2) : "");
  // Each service's sign-in for its flows, as roll answers it (a typed value of its own as "***",
  // which a save sends back to keep it).
  const [logins, setLogins] = useState(Object.keys(saved.checks.logins ?? {}).length ? JSON.stringify(saved.checks.logins, null, 2) : "");
  const [env, setEnv] = useState<[string, string][]>(Object.entries(saved.env));
  // `oauth_callback_paths` as rows of (provider host, app path).
  const [oauthPaths, setOauthPaths] = useState<[string, string][]>(Object.entries(saved.oauth_callback_paths ?? {}));
  // `bypass_issuers` as the switch for GitHub Actions in the project's repos, and other issuers' rows.
  const [ownRepos, setOwnRepos] = useState(() => issuerForm(saved.bypass_issuers).ownRepos);
  const [issuerRows, setIssuerRows] = useState(() => issuerForm(saved.bypass_issuers).rows);
  const issuers = issuerRules(saved.bypass_issuers, ownRepos, issuerRows);
  // A variable being kept in roll secrets (its row), and what keeping it said.
  const [keeping, setKeeping] = useState<number | null>(null);
  const [kept, setKept] = useState<string | null>(null);
  const keepInSecrets = async (i: number, key: string, value: string) => {
    const base = s.secrets.base;
    setKeeping(i);
    setKept(null);
    try {
      const api = secretsApi(projectId);
      try {
        await api.set(base, key, { value, message: "kept from the preview rules" });
      } catch (e) {
        // A protected base takes a change request (as roll secrets' own Find opens one): until it's
        // approved the key isn't there, so the rule keeps its value (a reference would read nothing).
        if (!needsApproval(e)) throw e;
        await api.openRequest(base, { path: "/", message: "kept from the preview rules", ops: [{ op: "set", key, value }] });
        setKept(`${base} is protected: a change request for ${key} waits for approval in roll secrets. Use roll://${base}/${key} here once it's approved.`);
        return;
      }
      setEnv((rows) => rows.map((x, j) => (j === i ? [x[0], `roll://${base}/${key}`] : x)));
      setKept(`${key} is in roll secrets (${base}); Save to use it from there.`);
    } catch (e) {
      setError(`Keeping ${key} in roll secrets: ${errorText(e)}`);
    } finally {
      setKeeping(null);
    }
  };
  // `env_for` as rows of (branch glob, name, value).
  const [perBranch, setPerBranch] = useState<[string, string, string][]>(Object.entries(saved.env_for ?? {}).flatMap(([g, vars]) => Object.entries(vars).map(([k, v]) => [g, k, v] as [string, string, string])));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [suggested, setSuggested] = useState<MaskSuggestions>({ suggestions: [], unread: [] });
  // Read only when asked: reading a parent's columns resets a running database's idle timer.
  const [looking, setLooking] = useState<"no" | "reading" | "done">("no");
  const set = <K extends keyof PreviewSettings>(k: K, v: PreviewSettings[K]) => setS((x) => ({ ...x, [k]: v }));
  // A mask added from a suggestion joins the masks being edited, saved with the rest.
  const addMasks = (resource: string, add: MaskSuggestion[]) =>
    setS((x) => ({ ...x, masking: { ...x.masking, [resource]: { ...x.masking?.[resource], ...Object.fromEntries(add.map((m) => [m.path, m.rule])) } } }));

  // Only a hint: the dialog works the same without it.
  const lookForPersonalData = () => {
    setLooking("reading");
    previewsApi.maskSuggestions(projectId).then(
      (r) => {
        setSuggested(r);
        setLooking("done");
      },
      () => setLooking("done"),
    );
  };

  // Opened on rules with seed.base on: what would stop it now, beside the switch. Only a hint.
  useEffect(() => {
    if (seedBase || !saved.seed?.base) return;
    let open = true;
    previewsApi.seedBase(projectId).then(
      (check) => open && onSeedBase({ check }),
      () => {},
    );
    return () => {
      open = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => setError(null), [s, branches, paths, ignorePaths, skipAuthors, signers, pages, widths, openapi, storybook, endpoints, routeBudgets, states, logins, hide, env, oauthPaths, perBranch, ownRepos, issuerRows]);

  const next: PreviewSettings = {
    ...s,
    branches: words(branches),
    paths: words(paths),
    ignore_paths: words(ignorePaths),
    skip_authors: words(skipAuthors),
    egress_hosts: s.egress === "roll" || (s.egress_forks ?? "roll") === "roll" ? words(egressHosts) : [],
    sign_off_people: words(signers).map((h) => h.replace(/^@/, "").toLowerCase()),
    checks: {
      ...s.checks,
      pages: words(pages),
      widths: words(widths).map(Number),
      openapi: openapi.trim() || null,
      storybook: storybook.trim() || null,
      // One is what's left out.
      ...(storyRuns !== 1 || saved.checks.story_runs ? { story_runs: storyRuns } : {}),
      endpoints: words(endpoints),
      budget: { ...(s.checks.budget ?? { load_ms: 0, bytes: 0 }), routes: parseRouteBudgets(routeBudgets).routes },
      states: parseStates(states),
      // Left out while there are none and were none, so an untouched form changes nothing.
      ...(logins.trim() || saved.checks.logins ? { logins: parseLogins(logins) } : {}),
      hide: hide
        .split("\n")
        .map((x) => x.trim())
        .filter(Boolean),
    },
    bypass_issuers: issuers.rules,
    // Left out while there are none and were none, so an untouched form changes nothing.
    ...(oauthPaths.length || saved.oauth_callback_paths ? { oauth_callback_paths: Object.fromEntries(oauthPaths.filter(([h]) => h.trim()).map(([h, p]) => [h.trim().toLowerCase(), p.trim()])) } : {}),
    env: Object.fromEntries(env.filter(([k]) => k.trim()).map(([k, v]) => [k.trim(), v])),
    env_for: perBranch
      .filter(([g, k]) => g.trim() && k.trim())
      .reduce<Record<string, Record<string, string>>>((m, [g, k, v]) => ({ ...m, [g.trim()]: { ...(m[g.trim()] ?? {}), [k.trim()]: v } }), {}),
  };
  const patch = settingsPatch(saved, next);
  const changed = Object.keys(patch).length > 0;
  const prod = isProduction(s.secrets.base);
  // roll's word on the issuers (or the claims' own), said beside them rather than at the foot.
  const issuersError = error && /bypass_issuers/.test(error) ? error : null;

  const save = async () => {
    const unread = parseRouteBudgets(routeBudgets).bad;
    if (unread.length) {
      setError(`Route budgets: a line is a route then its milliseconds (GET /orders 300); not ${unread.map((l) => `"${l}"`).join(", ")}`);
      return;
    }
    if (issuers.bad.length) {
      setError(`bypass_issuers: claims are name = pattern pairs separated by commas (repository_owner = acme); not ${issuers.bad.map((l) => `"${l}"`).join(", ")}`);
      return;
    }
    // A typo in the JSON fields says so here, not as roll's words about a service named "".
    for (const [label, text] of [["Page states", states], ["Flows' sign-ins", logins]] as const) {
      const bad = jsonProblem(text);
      if (bad) {
        setError(`${label} isn't valid JSON: ${bad}`);
        return;
      }
    }
    setBusy(true);
    setError(null);
    try {
      const now = Date.now();
      const old = sessionsGone(saved, patch, now);
      const [previews, sessions] = await Promise.all([
        goSooner(saved, patch) || endsLinks(saved, patch) ? previewsApi.list({ project: projectId }).catch(() => null) : null,
        old ? previewsApi.projectSessions(projectId, { ...old, limit: 100 }).then((p) => ({ count: p.sessions.length, more: p.next !== null }), () => null) : null,
      ]);
      const loses = askedOnce(losesOf(saved, patch, { previews, sessions }, now));
      if (loses && !(await confirmAction(`${loses.title} ${loses.says}`, { action: loses.action, danger: loses.danger }))) return;
      const rules = await previewsApi.putSettings(projectId, patch);
      onSaved(rules);
      const warned = rules.warnings ?? [];
      onWarnings(warned);
      // Rules saved that still wait on a lasting approval: said with Ask, and the form stays open.
      const needed = (rules.lasting_needed ?? []).map((lasting): RevealAsk => ({ project: projectId, env: lasting.environment, path: "/", lasting }));
      onAsks(needed);
      // A save of the seed or of what its base depends on, with seed.base on: roll says what would
      // stop it, said beside the switch in the form left open on the rules as saved. Nothing to
      // say closes it, as any other save does (the rules say it again when they're opened).
      const asks = rules.seed?.base && (["seed", "resources", "data", "data_at", "masking"] as const).some((k) => k in patch);
      const said = asks
        ? await previewsApi.seedBase(projectId).then(
            (check): SeedBaseSaid | null => (check.stops.length || check.notes.length ? { check, saved: true } : null),
            (e): SeedBaseSaid => ({ error: errorText(e), saved: true }),
          )
        : null;
      if (said) onSeedBase(said);
      else if (!needed.length && !warned.length) onDone();
    } catch (e) {
      // A rule that waits on a lasting approval: what to ask for, beside roll's words.
      const ask = e instanceof ApiError && e.status === 403 ? askOf(`/v1/previews/projects/${encodeURIComponent(projectId)}/settings`, e.body, projectId) : null;
      onAsks(ask?.lasting ? [ask] : []);
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form
      noValidate
      className="space-y-5 text-[13.5px]"
      onSubmit={(e) => {
        e.preventDefault();
        if (changed && !busy) void save();
      }}
    >
      <Toggle label="Previews for this project" note="A change or pull request in its repos gets one when it matches the rules below." checked={s.enabled} onChange={(v) => set("enabled", v)} />

      <SuggestPreview projectId={projectId} />

      <Section title="Which pull requests">
        <Field label="Branches" note="Globs on the pull request's branch, separated by commas. * is every branch.">
          <input value={branches} onChange={(e) => setBranches(e.target.value)} className={`${field} h-8 w-full font-mono text-[13px]`} spellCheck={false} />
        </Field>
        <Toggle label="Draft changes too" checked={s.drafts} onChange={(v) => set("drafts", v)} />
        <Toggle label="Only when asked" note="Only changes with [preview] in their title get one." checked={s.manual} onChange={(v) => set("manual", v)} />
        <Field label="Paths" note="A pull request must touch one of these, gitignore-style (apps/web/, *.ts). Empty is any path.">
          <input value={paths} onChange={(e) => setPaths(e.target.value)} placeholder="any path" className={`${field} h-8 w-full font-mono text-[13px]`} spellCheck={false} />
        </Field>
        <Field label="Ignored paths" note="Touching only these doesn't count (docs/, *.md).">
          <input value={ignorePaths} onChange={(e) => setIgnorePaths(e.target.value)} className={`${field} h-8 w-full font-mono text-[13px]`} spellCheck={false} />
        </Field>
        <Field label="Skipped authors" note="Globs on who opened it (dependabot[bot], *[bot] for every bot account).">
          <input value={skipAuthors} onChange={(e) => setSkipAuthors(e.target.value)} placeholder="nobody" className={`${field} h-8 w-full font-mono text-[13px]`} spellCheck={false} />
        </Field>
        <p className="text-muted">
          A pull request's title overrides these: <span className="font-mono text-[13px]">[skip preview]</span> skips it, <span className="font-mono text-[13px]">[preview]</span> asks for one.
        </p>
      </Section>

      <Section title="Data">
        <DatabaseSource value={s.database ?? null} onChange={(v) => set("database", v)} />
        <Field group label="By default" note="A branch has every row; schema only has the structure and no rows.">
          <Choice value={s.data} options={["branch", "schema"]} onChange={(v) => set("data", v)} labels={{ branch: "Branch", schema: "Schema only" }} />
        </Field>
        {resources.length > 0 && looking !== "done" && (
          <p className="text-[13px] text-muted">
            <button type="button" disabled={looking === "reading"} onClick={lookForPersonalData} className="text-accent hover:underline disabled:opacity-50">
              {looking === "reading" ? "Reading the columns…" : "Look for personal data that isn't masked"}
            </button>{" "}
            <span className="text-subtle">(reads each database's columns; a sleeping one isn't woken)</span>
          </p>
        )}
        {resources.length > 0 && (
          <div className="overflow-hidden rounded-lg border border-line-2">
            {resources.map((r) => {
              const id = resourceKey(r);
              const rule = s.resources[id];
              // Structure-only exists for these; for the rest a `schema` rule is refused.
              const schema = r.kind === "postgres" || r.kind === "nosql" || r.kind === "stream" || r.kind === "queue" || r.kind === "tasks";
              const masks = Object.entries(s.masking?.[id] ?? {})
                .map(([col, f]) => `${col} = ${f}`)
                .join("\n");
              const mode = rule ?? (s.data === "branch" ? "branch" : schema ? "schema" : "skip");
              // Read for every resource, so one switched to "branch" here shows them at once.
              const copies = mode === "branch" || mode === "subset";
              const suggestions = copies ? suggested.suggestions.filter((x) => x.resource === id && !s.masking?.[id]?.[x.path]) : [];
              const unread = copies ? suggested.unread.find((x) => x.resource === id) : undefined;
              // What's masked: the rules but keep, and what looks like people's data with no rule
              // (masked by default, rules or not), known once its columns were looked at.
              const ruled = Object.values(s.masking?.[id] ?? {}).filter((f) => f.trim() !== "keep").length;
              const leftEmpty = !rule && s.data === "branch" && saved.empty?.some((x) => x.resource === id);
              const unmasked = leftEmpty
                ? r.kind === "search"
                  ? "Protected, so previews get an empty one, with no index until the app makes one. Choose Branch to copy it, with what looks like people's data masked."
                  : "Protected, so previews get an empty one. Choose Branch to copy it as it is, unmasked."
                : unmaskedNote(r.kind, mode, looking === "done" && !unread ? ruled + suggestions.length : ruled || null);
              return (
                <div key={id} className="border-t border-line first:border-t-0">
                  <div className="flex items-center gap-2 px-2.5 py-1.5">
                    <span className="min-w-0 flex-1 truncate">
                      {names.get(id) ?? r.ref} <span className="text-[12.5px] text-subtle">{KIND_LABEL[r.kind]}</span>
                    </span>
                    <select
                      aria-label={`${names.get(id) ?? r.ref} in previews`}
                      value={rule ?? ""}
                      onChange={(e) => {
                        const v = e.target.value as ResourceRule | "";
                        const map = { ...s.resources };
                        if (v) map[id] = v;
                        else delete map[id];
                        set("resources", map);
                      }}
                      className={`${field} h-7 text-[13px]`}
                    >
                      <option value="">Default ({leftEmpty ? "empty, it's protected" : s.data === "branch" ? "branch" : schema ? "schema only" : "skipped"})</option>
                      <option value="branch">Branch</option>
                      {schema && <option value="schema">Schema only</option>}
                      {r.kind === "postgres" && <option value="subset">Subset</option>}
                      <option value="skip">Skip</option>
                    </select>
                  </div>
                  {mode === "subset" && (
                    <div className="px-2.5 pb-2">
                      <SubsetField
                        label={`Subset of ${names.get(id) ?? r.ref}`}
                        rule={s.subset?.[id]}
                        onChange={(rule) => {
                          const map = { ...(s.subset ?? {}) };
                          if (rule) map[id] = rule;
                          else delete map[id];
                          set("subset", map);
                        }}
                      />
                      <SubsetSize projectId={projectId} resource={id} name={names.get(id) ?? r.ref} rule={s.subset?.[id]} />
                      <p className="mt-1 text-[12.5px] text-subtle">
                        Its structure, then some of its rows, every foreign key holding: one table per line, schema.table = all, none, a share (5%) or where &lt;condition&gt; (run on the parent as a role that only reads); * = the share of the rest (10%). Every row a kept row references comes too; schema.table = with schema.parent brings a table's rows with the parent's rows they reference (and none of its own): an order's items with the order.
                      </p>
                    </div>
                  )}
                  {r.kind === "postgres" && copies && (
                    <div className="px-2.5 pb-2">
                      <RelationsField
                        label={`Relations of ${names.get(id) ?? r.ref}`}
                        relations={s.relations?.[id]}
                        onChange={(relations) => {
                          const map = { ...(s.relations ?? {}) };
                          if (relations.length) map[id] = relations;
                          else delete map[id];
                          set("relations", map);
                        }}
                      />
                      <p className="mt-1 text-[12.5px] text-subtle">
                        Keys the database doesn't declare (an ORM's, with no foreign key), one per line: schema.table(column) -&gt; schema.table(key). A subset follows each as it follows a foreign key, and a mask on the key is carried to its column, so the two stay equal.
                      </p>
                    </div>
                  )}
                  {unmasked && <p className="px-2.5 pb-1.5 text-[12.5px] text-soft">{unmasked}</p>}
                  {(r.kind === "nosql" || r.kind === "postgres" || r.kind === "search") && (
                    <div className="px-2.5 pb-2">
                      <LinesArea
                        aria-label={`Masked ${r.kind === "search" ? "fields" : "columns"} of ${names.get(id) ?? r.ref}`}
                        key={masks}
                        lines={masks}
                        min={1}
                        placeholder={r.kind === "postgres" ? "public.users.email = email" : r.kind === "search" ? "users.email = email" : "app.users.email = mask_default()"}
                        onBlur={(e) => {
                          const cols: Record<string, string> = {};
                          for (const line of e.target.value.split("\n")) {
                            const [col, ...f] = line.split("=");
                            if (col?.trim() && f.join("=").trim()) cols[col.trim()] = f.join("=").trim();
                          }
                          const map = { ...(s.masking ?? {}) };
                          if (Object.keys(cols).length) map[id] = cols;
                          else delete map[id];
                          set("masking", map);
                        }}
                      />
                      <p className="mt-1 text-[12.5px] text-subtle">
                        {r.kind === "postgres"
                          ? "Rewritten in each preview's branch before anything serves it, one column per line: schema.table.column = null, redact, hash, email or fixed:<value>, or one that reads like the data: name, first_name, last_name, phone, address, street, city, postcode, or format (same length, separators and kinds of character). The same value gets the same output in every preview of the project. Inside a json or jsonb column: schema.table.column.profile.email = a rule (contacts.phone masks every contact's). A column that looks like people's data and has no rule here is masked too, with no rules at all as well: keep leaves one as it is. The parent is untouched."
                          : r.kind === "search"
                            ? "Rewritten in each preview's branch before anything serves it, one field per line: index.field (nested: index.a.b) = redact, remove or email. A field that looks like people's data and has no rule is masked too: keep leaves one as it is. The parent is untouched."
                            : "Masked in previews, one column per line: keyspace.table.column = mask function. A column that looks like people's data and has no rule is masked too: keep leaves one as it is. The parent is untouched."}
                      </p>
                      {suggestions.length > 0 && <MaskHints items={suggestions} onAdd={(add) => addMasks(id, add)} />}
                      {unread && <p className="mt-1.5 text-[12.5px] text-subtle">Mask suggestions: {unread.why}</p>}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
        <Field label="Data as of" note="Branch the data as it was then, where the product keeps history (Postgres, NoSQL, Redis): -24h, -30m, -7d or a time. Empty: now.">
          <input
            value={s.data_at ?? ""}
            onChange={(e) => set("data_at", e.target.value.trim() || null)}
            placeholder="now"
            className={`${field} h-8 w-full font-mono text-[13px]`}
            spellCheck={false}
          />
        </Field>
        <div className="grid grid-cols-2 gap-3">
          <Field label="Reset every" note="Hours; 0 never.">
            <Num value={s.reset_every_hours} onChange={(v) => set("reset_every_hours", v)} />
          </Field>
          <Field label="Most data per preview" note="GiB its branches may own.">
            <Num value={+(s.max_bytes / GIB).toFixed(2)} step="any" onChange={(v) => set("max_bytes", Math.round(v * GIB))} />
          </Field>
        </div>
      </Section>

      <Section title="Lifetime">
        <div className="grid grid-cols-3 gap-3 max-sm:grid-cols-1">
          <Field label="Sleep after" note="Minutes without a request.">
            <Num value={+(s.sleep_after_s / 60).toFixed(1)} step="any" onChange={(v) => set("sleep_after_s", Math.round(v * 60))} />
          </Field>
          <Field label="Delete after" note="Hours without a push or visit.">
            <Num value={s.ttl_hours} onChange={(v) => set("ttl_hours", v)} />
          </Field>
          <Field label="At most" note="Previews at once; more wait.">
            <Num value={s.max_previews} onChange={(v) => set("max_previews", v)} />
          </Field>
        </div>
        <div className="grid grid-cols-2 gap-3 max-sm:grid-cols-1">
          <Field label="Monthly budget" note="USD the project's previews may cost in a month; once reached, new previews wait. 0 is no cap.">
            <Num value={s.max_usd_month ?? 0} step="any" onChange={(v) => set("max_usd_month", v)} />
          </Field>
          <Field
            label="When it's spent"
            note={
              (s.budget_action ?? "notify") === "sleep"
                ? "Running previews go to sleep, and flows, other browsers' runs and warm-ups wait, until the budget is raised or the month ends. Someone who can write the project can still wake one."
                : "The project is told at 80% and 100%; running previews carry on."
            }
          >
            <select
              value={s.budget_action ?? "notify"}
              disabled={!s.max_usd_month}
              onChange={(e) => set("budget_action", e.target.value as "notify" | "sleep")}
              className={`${field} h-8 w-full text-[13px] disabled:opacity-50`}
            >
              <option value="notify">Tell the project</option>
              <option value="sleep">Put previews to sleep</option>
            </select>
          </Field>
        </div>
        <Toggle label="Warm after each push" note="Its services start as soon as a push is deployed, so the pull request's link opens at once." checked={s.warm} onChange={(v) => set("warm", v)} />
        <Toggle label="Run crons on their schedule" note="Off: a preview's crons and scheduled commands are deployed, but their schedule doesn't fire, so a preview nobody looks at runs no jobs and mails no one." checked={!!s.crons} onChange={(v) => set("crons", v)} />
      </Section>

      <Section title="Secrets">
        <Field label="Inherit from" note="The secrets environment a preview's starts from.">
          <input value={s.secrets.base} onChange={(e) => set("secrets", { ...s.secrets, base: e.target.value })} className={`${field} h-8 w-full font-mono text-[13px]`} spellCheck={false} />
        </Field>
        <Toggle
          label="Allow production's secrets"
          note="Off unless you need it. A fork's preview never gets them."
          checked={s.secrets.allow_production}
          onChange={(v) => set("secrets", { ...s.secrets, allow_production: v })}
        />
        {(s.secrets.allow_production || prod) && (
          <p role="alert" className="flex gap-2 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-2 text-[13px] text-danger">
            <AlertTriangle className="mt-px size-3.5 shrink-0" strokeWidth={1.5} />
            {s.secrets.allow_production
              ? "Every preview's code runs with production's secrets: anyone who can push a branch can read them."
              : `"${s.secrets.base}" is production's environment: previews inherit it only if you allow production's secrets.`}
          </p>
        )}
        <Field group label="Variables" note="Every service gets these, over the inherited ones.">
          <div className="space-y-1.5">
            {env.map(([k, v], i) => (
              <div key={i} className="flex gap-1.5">
                <input
                  aria-label="Name"
                  placeholder="NAME"
                  value={k}
                  onChange={(e) => setEnv(env.map((x, j) => (j === i ? [e.target.value.toUpperCase(), x[1]] : x)))}
                  className={`${field} h-8 w-2/5 min-w-0 font-mono text-[13px]`}
                  spellCheck={false}
                />
                <input
                  aria-label="Value"
                  placeholder="value or roll://ENV/KEY"
                  value={v}
                  onChange={(e) => setEnv(env.map((x, j) => (j === i ? [x[0], e.target.value] : x)))}
                  className={`${field} h-8 min-w-0 flex-1 font-mono text-[13px]`}
                  spellCheck={false}
                />
                {/* A credential pasted here would sit in the rules as text: offered a key in the
                    base environment instead, the rule becoming its reference. */}
                {keepable(k, v) && (
                  <button
                    type="button"
                    aria-label={`Keep ${k} in roll secrets`}
                    title={`Keep it in roll secrets (${s.secrets.base}), and use roll://${s.secrets.base}/${k} here`}
                    disabled={keeping === i}
                    onClick={() => void keepInSecrets(i, k.trim(), v)}
                    className="grid size-8 shrink-0 place-items-center rounded-md text-accent hover:bg-fg/[0.05] disabled:opacity-50"
                  >
                    <KeyRound className="size-3.5" strokeWidth={1.5} />
                  </button>
                )}
                <button type="button" aria-label="Remove" onClick={() => setEnv(env.filter((_, j) => j !== i))} className="grid size-8 shrink-0 place-items-center rounded-md text-muted hover:bg-fg/[0.05] hover:text-fg">
                  <X className="size-3.5" />
                </button>
              </div>
            ))}
            <button type="button" onClick={() => setEnv([...env, ["", ""]])} className="flex h-7 items-center gap-1 rounded-md px-1.5 text-[13px] text-muted hover:bg-fg/[0.05] hover:text-fg">
              <Plus className="size-3.5" /> Add a variable
            </button>
            {kept && <p className="text-[13px] text-muted">{kept}</p>}
          </div>
        </Field>
        <Field group label="Per branch" note="For previews of branches a glob matches (feat/payments-*), over the variables above.">
          <div className="space-y-1.5">
            {perBranch.map(([g, k, v], i) => (
              <div key={i} className="flex gap-1.5">
                <input
                  aria-label="Branches"
                  placeholder="feat/*"
                  value={g}
                  onChange={(e) => setPerBranch(perBranch.map((x, j) => (j === i ? [e.target.value, x[1], x[2]] : x)))}
                  className={`${field} h-8 w-1/4 min-w-0 font-mono text-[13px]`}
                  spellCheck={false}
                />
                <input
                  aria-label="Name"
                  placeholder="NAME"
                  value={k}
                  onChange={(e) => setPerBranch(perBranch.map((x, j) => (j === i ? [x[0], e.target.value.toUpperCase(), x[2]] : x)))}
                  className={`${field} h-8 w-1/4 min-w-0 font-mono text-[13px]`}
                  spellCheck={false}
                />
                <input
                  aria-label="Value"
                  placeholder="value"
                  value={v}
                  onChange={(e) => setPerBranch(perBranch.map((x, j) => (j === i ? [x[0], x[1], e.target.value] : x)))}
                  className={`${field} h-8 min-w-0 flex-1 font-mono text-[13px]`}
                  spellCheck={false}
                />
                <button type="button" aria-label="Remove" onClick={() => setPerBranch(perBranch.filter((_, j) => j !== i))} className="grid size-8 shrink-0 place-items-center rounded-md text-muted hover:bg-fg/[0.05] hover:text-fg">
                  <X className="size-3.5" />
                </button>
              </div>
            ))}
            <button type="button" onClick={() => setPerBranch([...perBranch, ["", "", ""]])} className="flex h-7 items-center gap-1 rounded-md px-1.5 text-[13px] text-muted hover:bg-fg/[0.05] hover:text-fg">
              <Plus className="size-3.5" /> Add one for a branch
            </button>
          </div>
        </Field>
      </Section>

      <Section title="Seed, release and teardown">
        <Job
          label="Seed"
          note="Runs once on a preview's fresh data, before its services start: anonymise rows, load fixtures."
          job={s.seed}
          placeholder={["postgres:18-alpine", 'psql "$DATABASE_URL" -f seed/anonymise.sql']}
          onChange={(j) => set("seed", j)}
        />
        <SeedBase
          seed={s.seed}
          onChange={(j) => set("seed", j)}
          said={seedBase}
          name={(id) => {
            const r = resources.find((x) => resourceKey(x) === id);
            return r ? `${names.get(id) ?? r.ref} (${KIND_LABEL[r.kind]})` : id;
          }}
        />
        <Job
          label="Release"
          note="Runs at each new head of the pull request, before its services deploy: migrations. The schema it leaves is compared with the parent's."
          job={s.release ?? null}
          placeholder={["node:22", "npm ci && npm run migrate"]}
          onChange={(j) => set("release", j)}
        />
        {s.release && (
          <Toggle
            label="Rehearse when queued"
            note="When a pull request is queued to land, its release runs once more on fresh branches of the parents as they are now (masked as the rules say): a preview's data may be days old."
            checked={s.rehearse_when_queued ?? false}
            onChange={(v) => set("rehearse_when_queued", v)}
          />
        )}
        {s.release && (
          <Field group label="Release checks" note="Check: the release is rehearsed on today's data at every head of a pull request, beside main's code on its migrated data. Required: also keeps it from landing in roll until both pass at its head.">
            <Choice value={s.release_checks ?? "off"} options={["off", "check", "required"]} onChange={(v) => set("release_checks", v)} labels={{ off: "Off", check: "At every head", required: "Required to land" }} />
          </Field>
        )}
        <Job
          label="Teardown"
          note="Runs once when a preview goes, before its services and branches: remove what its code made outside roll (test webhooks, OAuth redirect URIs). A failure is logged; the preview goes anyway."
          job={s.teardown ?? null}
          placeholder={["node:22", "node scripts/unregister-webhooks.js"]}
          onChange={(j) => set("teardown", j)}
        />
      </Section>

      <Section title="Who can open them">
        <Field
          group
          label="Access"
          note="Previews run on branches of real data. A private link answers only to the link roll hands out; signed in to roll lets in only people who can open this project, who sign in on the way. Share links work with either."
        >
          <Choice
            value={s.access}
            options={["link", "team", "public"]}
            onChange={(v) => set("access", v)}
            labels={{ link: "Private link", team: "Signed in to roll", public: "Anyone with the URL" }}
          />
        </Field>
        {s.access !== "public" && <Bypass projectId={projectId} />}
        {s.access !== "public" && (
          <TrustedCi own={ownRepos} onOwn={setOwnRepos} rows={issuerRows} onRows={setIssuerRows} error={issuersError} />
        )}
        <Hooks projectId={projectId} />
        {saved.oauth_redirect_uri && <OauthCallback uri={saved.oauth_redirect_uri} />}
        <Field label="Your app's OAuth callback" note="Where roll hands a provider's answer on, on the preview's own host, for a provider not listed below. Empty: Auth.js's /api/auth/callback/<provider> for Google, GitHub, Microsoft, GitLab, Discord and other well-known ones; Google's for the rest.">
          <input
            value={s.oauth_callback_path ?? ""}
            onChange={(e) => set("oauth_callback_path", e.target.value.trim() || null)}
            placeholder="/api/auth/callback/google"
            className={`${field} h-8 w-full font-mono text-[13px]`}
            spellCheck={false}
          />
        </Field>
        <OauthPaths rows={oauthPaths} onRows={setOauthPaths} />
        <Field group label="Mail" note="Previews run on copies of production's people. Caught: their services send mail to roll, where it's listed on the preview and goes no further (mail providers' API keys are removed).">
          <Choice value={s.mail ?? "catch"} options={["catch", "deliver"]} onChange={(v) => set("mail", v)} labels={{ catch: "Caught by roll", deliver: "Delivered" }} />
        </Field>
        <Field group label="Traces" note="Its services get the OpenTelemetry SDK's variables, so an app with an SDK sends its spans to the preview: listed under Requests on its sheet, masked as its logs are, kept a few hours.">
          <Choice value={s.traces ? "on" : "off"} options={["off", "on"]} onChange={(v) => set("traces", v === "on")} labels={{ off: "Off", on: "On" }} />
        </Field>
        <Field group label="Reaches" note="What a preview's code may call. Roll only: its services run on a network of their own that reaches roll's products (its branches) and nothing on the internet, so a webhook or a live payment API can't be called from a change.">
          <Choice value={s.egress ?? "open"} options={["open", "roll"]} onChange={(v) => set("egress", v)} labels={{ open: "Anything", roll: "Roll only" }} />
        </Field>
        {(s.egress ?? "open") === "open" && (
          <Field group label="A fork's preview reaches" note="A pull request from a fork runs only once a writer approves its head, but an approval is to run the code, not a read of what it sends out. Roll only by default: it can't post the preview's values anywhere unless you open it.">
            <Choice value={s.egress_forks ?? "roll"} options={["roll", "open"]} onChange={(v) => set("egress_forks", v)} labels={{ roll: "Roll only", open: "Anything" }} />
          </Field>
        )}
        <Field group label="A fork's preview's data" note="A pull request from a fork runs only once a writer approves its head, and masks hide only the columns you named. Structure only by default: its branches have your tables without their rows (Redis, buckets and search are left out).">
          <Choice value={s.data_forks ?? "schema"} options={["schema", "same"]} onChange={(v) => set("data_forks", v)} labels={{ schema: "Structure only", same: "Same as yours" }} />
        </Field>
        {(s.egress === "roll" || (s.egress_forks ?? "roll") === "roll") && (
          <Field group label="Allowed outside hosts" note="With roll only (for every preview, or a fork's), the hosts outside roll its code may still reach, through a proxy that refuses anything else (api.stripe.com, or *.sentry.io for its subdomains). What it refused is in the preview's activity.">
            <input value={egressHosts} onChange={(e) => setEgressHosts(e.target.value)} placeholder="api.stripe.com, *.sentry.io" className={`${field} h-8 w-full font-mono text-[13px]`} spellCheck={false} />
          </Field>
        )}
      </Section>

      <Section title="GitHub pull requests">
        <Toggle label="A comment with the URLs and cost" checked={s.github.comment} onChange={(v) => set("github", { ...s.github, comment: v })} />
        <Toggle label="A commit status (roll/preview)" checked={s.github.status} onChange={(v) => set("github", { ...s.github, status: v })} />
        <Toggle label="A deployment" checked={s.github.deployment} onChange={(v) => set("github", { ...s.github, deployment: v })} />
        <Toggle label="A feedback button on its pages" note="For people who open it through roll: a note pinned to the page posts on the change." checked={s.feedback} onChange={(v) => set("feedback", v)} />
        <Toggle label="Mail about notes" note="A new note to the change's author; a reply or a resolve to the note's. Never to whoever wrote it, nor to a share link's guests." checked={s.note_mail !== false} onChange={(v) => set("note_mail", v)} />
        <Toggle
          label="Keep sessions where something went wrong"
          note="A team member's last minute on a page that hit an error, a failed request or a rage click (and a few samples), kept sealed for the project's members, the page telling them so. Only people signed in to roll on team access; never a share link's guest or a fork's unapproved code. Turning it off deletes them."
          checked={!!s.sessions?.on}
          onChange={(v) => set("sessions", { on: v, days: s.sessions?.days ?? 3 })}
        />
        <Toggle
          label="Keep what canvases draw in replays"
          note="A note's replay and a kept session show each canvas as small pictures of it. Off, a canvas plays as an empty box: a signature pad or a chart of someone's data stays theirs."
          checked={!!s.replay_canvas}
          onChange={(v) => set("replay_canvas", v)}
        />
        {s.sessions?.on && (
          <Field label="Keep them for" group>
            <Choice value={String(s.sessions.days)} options={["1", "3", "7", "14"]} onChange={(v) => set("sessions", { on: true, days: Number(v) })} labels={{ "1": "1 day", "3": "3 days", "7": "7 days", "14": "14 days" }} />
          </Field>
        )}
      </Section>

      <Section title="Screenshots and checks">
        <Toggle label="A screenshot of each push" note="The first service's page at desktop and phone widths, timed and checked for errors and accessibility, in roll and the pull request." checked={!!s.checks.screenshot} onChange={(v) => set("checks", { ...s.checks, screenshot: v })} />
        {s.checks.screenshot && (
          <Toggle
            label="Compare each pull request with the default branch (roll keeps a preview of it)"
            checked={s.checks.baseline !== false}
            onChange={(v) => set("checks", { ...s.checks, baseline: v })}
          />
        )}
        {s.checks.screenshot && (
          <Field group label="Visual review" note="A pull request whose pages differ from the default branch's waits for someone to accept it, at each push (the roll/visual status); required also keeps it from landing in roll.">
            <Choice
              value={s.visual_review ?? "off"}
              options={["off", "check", "required"]}
              onChange={(v) => set("visual_review", v)}
              labels={{ off: "Off", check: "A check", required: "Required to land" }}
            />
          </Field>
        )}
        <Field label="Route budgets" note="A route (a trace's root span name) and its p50 in ms, one a line: over it, a route counts as a regression whatever main's does (needs traces).">
          <textarea
            value={routeBudgets}
            onChange={(e) => setRouteBudgets(e.target.value)}
            placeholder={"GET /orders 300\nPOST /checkout 800"}
            rows={3}
            className={`${field} w-full py-1.5 font-mono text-[13px]`}
            spellCheck={false}
          />
        </Field>
        <Field
          group
          label="Regressions against main"
          note="A pull request whose routes are slower than on the default branch's preview, or whose output has errors that one doesn't, fails the roll/regressions status until they're gone or someone accepts them (routes need traces); required also keeps it from landing in roll."
        >
          <Choice value={s.regressions ?? "off"} options={["off", "check", "required"]} onChange={(v) => set("regressions", v)} labels={{ off: "Off", check: "A check", required: "Required to land" }} />
        </Field>
        <Toggle
          label="Try risky pull requests against main"
          note="When roll doesn't call a pull request low risk, it asks its preview and the default branch's for the same recent requests, once at each push, and says which answers differ. It never blocks a landing."
          checked={s.replay_auto ?? true}
          onChange={(v) => set("replay_auto", v)}
        />
        <Field
          group
          label="Production's browser checks"
          note="roll apps runs a service's production browser checks once on each preview head. A check posts the roll/browser-checks status (pending while they run, failing while one fails); required also keeps the pull request from landing in roll until they pass."
        >
          <Choice value={s.browser_checks ?? "report"} options={["report", "check", "required"]} onChange={(v) => set("browser_checks", v)} labels={{ report: "Shown", check: "A check", required: "Required to land" }} />
        </Field>
        <Field
          group
          label="Open notes"
          note="Notes left on a pull request's preview, the team's and guests' alike. A check posts the roll/notes status, pending while any is open; required also keeps the pull request from landing in roll until every one is resolved."
        >
          <Choice value={s.notes ?? "off"} options={["off", "check", "required"]} onChange={(v) => set("notes", v)} labels={{ off: "Off", check: "A check", required: "Required to land" }} />
        </Field>
        <Field
          group
          label="Sign-off"
          note="The people you name sign off on a pull request's preview as a whole, at each push: each is mailed once it's up and signs off in roll, never its author. A check posts the roll/sign-off status, pending until every one asked has; required also keeps the pull request from landing in roll until then. A pull request adds people with @roll preview sign-off @handle."
        >
          <Choice value={s.sign_off ?? "off"} options={["off", "check", "required"]} onChange={(v) => set("sign_off", v)} labels={{ off: "Off", check: "A check", required: "Required to land" }} />
        </Field>
        {(s.sign_off ?? "off") !== "off" && (
          <Field label="Who signs off" note="Members of this project who can open its previews, by handle (up to 10).">
            <input value={signers} onChange={(e) => setSigners(e.target.value)} placeholder="@ada, @bob" aria-label="Who signs off" className={`${field} h-8 w-full font-mono text-[13px]`} spellCheck={false} />
          </Field>
        )}
        {s.checks.screenshot && (
          <Field label="Other pages" note="Taken with / at each push and compared the same way (up to 10: /pricing, or another service's, admin:/users).">
            <input value={pages} onChange={(e) => setPages(e.target.value)} placeholder="/ only" className={`${field} h-8 w-full font-mono text-[13px]`} spellCheck={false} />
          </Field>
        )}
        {s.checks.screenshot && (
          <Field label="More widths" note="The first page at these widths too, each compared and reviewed like a page (up to 3: 768 for a tablet, 1920).">
            <input value={widths} onChange={(e) => setWidths(e.target.value)} placeholder="desktop and phone only" className={`${field} h-8 w-full font-mono text-[13px]`} spellCheck={false} />
          </Field>
        )}
        {s.checks.screenshot && (
          <Field label="Endpoints" note="GET paths of the first service's, timed on the preview's data (the median of 10) and compared with main's: up to 5.">
            <input value={endpoints} onChange={(e) => setEndpoints(e.target.value)} placeholder="/api/users, /api/orders" className={`${field} h-8 w-full font-mono text-[13px]`} spellCheck={false} />
          </Field>
        )}
        {s.checks.screenshot && (
          <Field label="API document" note="A path of the first service's serving its OpenAPI document as JSON: its operations are compared with main's, a removed one named as breaking.">
            <input value={openapi} onChange={(e) => setOpenapi(e.target.value)} placeholder="/openapi.json" className={`${field} h-8 w-full font-mono text-[13px]`} spellCheck={false} />
          </Field>
        )}
        {s.checks.screenshot && (
          <Field label="Storybook" note="The service that serves the preview's Storybook, and its path when not /: each story (up to 40) is taken alone, compared with main's and reviewed like a page.">
            <input value={storybook} onChange={(e) => setStorybook(e.target.value)} placeholder="web:/storybook/" className={`${field} h-8 w-full font-mono text-[13px]`} spellCheck={false} />
          </Field>
        )}
        {s.checks.screenshot && storybook.trim() && (
          <Field label="Story runs" note="How many screenshot containers take the stories side by side, each up to 40, the pull request's touched stories first: 1 to 4. Each is billed as a browser run.">
            <select value={storyRuns} onChange={(e) => setStoryRuns(Number(e.target.value))} className={`${field} h-8 w-24 text-[13px]`}>
              {[1, 2, 3, 4].map((n) => (
                <option key={n} value={n}>
                  {n} · {n * 40}
                </option>
              ))}
            </select>
          </Field>
        )}
        {s.checks.screenshot && (
          <div className="grid grid-cols-2 gap-3">
            <Field label="Speed budget (ms)" note="Over it, roll/speed fails. 0 is no limit.">
              <Num value={s.checks.budget?.load_ms ?? 0} onChange={(v) => set("checks", { ...s.checks, budget: { ...budget, load_ms: v } })} />
            </Field>
            <Field label="Size budget (KB)" note="The first page and what it loads.">
              <Num value={Math.round(budget.bytes / 1024)} onChange={(v) => set("checks", { ...s.checks, budget: { ...budget, bytes: v * 1024 } })} />
            </Field>
            <Field label="LCP budget (ms)" note="Largest contentful paint; Core Web Vitals call up to 2500 good.">
              <Num value={budget.lcp_ms ?? 0} onChange={(v) => set("checks", { ...s.checks, budget: { ...budget, lcp_ms: v } })} />
            </Field>
            <Field label="Layout shift budget" note="Cumulative layout shift; up to 0.1 is good.">
              <Num value={budget.cls ?? 0} step="any" onChange={(v) => set("checks", { ...s.checks, budget: { ...budget, cls: v } })} />
            </Field>
          </div>
        )}
        {s.checks.screenshot && (
          <Field label="Visual threshold (%)" note="A page counts as changed for the visual review only past this share of its pixels (up to 50). 0: any change counts.">
            <Num value={s.checks.visual_threshold ?? 0} step="any" onChange={(v) => set("checks", { ...s.checks, visual_threshold: Math.min(v, 50) })} />
          </Field>
        )}
        {s.checks.screenshot && (
          <Field group label="Other browsers" note="The first page in Firefox and WebKit too (and WebKit at a phone's size, mobile Safari's engine), each compared with main's in that browser and reviewed like a page.">
            <div className="flex gap-4">
              {(["firefox", "webkit", "webkit-phone"] as const).map((b) => (
                <label key={b} className="flex min-h-6 items-center gap-1.5 text-[13px] text-soft">
                  <input
                    type="checkbox"
                    checked={(s.checks.browsers ?? []).includes(b)}
                    onChange={(e) => set("checks", { ...s.checks, browsers: e.target.checked ? [...(s.checks.browsers ?? []).filter((x) => x !== b), b] : (s.checks.browsers ?? []).filter((x) => x !== b) })}
                  />
                  {b === "firefox" ? "Firefox" : b === "webkit" ? "WebKit" : "WebKit at a phone's size"}
                </label>
              ))}
            </div>
          </Field>
        )}
        {s.checks.screenshot && (
          <Field label="Page states" note="Pages reached by a few steps (a cart open, a dialog), each screenshotted and reviewed like a page: a JSON list of {name, page, steps}, steps {click: selector}, {type: [selector, text]}, {press: key} or {wait: ms}. Up to 3.">
            <textarea value={states} onChange={(e) => setStates(e.target.value)} rows={3} placeholder='[{"name": "cart", "page": "/", "steps": [{"click": "#open-cart"}]}]' className={`${field} w-full py-1.5 font-mono text-[13px]`} spellCheck={false} />
          </Field>
        )}
        {s.checks.screenshot && <Flows projectId={projectId} signIns={saved.checks} />}
        {s.checks.screenshot && (
          <Field
            label="Flows' sign-ins"
            note={`Each service's flows sign in first with its own (an admin or an API service), by the service's name: a JSON object of {page, steps}, as a page state's. A typed text may be $NAME, a variable of the preview's; any other is kept sealed and shown as "***", which saving keeps. Never on a fork's preview. The first service's flows use the screenshots' sign-in where they have none here.`}
          >
            <textarea aria-label="Flows' sign-ins" value={logins} onChange={(e) => setLogins(e.target.value)} rows={3} placeholder='{"admin": {"page": "/login", "steps": [{"type": ["#email", "$ADMIN_EMAIL"]}, {"type": ["#password", "$ADMIN_PASSWORD"]}, {"press": "Enter"}]}}' className={`${field} w-full py-1.5 font-mono text-[13px]`} spellCheck={false} />
          </Field>
        )}
        {s.checks.screenshot && (
          <Field group label="Flows in other browsers" note="Each flow replayed in Firefox and WebKit too, or in WebKit at a phone's size, each browser in runs of its own on fresh copies of the data, its checkpoints compared with main's in that browser and size. The runs go side by side with Chromium's, so a browser adds little time; each run's containers are charged. At a phone's size a step on what only a desktop shows fails, saying so.">
            <div className="flex flex-wrap gap-x-4 gap-y-1">
              {(["firefox", "webkit", "webkit-phone"] as const).map((b) => (
                <label key={b} className="flex min-h-6 items-center gap-1.5 text-[13px] text-soft">
                  <input
                    type="checkbox"
                    checked={(s.checks.flow_browsers ?? []).includes(b)}
                    onChange={(e) => set("checks", { ...s.checks, flow_browsers: e.target.checked ? [...(s.checks.flow_browsers ?? []).filter((x) => x !== b), b] : (s.checks.flow_browsers ?? []).filter((x) => x !== b) })}
                  />
                  {b === "firefox" ? "Firefox" : b === "webkit" ? "WebKit" : "WebKit, phone"}
                </label>
              ))}
            </div>
          </Field>
        )}
        {s.checks.screenshot && (
          <Field label="Hidden in screenshots" note="CSS selectors blanked before each screenshot (a clock, an ad), one per line; animations always stop first.">
            <textarea value={hide} onChange={(e) => setHide(e.target.value)} rows={2} placeholder=".clock" className={`${field} w-full py-1.5 font-mono text-[13px]`} spellCheck={false} />
          </Field>
        )}
      </Section>

      <LastingAsks page={projectId} asks={asks} />
      {warnings.length > 0 && (
        <div role="status" className="rounded-lg border border-line-2 px-3 py-2 text-[13px] break-words text-soft">
          Saved.
          {warnings.map((w) => (
            <p key={w}>{w}</p>
          ))}
        </div>
      )}
      {error && !issuersError && <p className="rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-[13px] text-danger">{error}</p>}
      <div className="flex justify-end gap-2">
        <button type="button" onClick={onDone} className="h-8 rounded-lg px-3 text-[13.5px] text-muted hover:bg-fg/[0.05] hover:text-fg">
          Cancel
        </button>
        <button type="submit" disabled={!changed || busy} className="h-8 rounded-lg bg-fg px-3.5 text-[13.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40">
          {busy ? "Saving…" : "Save"}
        </button>
      </div>
    </form>
  );
}

/** Columns that look like people's data and have no mask yet, each with the rule that fits it. */
function MaskHints({ items, onAdd }: { items: MaskSuggestion[]; onAdd: (add: MaskSuggestion[]) => void }) {
  const [all, setAll] = useState(false);
  const shown = all ? items : items.slice(0, 5);
  const add = "flex h-6 shrink-0 items-center gap-1 rounded-md px-1.5 text-[12.5px] text-accent hover:bg-fg/[0.05]";
  return (
    <div className="mt-2 rounded-md border border-line px-2 py-1.5">
      <div className="flex items-center gap-2">
        <p className="min-w-0 flex-1 text-[12.5px] text-muted">These look like personal data and aren't masked</p>
        {items.length > 1 && (
          <button type="button" onClick={() => onAdd(items)} className={add}>
            Add all
          </button>
        )}
      </div>
      <ul className="mt-0.5">
        {shown.map((x) => (
          <li key={x.path} className="flex items-center gap-2">
            <span className="min-w-0 flex-1 truncate text-[12.5px] text-subtle" title={`${x.path}: ${x.why}${x.carries?.length ? `, carried to ${x.carries.join(", ")}` : ""}`}>
              <span className="font-mono text-soft">{x.path}</span> · {x.why} · <span className="font-mono">{x.rule}</span>
              {x.carries?.length ? <> · carried to <span className="font-mono">{x.carries.join(", ")}</span></> : null}
            </span>
            <button type="button" aria-label={`Add mask ${x.path} = ${x.rule}`} onClick={() => onAdd([x])} className={add}>
              <Plus className="size-3.5" strokeWidth={1.5} /> Add mask
            </button>
          </li>
        ))}
      </ul>
      {items.length > shown.length && (
        <button type="button" onClick={() => setAll(true)} className="mt-0.5 h-6 rounded-md px-1 text-[12.5px] text-muted hover:text-fg">
          {items.length - shown.length} more
        </button>
      )}
    </div>
  );
}

/** Where a preview's database comes from: roll's Postgres, or a branch of the project's own Neon project per preview. */
function DatabaseSource({ value, onChange }: { value: PreviewDatabase | null; onChange: (v: PreviewDatabase | null) => void }) {
  const neon = value ?? { provider: "neon" as const, project: "", key: "" };
  const edit = (patch: Partial<PreviewDatabase>) => onChange({ ...neon, ...patch });
  return (
    <>
      <Field group label="Database" note={value ? "Each preview gets a branch of your Neon project, its connection string as DATABASE_URL, deleted with the preview. Masks can't run on it." : "Branches of the Postgres databases on the canvas."}>
        <Choice value={value ? "neon" : "roll"} options={["roll", "neon"]} labels={{ roll: "roll", neon: "Neon" }} onChange={(v) => onChange(v === "neon" ? neon : null)} />
      </Field>
      {value && (
        <div className="grid grid-cols-2 gap-3">
          <Field label="Neon project" note="Its id, from the project's settings.">
            <input value={neon.project} onChange={(e) => edit({ project: e.target.value.trim() })} placeholder="wispy-pond-12345678" className={`${field} h-8 w-full font-mono text-[13px]`} spellCheck={false} />
          </Field>
          <Field label="Parent branch" note="A branch id (br-…). Empty: the default branch.">
            <input
              value={neon.parent ?? ""}
              onChange={(e) => edit({ parent: e.target.value.trim() || undefined })}
              placeholder="default branch"
              className={`${field} h-8 w-full font-mono text-[13px]`}
              spellCheck={false}
            />
          </Field>
          <div className="col-span-2">
            <Field label="API key" note="A key in roll secrets, read by roll only to make and delete branches: never given to the preview's code.">
              <input value={neon.key} onChange={(e) => edit({ key: e.target.value.trim() })} placeholder="roll://development/NEON_API_KEY" className={`${field} h-8 w-full font-mono text-[13px]`} spellCheck={false} />
            </Field>
          </div>
        </div>
      )}
    </>
  );
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="space-y-3 border-t border-line pt-4">
      <h3 className="text-[13px] font-medium text-subtle">{title}</h3>
      {children}
    </section>
  );
}

/** A labelled field; `group` for one that holds several controls (a label would click the first). */
/** A seed or release command: its image and command, empty for none. */
function Job({ label, note, job, placeholder, onChange }: { label: string; note: string; job: PreviewJob | null; placeholder: [string, string]; onChange: (j: PreviewJob | null) => void }) {
  const change = (patch: Partial<PreviewJob>) => {
    const next = { ...(job ?? { image: "", run: "" }), ...patch };
    onChange(next.image || next.run ? next : null);
  };
  return (
    <div className="grid gap-2">
      <Field label={`${label} image`} note={note}>
        <input value={job?.image ?? ""} placeholder={placeholder[0]} onChange={(e) => change({ image: e.target.value })} className={`${field} h-8 w-full font-mono text-[13px]`} spellCheck={false} />
      </Field>
      <Field label={`${label} command`} note="sh -c in the pull request's tree, with the branches' DATABASE_URL, REDIS_URL and the rest.">
        <input value={job?.run ?? ""} placeholder={placeholder[1]} onChange={(e) => change({ run: e.target.value })} className={`${field} h-8 w-full font-mono text-[13px]`} spellCheck={false} />
      </Field>
    </div>
  );
}

/** The project's bypass secret for CI (acts at once, not on Save): shown once when made. */
function Bypass({ projectId }: { projectId: string }) {
  const [state, setState] = useState<PreviewBypass | null>(null);
  const [secret, setSecret] = useShownOnce<string>("the new secret");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    let live = true;
    previewsApi.bypass(projectId).then((b) => live && setState(b), (e) => live && setError(errorText(e)));
    return () => {
      live = false;
    };
  }, [projectId]);
  const act = async (f: () => Promise<PreviewBypass>) => {
    setBusy(true);
    setError(null);
    try {
      const { secret, ...now } = await f();
      setState(now);
      setSecret(secret ?? undefined, { name: "The new secret for CI", end: () => previewsApi.deleteBypass(projectId).then(() => setState({ enabled: false, created_at: null, header: now.header })) });
      setCopied(false);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const header = state?.header ?? "x-roll-preview-bypass";
  const rotate = async () => {
    if (state?.enabled && !(await confirmAction("Make a new secret for CI? The old one stops at once, so tests can't open private previews until CI has the new one.", { action: "Make a new one", danger: false }))) return;
    await act(() => previewsApi.rotateBypass(projectId));
  };
  const remove = async () => {
    if (!(await confirmAction("Remove the secret for CI? Tests that send it can't open private previews any more.", { action: "Remove", danger: true }))) return;
    await act(async () => (await previewsApi.deleteBypass(projectId), { enabled: false, created_at: null, header }));
  };
  const btn = "h-7 rounded-md border border-line-2 px-2.5 text-[13px] text-muted transition-colors hover:text-fg disabled:opacity-50";
  return (
    <Field group label="Automation" note={`End-to-end tests in CI send this secret as the ${header} header to open private previews. Keep it in your CI's secrets.`}>
      {secret ? (
        <span className="flex items-center gap-2">
          <code className={`${field} flex h-8 min-w-0 flex-1 items-center break-all font-mono text-[13px]`}>{secret}</code>
          <button
            type="button"
            className={btn}
            onClick={() => copyPlain(secret).then(() => setCopied(true), () => setCopied(false))}
          >
            {copied ? "Copied" : "Copy"}
          </button>
        </span>
      ) : (
        <span className="flex items-center gap-2 text-[13px] text-muted">
          {state === null ? "…" : state.enabled ? (state.made_by ? `A secret is set, made by ${state.made_by}.` : "A secret is set.") : "No secret."}
          <button type="button" disabled={busy || state === null} className={btn} onClick={() => void rotate()}>
            {state?.enabled ? "Rotate" : "Create a secret"}
          </button>
          {state?.enabled && (
            <button
              type="button"
              disabled={busy}
              className={btn}
              onClick={() => void remove()}
            >
              Remove
            </button>
          )}
        </span>
      )}
      {secret && <span className="mt-1 block text-[12.5px] text-subtle">Shown only now; the previous secret stopped working.</span>}
      {error && <span role="alert" className="mt-1 block text-[12.5px] text-danger">{error}</span>}
    </Field>
  );
}

/** What a GitHub Actions job needs to open the previews with its own token. */
const GITHUB_WORKFLOW = `permissions:
  id-token: write   # the job may ask GitHub for its OIDC token
# with @roll/previews (asks for the token and again before it expires),
# not published yet, install it from ${sourceOf("packages/previews")}:
#   bypass(page, baseURL, { oidc: true })
# or by hand, sent as the x-roll-preview-oidc header:
steps:
  - run: |
      ROLL_PREVIEW_OIDC=$(curl -sfH "Authorization: bearer $ACTIONS_ID_TOKEN_REQUEST_TOKEN" \\
        "$ACTIONS_ID_TOKEN_REQUEST_URL&audience=${PREVIEW_OIDC_AUDIENCE}" | jq -r .value)
      echo "::add-mask::$ROLL_PREVIEW_OIDC"`;

const MAX_ISSUERS = 5;

/** CI's own OIDC tokens in place of the secret (`bypass_issuers`, saved with the rules). */
function TrustedCi({ own, onOwn, rows, onRows, error }: { own: boolean; onOwn: (v: boolean) => void; rows: IssuerRow[]; onRows: (r: IssuerRow[]) => void; error: string | null }) {
  const [copied, setCopied] = useState(false);
  const edit = (i: number, patch: Partial<IssuerRow>) => onRows(rows.map((r, j) => (j === i ? { ...r, ...patch } : r)));
  const github = own || rows.some((r) => r.issuer.trim() === GITHUB_ACTIONS_ISSUER);
  const input = `${field} h-8 min-w-0 font-mono text-[13px]`;
  return (
    <Field group label="CI's own token" note="A job opens private previews with the short-lived OIDC token its CI signs for it, sent as the x-roll-preview-oidc header: nothing long-lived kept in CI. The secret keeps working beside it. Never a fork's preview.">
      <div className="space-y-2">
        <Toggle label="GitHub Actions in this project's repos" note="Each preview opens to its own repo's jobs only (its GitHub mirror); a repo that doesn't mirror GitHub opens to none." checked={own} onChange={onOwn} />
        {rows.map((r, i) => (
          <div key={i} className="space-y-1.5 rounded-lg border border-line-2 p-2">
            <div className="flex gap-1.5">
              <input aria-label="Issuer" placeholder="https://gitlab.com" value={r.issuer} onChange={(e) => edit(i, { issuer: e.target.value })} className={`${input} flex-1`} spellCheck={false} />
              <button type="button" aria-label="Remove the issuer" onClick={() => onRows(rows.filter((_, j) => j !== i))} className="grid size-8 shrink-0 place-items-center rounded-md text-muted hover:bg-fg/[0.05] hover:text-fg">
                <X className="size-3.5" strokeWidth={1.5} />
              </button>
            </div>
            <div className="grid grid-cols-3 gap-1.5 max-sm:grid-cols-1">
              <input aria-label="Audience" placeholder={PREVIEW_OIDC_AUDIENCE} value={r.audience} onChange={(e) => edit(i, { audience: e.target.value })} className={input} spellCheck={false} />
              <input aria-label="Subject" placeholder="project_path:acme/web:*" value={r.subject} onChange={(e) => edit(i, { subject: e.target.value })} className={input} spellCheck={false} />
              <input aria-label="Claims" placeholder="ref = main" value={r.claims} onChange={(e) => edit(i, { claims: e.target.value })} className={input} spellCheck={false} />
            </div>
          </div>
        ))}
        {rows.length + (own ? 1 : 0) < MAX_ISSUERS && (
          <button
            type="button"
            onClick={() => onRows([...rows, { issuer: "", audience: PREVIEW_OIDC_AUDIENCE, subject: "", claims: "" }])}
            className="flex h-7 items-center gap-1 rounded-md px-1.5 text-[13px] text-muted hover:bg-fg/[0.05] hover:text-fg"
          >
            <Plus className="size-3.5" strokeWidth={1.5} /> Other issuer
          </button>
        )}
        {rows.length > 0 && <p className="text-[12.5px] text-subtle">Its URL (the token's iss), audience (aud), subject (sub, or a pattern with *, naming one tenant of a shared issuer) and other claims to match, as name = pattern pairs.</p>}
        {error && <p role="alert" className="rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-2 text-[13px] text-danger">{error}</p>}
        {github && (
          <div className="rounded-lg border border-line-2">
            <div className="flex items-center gap-2 border-b border-line px-2.5 py-1">
              <span className="min-w-0 flex-1 text-[12.5px] text-muted">The workflow</span>
              <button type="button" className="h-6 rounded-md px-1.5 text-[12.5px] text-muted hover:text-fg" onClick={() => copyPlain(GITHUB_WORKFLOW).then(() => setCopied(true), () => setCopied(false))}>
                {copied ? "Copied" : "Copy"}
              </button>
            </div>
            <pre className="overflow-x-auto px-2.5 py-2 font-mono text-[12.5px] leading-relaxed text-soft">{GITHUB_WORKFLOW}</pre>
          </div>
        )}
      </div>
    </Field>
  );
}

/** Deploy hooks (act at once, not on Save): a URL a headless CMS calls on publish, shown once when made. */
function Hooks({ projectId }: { projectId: string }) {
  const [hooks, setHooks] = useState<PreviewHook[] | null>(null);
  const [made, setMade] = useShownOnce<{ id: string; url: string }>("the hook's address");
  const [name, setName] = useState("");
  const [globs, setGlobs] = useState("*");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    let live = true;
    previewsApi.hooks(projectId).then((h) => live && setHooks(h.hooks), (e) => live && setError(errorText(e)));
    return () => {
      live = false;
    };
  }, [projectId]);
  const act = async (f: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await f();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const create = () =>
    act(async () => {
      const r = await previewsApi.createHook(projectId, name.trim(), words(globs));
      setHooks((h) => [...(h ?? []), r.hook]);
      setMade({ id: r.hook.id, url: new URL(r.path, ROLL_API).toString() }, {
        name: `The deploy hook ${r.hook.name}`,
        unseen: "its address",
        end: () => previewsApi.deleteHook(projectId, r.hook.id).then(() => setHooks((all) => (all ?? []).filter((x) => x.id !== r.hook.id))),
      });
      setCopied(false);
      setName("");
    });
  const btn = "h-7 rounded-md border border-line-2 px-2.5 text-[13px] text-muted transition-colors hover:text-fg disabled:opacity-50";
  return (
    <Field group label="Deploy hooks" note="A headless CMS calls one when content is published: the project's previews of those branches build again at their heads, at most once a minute.">
      {hooks?.length ? (
        <ul className="mb-2 divide-y divide-line rounded-md border border-line-2">
          {hooks.map((h) => (
            <li key={h.id} className="flex items-center gap-2 px-2.5 py-1.5 text-[13px]">
              <span title={h.name} className="min-w-0 truncate font-medium">{h.name}</span>
              <span className="min-w-0 truncate font-mono text-[12.5px] text-muted">{h.branches.join(", ")}</span>
              <span className="ml-auto shrink-0 text-[12.5px] text-subtle">
                {h.made_by ? `by ${h.made_by} · ` : ""}
                {h.fired_at ? `ran ${new Date(h.fired_at).toLocaleString()}` : "not run yet"}
              </span>
              <button
                type="button"
                disabled={busy}
                className={btn}
                aria-label={`Delete the deploy hook ${h.name}`}
                onClick={async () => {
                  if (!(await confirmAction(`Delete the deploy hook ${h.name}? Its address stops working for good, so what calls it doesn't build previews any more.`, { action: "Delete", danger: true }))) return;
                  void act(async () => {
                    await previewsApi.deleteHook(projectId, h.id);
                    setHooks((all) => (all ?? []).filter((x) => x.id !== h.id));
                    if (made?.id === h.id) setMade(undefined);
                  });
                }}
              >
                Delete
              </button>
            </li>
          ))}
        </ul>
      ) : null}
      {made && (
        <span className="mb-2 flex items-center gap-2">
          <code title={made.url} className={`${field} flex h-8 min-w-0 flex-1 items-center truncate font-mono text-[13px]`}>{made.url}</code>
          <button type="button" className={btn} onClick={() => copyPlain(made.url).then(() => setCopied(true), () => setCopied(false))}>
            {copied ? "Copied" : "Copy"}
          </button>
        </span>
      )}
      {made && <span className="mb-2 block text-[12.5px] text-subtle">Shown only now: POST to it from the CMS's publish webhook. Anyone with it can rebuild these previews.</span>}
      <span className="flex items-center gap-2" onKeyDown={enterSubmits(!busy && hooks !== null && !!name.trim() && words(globs).length > 0, () => void create())}>
        <input value={name} onChange={(e) => setName(e.target.value)} placeholder="Name (Contentful)" aria-label="Deploy hook name" className={`${field} h-8 min-w-0 flex-1 text-[13px]`} />
        <input value={globs} onChange={(e) => setGlobs(e.target.value)} aria-label="Deploy hook branches" className={`${field} h-8 w-40 font-mono text-[13px]`} spellCheck={false} />
        <button type="button" disabled={busy || hooks === null || !name.trim() || !words(globs).length} className={btn} onClick={create}>
          Make a hook
        </button>
      </span>
      {error && <span role="alert" className="mt-1 block text-[12.5px] text-danger">{error}</span>}
    </Field>
  );
}

/** A setting: one control's label around it, or (`group`) several controls' own labels named
 *  together. A label around labels names every control inside it after the whole field. */
/** The project's stable OAuth redirect URI (docs/previews.md, "OAuth callbacks"), to register once with the provider. */
function OauthCallback({ uri }: { uri: string }) {
  const [copied, setCopied] = useState(false);
  return (
    <Field group label="OAuth sign-in" note="Add this redirect URI to your OAuth app once (Google, GitHub, any provider). Trusted previews get it as ROLL_OAUTH_REDIRECT_URI: use it as your app's redirect URI.">
      <span className="flex items-center gap-2">
        <code className={`${field} flex h-8 min-w-0 flex-1 items-center break-all font-mono text-[13px]`}>{uri}</code>
        <button
          type="button"
          className="h-7 rounded-md border border-line-2 px-2.5 text-[13px] text-muted transition-colors hover:text-fg"
          onClick={() => copyPlain(uri).then(() => setCopied(true), () => setCopied(false))}
        >
          {copied ? "Copied" : "Copy"}
        </button>
      </span>
    </Field>
  );
}

/** `oauth_callback_paths`: a provider's authorize host → the app's path for its answer. */
function OauthPaths({ rows, onRows }: { rows: [string, string][]; onRows: (r: [string, string][]) => void }) {
  const input = `${field} h-8 min-w-0 flex-1 font-mono text-[13px]`;
  const edit = (i: number, at: 0 | 1, v: string) => onRows(rows.map((r, j) => (j === i ? (at === 0 ? [v, r[1]] : [r[0], v]) : r)));
  return (
    <Field group label="By provider" note="A single-page app signs in the same way by sending the browser to /_roll/oauth/start?to=<authorize URL> on its own host (a provider listed here or a well-known one).">
      <div className="space-y-1.5">
        {rows.map(([host, path], i) => (
          <div key={i} className="flex items-center gap-1.5">
            <input aria-label="Provider host" placeholder="github.com" value={host} onChange={(e) => edit(i, 0, e.target.value)} className={input} spellCheck={false} />
            <span aria-hidden className="text-[13px] text-subtle">→</span>
            <input aria-label="App path" placeholder="/auth/github/callback" value={path} onChange={(e) => edit(i, 1, e.target.value)} className={input} spellCheck={false} />
            <button type="button" aria-label="Remove" onClick={() => onRows(rows.filter((_, j) => j !== i))} className="grid size-8 shrink-0 place-items-center rounded-md text-muted hover:bg-fg/[0.05] hover:text-fg">
              <X className="size-3.5" strokeWidth={1.5} />
            </button>
          </div>
        ))}
        <button type="button" onClick={() => onRows([...rows, ["", ""]])} className="flex h-7 items-center gap-1 rounded-md px-1.5 text-[13px] text-muted hover:bg-fg/[0.05] hover:text-fg">
          <Plus className="size-3.5" strokeWidth={1.5} /> Add a provider
        </button>
      </div>
    </Field>
  );
}

function Field({ label, note, group, children }: { label: string; note?: string; group?: boolean; children: ReactNode }) {
  const id = useId();
  const Tag = group ? "div" : "label";
  return (
    <Tag className="block" {...(group ? { role: "group", "aria-labelledby": id } : {})}>
      <span id={id} className="mb-1 block text-[13px] font-medium">{label}</span>
      {children}
      {note && <span className="mt-1 block text-[12.5px] text-subtle">{note}</span>}
    </Tag>
  );
}

function Num({ value, onChange, step = 1 }: { value: number; onChange: (v: number) => void; step?: number | "any" }) {
  return (
    <input
      type="number"
      min={0}
      step={step}
      value={Number.isFinite(value) ? value : 0}
      onChange={(e) => onChange(e.target.value === "" ? 0 : Number(e.target.value))}
      className={`${field} h-8 w-full font-mono text-[13px] tabular-nums`}
    />
  );
}

function Toggle({ label, note, checked, onChange }: { label: string; note?: string; checked: boolean; onChange: (v: boolean) => void }) {
  return (
    <label className="flex cursor-pointer items-start gap-3">
      <span className="min-w-0 flex-1">
        <span className="block text-[13.5px] font-medium">{label}</span>
        {note && <span className="block text-[12.5px] text-subtle">{note}</span>}
      </span>
      <Switch checked={checked} onChange={onChange} />
    </label>
  );
}

function Choice<T extends string>({ value, options, labels, onChange }: { value: T; options: T[]; labels: Record<T, string>; onChange: (v: T) => void }) {
  return (
    <span role="radiogroup" className="inline-flex rounded-lg border border-line-2 bg-canvas p-0.5">
      {options.map((o) => (
        <button
          key={o}
          type="button"
          role="radio"
          aria-checked={value === o}
          onClick={() => onChange(o)}
          className={`h-7 rounded-md px-2.5 text-[13px] transition-colors ${value === o ? "bg-panel-3 text-fg" : "text-muted hover:text-fg"}`}
        >
          {labels[o]}
        </button>
      ))}
    </span>
  );
}

/** A textarea of lines taken in on blur, remounted (`key`) on the lines read back. Its height
 *  follows what's typed, so taking it in doesn't grow it under the pointer: the click that blurred
 *  it (Estimate its size, just below) lands where it was aimed. */
function LinesArea({ lines, min, ...rest }: { lines: string; min: number } & Omit<TextareaHTMLAttributes<HTMLTextAreaElement>, "defaultValue" | "rows">) {
  const height = (text: string) => Math.max(min, text.split("\n").length);
  const [rows, setRows] = useState(() => height(lines));
  return (
    <textarea
      {...rest}
      defaultValue={lines}
      rows={rows}
      onInput={(e) => setRows(height(e.currentTarget.value))}
      className={`${field} w-full resize-y py-1.5 font-mono text-[12.5px]`}
      spellCheck={false}
    />
  );
}

/** A resource's relations, one per line. A line that isn't one is said back and the text kept as typed: nothing
 *  is taken in until every line reads. */
function RelationsField({ label, relations, onChange }: { label: string; relations: Relation[] | undefined; onChange: (relations: Relation[]) => void }) {
  const [bad, setBad] = useState<string[]>([]);
  const badId = useId();
  const lines = relationLines(relations);
  return (
    <>
      <LinesArea
        aria-label={label}
        aria-invalid={bad.length > 0 || undefined}
        aria-describedby={bad.length > 0 ? badId : undefined}
        key={lines}
        lines={lines}
        min={1}
        placeholder="public.orders(user_id) -> public.users(id)"
        onBlur={(e) => {
          const read = parseRelations(e.target.value);
          setBad(read.bad);
          if (!read.bad.length) onChange(read.relations);
        }}
      />
      {bad.length > 0 && (
        <p id={badId} role="alert" className="mt-1 text-[12.5px] text-danger">
          Not taken in: a line is schema.table(column, …) -&gt; schema.table(column, …); not {bad.map((l) => `"${l}"`).join(", ")}.
        </p>
      )}
    </>
  );
}

/** A resource's subset rules, one per line. A line that isn't a rule is said back and the text
 *  kept as typed: nothing is taken in until every line reads. */
function SubsetField({ label, rule, onChange }: { label: string; rule: SubsetRule | undefined; onChange: (rule: SubsetRule | null) => void }) {
  const [bad, setBad] = useState<string[]>([]);
  const badId = useId();
  const lines = subsetLines(rule);
  return (
    <>
      <LinesArea
        aria-label={label}
        aria-invalid={bad.length > 0 || undefined}
        aria-describedby={bad.length > 0 ? badId : undefined}
        key={lines}
        lines={lines}
        min={2}
        placeholder={"* = 10%\npublic.countries = all\npublic.orders = where placed > now() - interval '30 days'\npublic.order_items = with public.orders"}
        onBlur={(e) => {
          const read = parseSubset(e.target.value);
          setBad(read.bad);
          if (!read.bad.length) onChange(read.rule);
        }}
      />
      {bad.length > 0 && (
        <p id={badId} role="alert" className="mt-1 text-[12.5px] text-danger">
          Not taken in: a line is schema.table = all, none, a share (5%), where &lt;condition&gt; or with &lt;parent&gt;; not {bad.map((l) => `"${l}"`).join(", ")}.
        </p>
      )}
    </>
  );
}

/** What a subset would keep under the rules as they stand here (saved or not), from the parent's
 *  statistics: read only when asked, as the mask suggestions are (it plans each `where` on the
 *  parent). Rules changed since clear it. */
function SubsetSize({ projectId, resource, name, rule }: { projectId: string; resource: string; name: string; rule: SubsetRule | undefined }) {
  const [read, setRead] = useState<{ estimate?: SubsetEstimate; error?: string } | "reading" | null>(null);
  const rules = JSON.stringify(rule ?? null);
  useEffect(() => setRead(null), [rules]);
  const estimate = () => {
    setRead("reading");
    previewsApi.subsetEstimate(projectId, resource, rule).then(
      (e) => setRead({ estimate: e }),
      // A 409 is the parent asleep or its statistics slow, said by its row's name (roll's text names its ref).
      (e) =>
        setRead({
          error:
            e instanceof ApiError && e.status === 409
              ? /asleep/.test(e.message)
                ? `${name} is asleep: open it to estimate, since reading its statistics would wake it.`
                : `${name}'s statistics weren't read in time: try again in a moment.`
              : errorText(e),
        }),
    );
  };
  const e = read && read !== "reading" ? read.estimate : undefined;
  return (
    <div className="mt-1 text-[12.5px]">
      <button type="button" disabled={read === "reading"} onClick={estimate} className="text-accent hover:underline disabled:opacity-50">
        {read === "reading" ? "Reading its statistics…" : e ? "Estimate again" : "Estimate its size"}
      </button>{" "}
      <span className="text-subtle">(from its statistics, never its rows; a sleeping database isn't woken)</span>
      {read && read !== "reading" && read.error && <p className="mt-1 text-soft">{read.error}</p>}
      {e && (
        <div className="mt-1 space-y-1">
          <p className="text-soft">{subsetEstimateLine(e)}</p>
          {(e.over_cap || e.over_deadline) && (
            <p role="status" className="flex gap-1.5 text-soft">
              <AlertTriangle className="mt-px size-3.5 shrink-0" strokeWidth={1.5} />
              {e.over_cap
                ? "Likely over the cap, where the subset stops: give its tables smaller shares or cheaper rules, or branch it."
                : "Likely past the deadline, where the subset stops: give its tables smaller shares, or index the keys it follows down."}
            </p>
          )}
          <table className="w-full font-mono text-[12.5px] text-muted">
            <tbody>
              {e.tables.filter((t) => t.kept > 0).slice(0, 8).map((t) => (
                <tr key={t.table}>
                  <td className="truncate pr-2">{t.table}</td>
                  <td className="text-right tabular-nums">{t.kept.toLocaleString("en-US")}</td>
                  <td className="pl-2 text-subtle">{t.whole ? "whole" : t.own === null ? "its where unknown" : `of ${t.rows.toLocaleString("en-US")}`}</td>
                </tr>
              ))}
            </tbody>
          </table>
          {e.warnings.map((w) => (
            <p key={w} className="text-subtle">{w}</p>
          ))}
        </div>
      )}
    </div>
  );
}
