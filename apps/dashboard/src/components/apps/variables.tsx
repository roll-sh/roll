import { ClipboardPaste, Copy, Eye, EyeOff, FileText, KeyRound, Link2, Lock, LockOpen, Plus, Rocket, RotateCw, Server, Trash2, Undo2 } from "lucide-react";
import { useCallback, useEffect, useMemo, useState } from "react";
import { appsApi, describePending, parseEnv, toEnv, VARIABLE_NAME, type Environment, type Link, type LinkKind, type VariableSource, type Variables } from "@/lib/apps-api";
import { KIND_LABEL, resourceKey, type ResourceView } from "@/lib/workspace-resources";
import { useWorkspace } from "@/lib/workspace-store";
import { btn, Connecting, input, LoadError, panel, primary } from "../ui";
import { looksSecret } from "@/lib/secret-names";
import { needsApproval, secretsApi } from "@/lib/secrets-api";
import type { RefCatalog } from "@/lib/var-refs";
import { RefInput } from "./ref-input";
import { message, SureButton, type Runner } from "./shared";
import { LINKABLE } from "@/lib/linkable";
import { useDraft, useLeaveGuard } from "@/lib/drafts";

const SOURCE_LABEL: Record<VariableSource, string> = { service: "service", secret: "secret", link: "link", roll: "roll", reference: "reference" };
const SOURCE_TONE: Record<VariableSource, string> = {
  service: "border-line-2 text-muted",
  secret: "border-line-2 text-fg",
  link: "border-accent/40 text-accent",
  roll: "border-line text-subtle",
  reference: "border-line-2 text-muted",
};

/**
 * Workspace kinds a service can link to, by their link kind: databases give their URLs, a bucket,
 * a stream and a search cluster credentials of their own (a search key has data access only), a
 * NoSQL database its login, another service its URLs.
 */
export { LINKABLE };

/** `sealSet`: the seal was chosen by hand (a secret-looking name no longer decides it). */
type Edit = { name: string; value: string; seal?: boolean; sealSet?: boolean };

/**
 * The environment's variables (masked; Reveal asks for the values), edited in place and saved in
 * one PATCH, then the links to the project's databases that add their own.
 */
export function VariablesTab({
  service,
  project,
  env,
  envs = [],
  runner,
  onRedeploy,
}: {
  service: string;
  project: string;
  env: Environment;
  /** The service's other environments, to copy variables from. */
  envs?: string[];
  runner: Runner;
  onRedeploy: () => void;
}) {
  const [vars, setVars] = useState<Variables | null>(null);
  // What a reference can name, read the first time one is typed.
  const [catalog, setCatalog] = useState<RefCatalog | null>(null);
  const [wanted, setWanted] = useState(false);
  useEffect(() => {
    if (!wanted) return;
    let live = true;
    void (async () => {
      const others = (await appsApi.services(project).catch(() => [])).filter((s) => s.id !== service);
      const services = await Promise.all(
        others.map(async (s) => ({ name: s.name, vars: await appsApi.variables(s.id, env.name).then((v) => v.vars.map((x) => x.name), () => [] as string[]) })),
      );
      if (live) setCatalog({ own: (vars?.vars ?? []).map((v) => v.name), services });
    })();
    return () => {
      live = false;
    };
  }, [wanted, project, service, env.name]); // eslint-disable-line react-hooks/exhaustive-deps
  const [values, setValues] = useState<Record<string, string> | null>(null);
  const [error, setError] = useState<string | null>(null);
  // What's staged and not saved outlives a tab or environment switch (lib/drafts.ts).
  const draft = `variables:${service}:${env.name}`;
  const [edits, setEdits] = useDraft<Record<string, string>>(`${draft}:edits`, () => ({}));
  const [removed, setRemoved] = useDraft<Set<string>>(`${draft}:removed`, () => new Set());
  // Existing variables to seal at Save: for good, so staged until then.
  const [sealing, setSealing] = useDraft<Set<string>>(`${draft}:sealing`, () => new Set());
  // A variable being kept as a file (or put back): its name and the path typed.
  const [filing, setFiling] = useState<{ name: string; path: string } | null>(null);
  const keepAsFile = async (name: string, path: string | null) => {
    const v = await runner.run("file", () => appsApi.setVariables(service, env.name, { files: { [name]: path } }));
    if (v) {
      setVars(v);
      setFiling(null);
    }
  };
  // Only for its instances, never a build's steps: from the next deploy.
  const runtimeOnly = async (name: string, on: boolean) => {
    const v = await runner.run("runtime", () => appsApi.setVariables(service, env.name, { runtime_only: { [name]: on } }));
    if (v) setVars(v);
  };
  const [added, setAdded] = useDraft<Edit[]>(`${draft}:added`, () => []);
  const [pasting, setPasting] = useDraft(`${draft}:pasting`, () => false);
  const [pasted, setPasted] = useDraft(`${draft}:pasted`, () => "");
  const parsed = useMemo(() => parseEnv(pasted), [pasted]);
  // Railway's raw editor: the environment's own variables as one `.env` text, saved as the
  // difference (a line gone is unset). Sealed ones aren't in it and stay.
  const [raw, setRaw] = useState<{ base: Record<string, string>; text: string } | null>(null);
  const rawParsed = useMemo(() => (raw ? parseEnv(raw.text) : null), [raw]);

  /** Stage `set` for review: an existing service variable becomes an edit, a new name a row. */
  const stage = (set: Record<string, string>) => {
    const have = new Set((vars?.vars ?? []).filter((v) => v.source === "service" || v.source === "reference").map((v) => v.name));
    setEdits((e) => ({ ...e, ...Object.fromEntries(Object.entries(set).filter(([k]) => have.has(k))) }));
    setAdded((a) => [...a.filter((x) => !(x.name in set)), ...Object.entries(set).filter(([k]) => !have.has(k)).map(([name, value]) => ({ name, value, seal: looksSecret(name) }))]);
  };
  const copyFrom = async (from: string) => {
    // Reading another environment's values is a reveal there: the gate decides it as one.
    const v = await runner.run("copy", () => appsApi.reveal(service, from));
    if (v) stage(v);
  };

  const load = useCallback(async () => {
    try {
      setVars(await appsApi.variables(service, env.name));
      setError(null);
    } catch (e) {
      setError(message(e));
    }
  }, [service, env.name]);
  // What's staged stays (lib/drafts.ts, keyed by service and environment): this tab remounts on
  // every tab or environment switch, and a reload here wiped the edits #2320 meant to keep.
  useEffect(() => {
    setValues(null);
    void load();
  }, [load]);

  const editRaw = async () => {
    if (raw) return setRaw(null);
    // The list as it is now (another person may have changed it), then the values.
    const fresh = await runner.run("reveal", () => appsApi.variables(service, env.name));
    if (!fresh) return;
    setVars(fresh);
    const own = fresh.vars.filter((v) => (v.source === "service" || v.source === "reference") && !v.sealed);
    const v = own.some((x) => !x.reference) ? await runner.run("reveal", () => appsApi.reveal(service, env.name)) : {};
    if (!v) return;
    // Only what both answers have: one sealed or removed in between isn't in the text.
    const base = Object.fromEntries(own.filter((x) => x.reference !== undefined || Object.hasOwn(v, x.name)).map((x) => [x.name, x.reference ?? v[x.name]]));
    setRaw({ base, text: toEnv(base) });
  };
  const saveRaw = async () => {
    if (!raw || !rawParsed || rawParsed.errors.length) return;
    const set = Object.fromEntries(Object.entries(rawParsed.vars).filter(([k, v]) => !Object.hasOwn(raw.base, k) || raw.base[k] !== v));
    const unset = Object.keys(raw.base).filter((k) => !Object.hasOwn(rawParsed.vars, k));
    const out = await runner.run("variables", () => appsApi.setVariables(service, env.name, { set, unset }));
    if (out) {
      setVars(out);
      setRaw(null);
      setValues(null);
    }
  };

  /** A secret-looking variable into roll secrets (its own folder, `/services/<id>`: no other
   *  service gets it), leaving a `roll://` reference to it in its place. */
  const moveToSecrets = async (name: string) => {
    const out = await runner.run(`move:${name}`, async () => {
      const value = (await appsApi.reveal(service, env.name))[name];
      if (value === undefined) throw new Error(`${name}'s value can't be read here, so it can't be moved`);
      const path = `/services/${service}`;
      const s = secretsApi(project);
      const body = { value, message: `moved from roll apps ${service}` };
      // Its folder is made by the write.
      try {
        await s.set(env.name, name, body, path);
      } catch (e) {
        if (needsApproval(e)) throw new Error(`${env.name}'s secrets change only through an approved request: add ${name} there, then set this variable to roll://${env.name}${path}/${name}`);
        throw e;
      }
      try {
        return await appsApi.setVariables(service, env.name, { set: { [name]: `roll://${env.name}${path}/${name}` } });
      } catch (e) {
        throw new Error(`${name} is in roll secrets now, but the variable here still holds its value: ${message(e)}. Set it to roll://${env.name}${path}/${name}`);
      }
    });
    if (out) {
      setVars(out);
      setValues(null);
    }
  };

  // Where the variables live: roll apps' own until they move into the service's roll secrets
  // folder, which a deploy someone starts does too.
  const store = vars?.store;
  const folder = store?.folder ?? `/services/${service}`;
  const inFolder = store?.state === "moved" || store?.state === "folder";
  const [moveNote, setMoveNote] = useState<string | null>(null);
  const moveAll = async () => {
    const out = await runner.run("move", () => appsApi.moveVariables(service, env.name));
    if (!out) return;
    const kept = (out.kept ?? []).map((k) => k.name);
    setMoveNote(
      out.state === "requested"
        ? (out.message ?? `Waiting for roll secrets' change request ${out.request}.`)
        : `${out.moved?.length ? `${out.moved.join(", ")} moved into ${folder}.` : `New variables go into ${folder}.`}${kept.length ? ` Kept in roll apps: ${kept.join(", ")}.` : ""}${out.links_refused ? ` Links stay in roll apps: ${out.links_refused}` : ""}`,
    );
    setValues(null);
    await load();
  };

  const reveal = async () => {
    if (values) return setValues(null);
    const v = await runner.run("reveal", () => appsApi.reveal(service, env.name));
    if (v) setValues(v);
  };

  const badNew = added.filter((a) => a.name && !VARIABLE_NAME.test(a.name)).length > 0;
  const toSeal = [...[...sealing].filter((n) => !removed.has(n)), ...added.filter((a) => a.name && a.seal).map((a) => a.name)];
  const dirty = Object.keys(edits).length > 0 || removed.size > 0 || added.some((a) => a.name) || sealing.size > 0;
  useLeaveGuard(dirty || pasted.trim() !== "");
  const discard = () => {
    setEdits({});
    setRemoved(new Set());
    setSealing(new Set());
    setAdded([]);
  };
  const save = async () => {
    const set: Record<string, string> = { ...edits };
    for (const a of added) if (a.name) set[a.name] = a.value;
    const out = await runner.run("variables", () => appsApi.setVariables(service, env.name, { set, unset: [...removed], seal: toSeal }));
    if (out) {
      setVars(out);
      discard();
      setValues(null);
    }
  };
  const toggle = (set: (f: (s: Set<string>) => Set<string>) => void, name: string) =>
    set((r) => {
      const n = new Set(r);
      if (n.has(name)) n.delete(name);
      else n.add(name);
      return n;
    });

  return (
    <div className="space-y-6">

      <section className={panel}>
        <div className="flex min-h-14 flex-wrap items-center justify-between gap-3 border-b border-line px-5 py-3">
          <h2 className="text-[15px] font-medium">Variables</h2>
          <div className="flex flex-wrap gap-2">
            {envs.length > 0 && (
              <label className={`${btn} relative`} title="Stage another environment's variables here (review, then Save)">
                <Copy className="size-3.5" /> Copy from
                <select
                  value=""
                  onChange={(e) => e.target.value && void copyFrom(e.target.value)}
                  disabled={runner.busy !== null}
                  className="absolute inset-0 cursor-pointer opacity-0"
                  aria-label="Copy variables from another environment"
                >
                  <option value="">Copy from…</option>
                  {envs.map((e) => (
                    <option key={e} value={e}>
                      {e}
                    </option>
                  ))}
                </select>
              </label>
            )}
            <button className={btn} onClick={() => setPasting((p) => !p)} aria-pressed={pasting}>
              <ClipboardPaste className="size-3.5" /> Paste .env
            </button>
            <button className={btn} onClick={editRaw} aria-pressed={!!raw} disabled={runner.busy !== null || !vars || dirty} title="Edit the environment's own variables as one .env text">
              <FileText className="size-3.5" /> {raw ? "Back to the list" : "Edit as .env"}
            </button>
            <button className={btn} onClick={reveal} disabled={runner.busy !== null || !vars?.vars.length}>
              {values ? <EyeOff className="size-3.5" /> : <Eye className="size-3.5" />}
              {values ? "Hide" : "Reveal"}
            </button>
            <button className={btn} onClick={() => setAdded((a) => [...a, { name: "", value: "" }])}>
              <Plus className="size-3.5" /> Add
            </button>
          </div>
        </div>
        {pasting && (
          <div className="rise space-y-2 border-b border-line px-5 py-4">
            <textarea
              value={pasted}
              onChange={(e) => setPasted(e.target.value)}
              placeholder={"DATABASE_URL=postgres://…\nexport API_KEY='…'"}
              rows={5}
              spellCheck={false}
              className={`${input} w-full font-mono text-[12px]`}
              aria-label=".env text"
            />
            <div className="flex items-center justify-between gap-3">
              <span className={`text-[12px] ${parsed.errors.length ? "text-danger" : "text-subtle"}`}>
                {parsed.errors.length ? `Lines ${parsed.errors.join(", ")} aren't KEY=value, or open a quote that never closes.` : `${Object.keys(parsed.vars).length} variables, staged for review before Save.`}
              </span>
              <button
                className={primary}
                disabled={!Object.keys(parsed.vars).length || parsed.errors.length > 0}
                onClick={() => {
                  stage(parsed.vars);
                  setPasted("");
                  setPasting(false);
                }}
              >
                Stage
              </button>
            </div>
          </div>
        )}
        {store && (store.available || store.state !== "apps") && (
          <div className="flex flex-wrap items-center justify-between gap-3 border-b border-line px-5 py-2.5 text-[12px]">
            <span className="flex min-w-0 items-center gap-2 text-muted">
              <KeyRound className="size-3.5 shrink-0" strokeWidth={1.5} />
              {inFolder ? (
                <span className="min-w-0">
                  In roll secrets: <span className="font-mono text-fg" title={`${env.name}'s ${folder}, this service's own folder`}>{folder}</span>, over {env.name}&apos;s <span className="font-mono">/</span>
                  {store.state === "moved" && <span className="text-subtle"> · roll apps keeps its copies until the next deploy</span>}
                </span>
              ) : store.state === "requested" ? (
                <span className="min-w-0">Moving into <span className="font-mono text-fg">{folder}</span> waits for roll secrets&apos; change request <span className="font-mono">{store.request}</span></span>
              ) : (
                <span className="min-w-0">roll apps&apos; own. They can live in roll secrets, in <span className="font-mono text-fg">{folder}</span>: a deploy you start moves them too.</span>
              )}
            </span>
            {store.state === "apps" && (
              <button className={btn} disabled={runner.busy !== null} onClick={() => void moveAll()} title="Write them into this service's own roll secrets folder as you (one change of yours; a request where approval is needed)">
                {runner.busy === "move" ? <span className="shimmer">Moving…</span> : "Move to roll secrets"}
              </button>
            )}
          </div>
        )}
        {moveNote && <p className="border-b border-line px-5 py-2.5 text-[12px] text-muted">{moveNote}</p>}
        {error && <p className="px-5 py-4 text-[13px] text-danger">{error}</p>}
        {!vars && !error && <div className="px-5 py-4 text-[13px] text-subtle"><Connecting shape="lines" rows={2} label="Loading…" /></div>}
        {vars && raw && rawParsed && (
          <div className="rise space-y-2 px-5 py-4">
            <textarea
              value={raw.text}
              onChange={(e) => setRaw({ ...raw, text: e.target.value })}
              rows={Math.min(24, Math.max(6, raw.text.split("\n").length + 1))}
              spellCheck={false}
              className={`${input} w-full font-mono text-[12px]`}
              aria-label="The environment's variables as .env text"
            />
            <div className="flex flex-wrap items-center justify-between gap-3">
              <span className={`text-[12px] ${rawParsed.errors.length ? "text-danger" : "text-subtle"}`}>
                {rawParsed.errors.length
                  ? `Lines ${rawParsed.errors.join(", ")} aren't KEY=value, or open a quote that never closes.`
                  : `A line removed is unset. Links, secrets and roll's own aren't here${vars.vars.some((v) => v.sealed) ? "; sealed ones aren't either, and stay" : ""}.`}
              </span>
              <div className="flex gap-2">
                <button className={btn} onClick={() => setRaw(null)}>
                  Cancel
                </button>
                <button className={primary} disabled={runner.busy !== null || rawParsed.errors.length > 0 || toEnv(rawParsed.vars) === toEnv(raw.base)} onClick={saveRaw}>
                  {runner.busy === "variables" ? <span className="shimmer">Saving…</span> : "Save"}
                </button>
              </div>
            </div>
          </div>
        )}
        {vars && !raw && (
          <ul className="divide-y divide-line">
            {vars.vars.length === 0 && added.length === 0 && <li className="px-5 py-4 text-[13px] text-muted">No variables yet. roll sets PORT and ROLL_* on every deploy.</li>}
            {vars.vars.map((v) => {
              // A reference is its own variable: edited as its template, never as what it resolves to.
              const own = v.source === "service" || v.source === "reference";
              // One in the service's folder is edited here too: the change goes there, as you.
              const mine = v.source === "secret" && !!v.path && v.path === folder;
              const editable = own || mine;
              const gone = removed.has(v.name);
              const editing = v.name in edits;
              return (
                <li key={v.name} className={`flex flex-wrap items-center gap-3 px-5 py-2.5 ${gone ? "opacity-50" : ""}`}>
                  <span title={v.name} className={`w-56 max-w-full truncate font-mono text-[12px] ${gone ? "line-through" : ""}`}>{v.name}</span>
                  <span className={`rounded border px-1.5 font-mono text-[10.5px] ${SOURCE_TONE[v.source]}`}>{SOURCE_LABEL[v.source]}</span>
                  {v.path && (
                    <span className="font-mono text-[10.5px] text-subtle" title={v.path === "/" ? `${env.name}'s secrets, every service's` : `${v.path}: this service's own folder, over ${env.name}'s /`}>
                      {v.path === "/" ? "/" : "service folder"}
                    </span>
                  )}
                  {v.sealed && (
                    <span className="inline-flex items-center gap-1 text-[11px] text-subtle" title="Sealed: the app runs with it, nothing shows it again">
                      <Lock className="size-3.5" strokeWidth={1.5} /> sealed
                    </span>
                  )}
                  {v.runtime_only && (
                    <span className="inline-flex items-center gap-1 text-[11px] text-subtle" title="Only its instances get it: no build step can read it">
                      <Server className="size-3.5" strokeWidth={1.5} /> runtime only
                    </span>
                  )}
                  {v.file && (
                    <span className="inline-flex max-w-full items-center gap-1 truncate font-mono text-[11px] text-subtle" title="Kept as a file in its instances, not in their environment">
                      <FileText className="size-3.5 shrink-0" strokeWidth={1.5} /> {v.file}
                    </span>
                  )}
                  {editing ? (
                    <RefInput
                      autoFocus
                      placeholder={v.sealed ? "new value (stays sealed)" : "new value, or ${{ service.NAME }}"}
                      value={edits[v.name] ?? ""}
                      onChange={(val) => setEdits((x) => ({ ...x, [v.name]: val }))}
                      catalog={catalog}
                      onWantCatalog={() => setWanted(true)}
                    />
                  ) : (
                    <button
                      disabled={!editable || gone}
                      onClick={() => setEdits((x) => ({ ...x, [v.name]: v.sealed ? "" : (v.reference ?? values?.[v.name] ?? "") }))}
                      className="min-h-6 min-w-0 flex-1 truncate text-left font-mono text-[12px] text-muted enabled:hover:text-fg max-sm:basis-full"
                      title={editable ? "Edit" : `Set by ${v.source === "link" ? "a link" : v.source === "secret" ? "the project's secrets" : "roll"}`}
                    >
                      {v.sealed ? v.masked : (v.reference ?? values?.[v.name] ?? v.masked)}
                    </button>
                  )}
                  {own && !v.sealed && !gone && (
                    <button
                      onClick={() => toggle(setSealing, v.name)}
                      className={`min-h-6 min-w-6 p-1 hover:text-fg ${sealing.has(v.name) ? "text-accent" : "text-subtle"}`}
                      aria-pressed={sealing.has(v.name)}
                      aria-label={`Seal ${v.name}`}
                      title={sealing.has(v.name) ? "Sealed at Save: click to keep it readable" : "Seal: the app runs with it, nothing shows it again"}
                    >
                      {sealing.has(v.name) ? <Lock className="size-3.5" /> : <LockOpen className="size-3.5" />}
                    </button>
                  )}
                  {own && !inFolder && !v.sealed && !gone && v.source === "service" && !v.reference && looksSecret(v.name) && (
                    <SureButton
                      className="inline-flex min-h-6 min-w-6 shrink-0 items-center justify-center text-subtle hover:text-fg"
                      disabled={runner.busy !== null}
                      label={`Move ${v.name} to roll secrets`}
                      sure={`Sure? Move ${v.name}`}
                      title="Into roll secrets (rotation, audit, its leak guard), leaving a roll:// reference here"
                      onSure={() => void moveToSecrets(v.name)}
                    >
                      <KeyRound className="size-3.5" />
                    </SureButton>
                  )}
                  {own && !gone && (
                    <button
                      onClick={() => void runtimeOnly(v.name, !v.runtime_only)}
                      disabled={runner.busy !== null}
                      className={`min-h-6 min-w-6 p-1 hover:text-fg ${v.runtime_only ? "text-fg" : "text-subtle"}`}
                      aria-pressed={!!v.runtime_only}
                      aria-label={`Keep ${v.name} from builds`}
                      title={v.runtime_only ? "Only its instances get it: click to give it to builds again" : "Only for its instances: no build step (a dependency's install script) can read it"}
                    >
                      <Server className="size-3.5" />
                    </button>
                  )}
                  {own && !gone && (
                    <button
                      onClick={() => setFiling(filing?.name === v.name ? null : { name: v.name, path: v.file ?? `/etc/secrets/${v.name.toLowerCase().replace(/_/g, "-")}` })}
                      className={`min-h-6 min-w-6 p-1 hover:text-fg ${v.file ? "text-fg" : "text-subtle"}`}
                      aria-label={`Keep ${v.name} as a file`}
                      title="Keep as a file in its instances (a key file, a certificate) instead of in their environment"
                    >
                      <FileText className="size-3.5" />
                    </button>
                  )}
                  {filing?.name === v.name && (
                    <span className="flex w-full flex-wrap items-center gap-2 pl-0 sm:pl-[14.75rem]">
                      <input
                        autoFocus
                        value={filing.path}
                        onChange={(e) => setFiling({ name: v.name, path: e.target.value })}
                        placeholder="/etc/secrets/key.json"
                        aria-label={`Where ${v.name} is written`}
                        className={`${input} w-72 max-w-full font-mono text-[12px]`}
                      />
                      <button className={btn} disabled={runner.busy !== null || !filing.path.startsWith("/")} onClick={() => keepAsFile(v.name, filing.path)}>
                        Keep as file
                      </button>
                      {v.file && (
                        <button className={btn} disabled={runner.busy !== null} onClick={() => keepAsFile(v.name, null)}>
                          Back in the environment
                        </button>
                      )}
                      <span className="text-[11px] text-subtle">From the next deploy.</span>
                    </span>
                  )}
                  {editable && (
                    <button
                      onClick={() => {
                        toggle(setRemoved, v.name);
                        setEdits(({ [v.name]: _, ...rest }) => rest);
                      }}
                      className="inline-flex min-h-6 min-w-6 shrink-0 items-center justify-center text-subtle hover:text-fg"
                      aria-label={gone ? `Keep ${v.name}` : `Remove ${v.name}`}
                      title={gone ? "Keep" : "Remove"}
                    >
                      {gone ? <Undo2 className="size-3.5" /> : <Trash2 className="size-3.5" />}
                    </button>
                  )}
                </li>
              );
            })}
            {added.map((a, i) => (
              <li key={`new-${i}`} className="flex flex-wrap items-center gap-3 px-5 py-2.5">
                <input
                  autoFocus={i === added.length - 1}
                  value={a.name}
                  placeholder="NAME"
                  onChange={(e) => setAdded((l) => l.map((x, j) => (j === i ? { ...x, name: e.target.value.toUpperCase(), seal: x.sealSet ? x.seal : looksSecret(e.target.value) } : x)))}
                  className={`${input} w-56 max-w-full font-mono text-[12px] ${a.name && !VARIABLE_NAME.test(a.name) ? "border-danger/60" : ""}`}
                  spellCheck={false}
                />
                <RefInput
                  value={a.value}
                  onChange={(val) => setAdded((l) => l.map((x, j) => (j === i ? { ...x, value: val } : x)))}
                  catalog={catalog}
                  onWantCatalog={() => setWanted(true)}
                />
                <button
                  onClick={() => setAdded((l) => l.map((x, j) => (j === i ? { ...x, seal: !x.seal, sealSet: true } : x)))}
                  className={`min-h-6 min-w-6 p-1 hover:text-fg ${a.seal ? "text-accent" : "text-subtle"}`}
                  aria-pressed={!!a.seal}
                  aria-label="Seal"
                  title={a.seal ? "Sealed at Save" : "Seal: the app runs with it, nothing shows it again"}
                >
                  {a.seal ? <Lock className="size-3.5" /> : <LockOpen className="size-3.5" />}
                </button>
                <button onClick={() => setAdded((l) => l.filter((_, j) => j !== i))} className="inline-flex min-h-6 min-w-6 shrink-0 items-center justify-center text-subtle hover:text-fg" aria-label="Drop">
                  <Trash2 className="size-3.5" />
                </button>
              </li>
            ))}
          </ul>
        )}
        {dirty && (
          <div className="flex items-center justify-end gap-2 border-t border-line px-5 py-3">
            {toSeal.length > 0 && <span className="mr-auto text-[12px] text-subtle">Sealing {toSeal.join(", ")} is for good: nothing shows {toSeal.length === 1 ? "it" : "them"} again.</span>}
            <button className={btn} onClick={discard}>
              Discard
            </button>
            <button className={primary} disabled={runner.busy !== null || badNew} onClick={save}>
              {runner.busy === "variables" ? <span className="shimmer">Saving…</span> : "Save"}
            </button>
          </div>
        )}
      </section>

      <Links service={service} project={project} runner={runner} onChange={load} />
    </div>
  );
}

function Links({ service, project, runner, onChange }: { service: string; project: string; runner: Runner; onChange: () => void }) {
  const ws = useWorkspace();
  const [links, setLinks] = useState<Link[] | null>(null);
  const [pick, setPick] = useState("");
  const [prefix, setPrefix] = useState("");

  const [failed, setFailed] = useState<string | null>(null);
  const load = useCallback(
    () =>
      appsApi.links(service).then(
        (l) => {
          setLinks(l);
          setFailed(null);
        },
        (e: unknown) => setFailed(message(e)),
      ),
    [service],
  );
  useEffect(() => {
    void load();
  }, [load]);

  // The project's databases and its other services, by `kind:ref`.
  const candidates = useMemo(() => {
    const p = ws.projects.find((x) => x.id === project);
    return (p?.resources ?? [])
      .filter((r) => LINKABLE[r.kind] && !(r.kind === "service" && r.ref === service))
      .map((r) => ws.inventory.get(resourceKey(r)))
      .filter((v): v is ResourceView => !!v && v.state !== "missing");
  }, [ws.projects, ws.inventory, project, service]);
  const linked = new Set((links ?? []).map((l) => `${l.kind}:${l.ref}`));
  const nameOf = (l: Link) => ws.inventory.get(`${l.kind}:${l.ref}`)?.name ?? l.ref;

  const add = async () => {
    const v = candidates.find((c) => resourceKey(c) === pick);
    const kind = v && LINKABLE[v.kind];
    if (!v || !kind) return;
    const out = await runner.run("link", () => appsApi.link(service, kind, v.ref, prefix.trim() || undefined));
    if (out) {
      setPick("");
      setPrefix("");
      await load();
      onChange();
    }
  };

  return (
    <section className={panel}>
      <div className="flex min-h-14 items-center justify-between gap-3 border-b border-line px-5 py-3">
        <h2 className="text-[15px] font-medium">Links</h2>
        <span className="text-[12px] text-subtle">A link adds a resource's connection variables, or another service's URLs.</span>
      </div>
      <ul className="divide-y divide-line">
        {!links && failed && (
          <li>
            <LoadError what="its links" error={failed} onRetry={() => void load()} />
          </li>
        )}
        {links?.length === 0 && <li className="px-5 py-4 text-[13px] text-muted">Nothing linked.</li>}
        {links?.map((l) => (
          <li key={`${l.kind}:${l.ref}`} className="flex flex-wrap items-center gap-3 px-5 py-3">
            <Link2 className="size-3.5 text-subtle" />
            <span className="text-[13px] font-medium">{nameOf(l)}</span>
            <span className="text-[12px] text-subtle">{l.kind}</span>
            {l.prefix && <span className="rounded border border-line-2 px-1.5 font-mono text-[10.5px] text-muted">{l.prefix}_</span>}
            <span className="min-w-0 flex-1 truncate font-mono text-[11.5px] text-muted">{l.vars.join(" ")}</span>
            {l.revoking ? (
              <span className="text-[12px] text-subtle" title="Earlier credentials of this link (a rotation's) still waiting to be revoked: once nothing runs with them, retried until the product takes it">
                revoking: {l.revoking}
              </span>
            ) : null}
            {l.rotates && (
              <SureButton
                className="inline-flex min-h-6 min-w-6 shrink-0 items-center justify-center text-subtle hover:text-fg"
                label="Rotate"
                title="Rotate: a new credential, every environment that uses it redeployed, the old one revoked once nothing runs with it"
                sure="Sure? Rotate"
                disabled={runner.busy !== null}
                onSure={async () => {
                  if (await runner.run(`rotate:${l.ref}`, () => appsApi.rotateLink(service, l.kind, l.ref))) {
                    await load();
                    onChange();
                  }
                }}
              >
                <RotateCw className="size-3.5" />
              </SureButton>
            )}
            <SureButton
              className="inline-flex min-h-6 min-w-6 shrink-0 items-center justify-center text-subtle hover:text-fg"
              label="Unlink"
              title="Unlink: its variables leave the next deploy"
              sure="Sure? Unlink"
              disabled={runner.busy !== null}
              onSure={async () => {
                if (await runner.run(`unlink:${l.ref}`, () => appsApi.unlink(service, l.kind, l.ref).then(() => true))) {
                  await load();
                  onChange();
                }
              }}
            >
              <Trash2 className="size-3.5" />
            </SureButton>
          </li>
        ))}
      </ul>
      <div className="flex flex-wrap items-center gap-2 border-t border-line px-5 py-3">
        <select value={pick} onChange={(e) => setPick(e.target.value)} className={`${input} min-w-0 flex-1`} aria-label="Resource to link">
          <option value="">{candidates.length ? "Link a resource in this project…" : "Nothing else in this project to link yet"}</option>
          {candidates.map((c) => (
            <option key={resourceKey(c)} value={resourceKey(c)} disabled={linked.has(resourceKey(c))}>
              {KIND_LABEL[c.kind]} · {c.name}
            </option>
          ))}
        </select>
        <input value={prefix} onChange={(e) => setPrefix(e.target.value.toUpperCase().replace(/[^A-Z0-9_]/g, ""))} placeholder="PREFIX (optional)" className={`${input} w-44 font-mono text-[12px]`} />
        <button className={primary} disabled={!pick || runner.busy !== null} onClick={add}>
          Link
        </button>
      </div>
    </section>
  );
}

/**
 * Variables or settings changed since the live deployment: what the next deploy changes, named,
 * and Redeploy (the same image, no build), on every tab (Railway's "Apply changes" bar).
 */
export function RedeployBanner({ service, env, runner, onRedeploy, deploying = false }: { service: string; env: Environment; runner: Runner; onRedeploy: () => void; deploying?: boolean }) {
  const [pending, setPending] = useState<string | null>(null);
  useEffect(() => {
    if (!env.needs_deploy) return setPending(null);
    let live = true;
    appsApi.pending(service, env.name).then((p) => live && setPending(describePending(p)), () => live && setPending(null));
    return () => {
      live = false;
    };
  }, [service, env.name, env.needs_deploy, env.active?.id]);
  // A deploy on its way applies them (the strip above says how it's going).
  if (!env.needs_deploy || deploying) return null;
  return (
    <div className="rise mt-4 flex flex-wrap items-center gap-3 rounded-xl border border-accent/40 bg-accent/[0.06] px-4 py-3">
      <div className="min-w-0 flex-1">
        <p className="text-[13px]">Variables or settings changed since the live deployment. Redeploy to apply them: the same image, no build.</p>
        {pending && <p className="mt-1 font-mono text-[11.5px] text-muted">{pending}</p>}
      </div>
      <button className={primary} onClick={onRedeploy} disabled={runner.busy !== null || !env.active}>
        <Rocket className="size-3.5" /> Redeploy
      </button>
    </div>
  );
}

