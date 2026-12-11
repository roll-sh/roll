import { Download, Upload } from "lucide-react";
import { useEffect, useState } from "react";
import { type EngineMissed, type FlowAssertion, type FlowEngine, type FlowStep, type PreviewFlow, type PreviewSettings, inEngine, MISSED_WHY, previewsApi } from "@/lib/previews-api";
import { flowSignIn, flowSpec, specFileName } from "@/lib/flow-playwright";
import { givenDefault, importBody, importSpec, specName, type ImportedFlow } from "@/lib/flow-playwright-import";
import { confirmAction } from "../confirm-dialog";
import { enterSubmits } from "../ui";
import { FIND_FROM, found } from "@/lib/find";
import { errorText, since } from "./previews-common";

const field = "rounded-lg border border-line-2 bg-canvas px-2.5 outline-none transition-colors focus:border-accent/60";
const btn = "h-7 rounded-md border border-line-2 px-2.5 text-[12px] text-muted transition-colors hover:text-fg disabled:opacity-50";
const NAME = /^[a-z0-9-]{1,40}$/;
/** A project's flows take 200 checkpoints in all, 5 a flow (roll's `flows::MAX_FLOW_PAGES`: five
 * runs of 40, taken side by side). */
const MAX_CHECKPOINTS = 200;
const FLOW_CHECKPOINTS = 5;
/** The checkpoints `steps` takes, as roll counts them. */
const checkpoints = (steps: FlowStep[]) => Math.min(steps.filter((s) => s === "shot").length, FLOW_CHECKPOINTS);

/** A step as a person reads it: `click #pay`, `type #email: (give a value)`, `checkpoint`,
 * `check: text "Order placed" is visible`. */
export function stepWords(s: FlowStep): string {
  if (s === "shot") return "checkpoint";
  if ("click" in s) return `click ${s.click}`;
  if ("type" in s) return `type ${s.type[0]}: ${s.type[1] === null ? "(give a value)" : typeof s.type[1] === "string" ? JSON.stringify(s.type[1]) : "(a value is set)"}`;
  if ("press" in s) return `press ${s.press[1]} on ${s.press[0]}`;
  if ("scroll" in s) return `scroll to ${s.scroll}px`;
  if ("wait" in s) return `wait ${s.wait} ms`;
  const [kind, value] = assertionOf(s);
  return `check: ${CHECKS[kind].words(value)}`;
}

/** The assertions a flow takes, as its editor offers them. Each is literal: words compared as
 * words, a selector in the recorder's grammar, a page path (roll checks each again). */
const CHECKS = {
  text: { label: "text is visible", placeholder: "Order placed", words: (v: string) => `text ${JSON.stringify(v)} is visible` },
  present: { label: "element is shown", placeholder: "#receipt", words: (v: string) => `${v} is shown` },
  absent: { label: "element isn't shown", placeholder: '[data-testid="error"]', words: (v: string) => `${v} isn't shown` },
  path: { label: "URL path is", placeholder: "/orders", words: (v: string) => `the URL path is ${v}` },
} as const;
type CheckKind = keyof typeof CHECKS;

function assertionOf(s: FlowAssertion): [CheckKind, string] {
  if ("text" in s) return ["text", s.text];
  if ("present" in s) return ["present", s.present];
  if ("absent" in s) return ["absent", s.absent];
  return ["path", s.path];
}

function isAssertion(s: FlowStep): s is FlowAssertion {
  return s !== "shot" && ("text" in s || "present" in s || "absent" in s || "path" in s);
}

const assertion = (kind: CheckKind, value: string): FlowAssertion => (kind === "text" ? { text: value } : kind === "present" ? { present: value } : kind === "absent" ? { absent: value } : { path: value });

/**
 * "Make a flow from this" under a session's or a note's replay (docs/previews.md, "Flows:
 * recorded sessions as regression tests"): a name, and roll derives the flow from the recording
 * on its side, saying what it left out. Only the project's admins may; roll says so when the
 * caller isn't one.
 */
export function MakeFlow({ projectId, from }: { projectId: string; from: { preview: string; session: string } | { preview: string; note: string } }) {
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [made, setMade] = useState<{ flow: PreviewFlow; said: string[] } | null>(null);
  const make = async () => {
    setBusy(true);
    setError(null);
    try {
      setMade(await previewsApi.makeFlow(projectId, name.trim(), from));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  if (made) {
    const steps = made.flow.steps.filter((s) => s !== "shot").length;
    return (
      <p role="status" className="mt-2 text-[11.5px] text-soft">
        Made the flow <span className="font-mono">{made.flow.name}</span>: {plural(steps, "step")}
        {made.flow.to_give ? `; ${made.flow.to_give} typed ${made.flow.to_give === 1 ? "value" : "values"} to give in the previews settings` : ""}. Every later push replays it.
        {made.said.length > 0 && <span className="block text-subtle">{made.said.join("; ")}.</span>}
      </p>
    );
  }
  const ok = NAME.test(name.trim());
  return (
    <div className="mt-2">
      <span className="flex items-center gap-2" onKeyDown={enterSubmits(!busy && ok, () => void make())}>
        <input value={name} onChange={(e) => setName(e.target.value)} placeholder="checkout" aria-label="Flow name" className={`${field} h-7 w-40 font-mono text-[12px]`} spellCheck={false} />
        <button type="button" disabled={busy || !ok} className={btn} onClick={() => void make()}>
          {busy ? "Making…" : "Make a flow from this"}
        </button>
      </span>
      <span className="mt-1 block text-[11px] text-subtle">Replays these steps on every later push and reviews what it shows against main. What was typed was never kept: you give those values.</span>
      {error && <span role="alert" className="mt-1 block text-[11px] text-danger">{error}</span>}
    </div>
  );
}

/**
 * The project's flows in the previews settings: each with its page, steps, values still to give
 * and last run; opened, its steps can be edited within what its recording gave (a typed value
 * given, a checkpoint after a step, a step taken out), and it can be renamed or deleted.
 */

/** Whether a flow's last run failed, in Chromium or another browser. */
const failing = (f: PreviewFlow) => !!(f.last_run?.failed || f.last_run?.engines?.some((x) => x.failed));

/**
 * The flows as the list shows them: failing ones first, then those that passed only on a second
 * try, then the rest, each in the API's order; with `find`, only those whose name, page or service
 * has it. A project holds up to 100 flows.
 */
export function shownFlows(flows: PreviewFlow[], find: string): PreviewFlow[] {
  const rank = (f: PreviewFlow) => (failing(f) ? 0 : f.last_run?.retried ? 1 : 2);
  return flows
    .filter((f) => found(find, f.name, f.page, f.from.service))
    .map((f, i) => ({ f, i }))
    .sort((a, b) => rank(a.f) - rank(b.f) || a.i - b.i)
    .map(({ f }) => f);
}

/** The project's sign-ins, as its settings answer them: what an exported flow signs in with first. */
type SignIns = Pick<PreviewSettings["github"], "login" | "logins">;

export function Flows({ projectId, signIns = {} }: { projectId: string; signIns?: SignIns }) {
  const [flows, setFlows] = useState<PreviewFlow[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [open, setOpen] = useState<string | null>(null);
  const [find, setFind] = useState("");
  const [importing, setImporting] = useState(false);
  useEffect(() => {
    let live = true;
    previewsApi.flows(projectId).then(
      (r) => live && setFlows(r.flows),
      (e: unknown) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [projectId]);
  const put = (f: PreviewFlow) => setFlows((all) => (all ?? []).map((x) => (x.id === f.id ? f : x)));
  // The flows replay in one run, so why it couldn't use copies is usually the same for all: said
  // once under the list then, not under every row.
  const ran = flows?.filter((f) => f.last_run) ?? [];
  const ownData = ran.length > 1 && ran.every((f) => f.last_run?.own_data && f.last_run.own_data === ran[0].last_run?.own_data) ? (ran[0].last_run?.own_data ?? null) : null;
  // The project's checkpoints, out of the 200 its flows hold.
  const used = flows?.reduce((n, f) => n + checkpoints(f.steps), 0) ?? 0;
  const shown = flows ? shownFlows(flows, find) : [];
  const broken = flows?.filter(failing).length ?? 0;
  return (
    <div className="block">
      <span className="mb-1 flex items-baseline gap-2 text-[12px] font-medium">
        Flows
        {flows?.length ? (
          <span className={`font-normal text-[11px] tabular-nums ${used >= MAX_CHECKPOINTS ? "text-danger" : "text-subtle"}`}>
            {used} of {MAX_CHECKPOINTS} checkpoints
          </span>
        ) : null}
        {broken > 0 && <span className="font-normal text-[11px] text-danger">{broken} failing</span>}
      </span>
      {flows && flows.length > FIND_FROM && (
        <input
          value={find}
          onChange={(e) => setFind(e.target.value)}
          placeholder={`Find one of ${flows.length} flows`}
          aria-label="Find a flow"
          spellCheck={false}
          className={`${field} mb-1.5 h-7 w-full font-mono text-[12px]`}
        />
      )}
      {flows?.length && !shown.length ? (
        <span className="block text-[11.5px] text-subtle">No flow has &ldquo;{find.trim()}&rdquo; in its name or page.</span>
      ) : flows?.length ? (
        <ul className="divide-y divide-line rounded-md border border-line-2">
          {shown.map((f) => (
            <li key={f.id} className="px-2.5 py-1.5 text-[12px]">
              <button type="button" aria-expanded={open === f.id} onClick={() => setOpen(open === f.id ? null : f.id)} className="flex w-full flex-wrap items-baseline gap-x-2 gap-y-0.5 text-left">
                <span className="font-mono font-medium">{f.name}</span>
                <span className="min-w-0 truncate font-mono text-[11px] text-muted">
                  {f.from.service ? `${f.from.service}:` : ""}
                  {f.page}
                </span>
                <span className="text-[11px] text-subtle">{plural(f.steps.filter((s) => s !== "shot").length, "step")}</span>
                {f.to_give > 0 && <span className="text-[11px] text-danger">{f.to_give} to give</span>}
                <span className={`ml-auto text-[11px] ${f.last_run?.failed || f.last_run?.engines?.some((x) => x.failed) ? "text-danger" : "text-subtle"}`}>{lastRun(f)}</span>
              </button>
              {f.last_run?.failed && open !== f.id && <span className="mt-0.5 block break-words text-[11px] text-danger">{f.last_run.failed.why}</span>}
              {f.last_run?.engines
                ?.filter((x) => x.failed)
                .map((x) => (
                  <span key={x.engine} className="mt-0.5 block break-words text-[11px] text-danger">
                    Failed{inEngine(x.engine)} at step {x.failed?.step}: {x.failed?.why}
                  </span>
                ))}
              {!f.last_run?.failed && f.last_run?.retried && (
                <span className="mt-0.5 block break-words text-[11px] text-muted">
                  Its first try failed at step {f.last_run.retried.step}: {f.last_run.retried.why}
                </span>
              )}
              {f.last_run?.own_data && !ownData && (
                <span role="note" className="mt-0.5 block text-[11px] text-muted">
                  Ran on the preview&apos;s own data, so what it wrote stays there: {f.last_run.own_data}.
                </span>
              )}
              {open === f.id && <FlowEditor projectId={projectId} flow={f} signIns={signIns} others={used - checkpoints(f.steps)} onSaved={put} onDeleted={() => setFlows((all) => (all ?? []).filter((x) => x.id !== f.id))} />}
            </li>
          ))}
        </ul>
      ) : (
        flows && <span className="block text-[11.5px] text-subtle">None yet. Under a session&apos;s or a note&apos;s replay, &ldquo;Make a flow from this&rdquo; makes one, or import a Playwright test.</span>
      )}
      {ownData && (
        <span role="note" className="mt-1 block text-[11px] text-muted">
          They ran on the preview&apos;s own data, so what they wrote stays there: {ownData}.
        </span>
      )}
      {error && <span role="alert" className="mt-1 block text-[11px] text-danger">{error}</span>}
      {importing ? (
        <ImportFlow
          projectId={projectId}
          others={used}
          onMade={(f) => {
            setFlows((all) => [...(all ?? []), f].sort((a, b) => a.name.localeCompare(b.name)));
            setImporting(false);
          }}
          onClose={() => setImporting(false)}
        />
      ) : (
        <button type="button" className={`${btn} mt-1.5 inline-flex items-center gap-1.5`} onClick={() => setImporting(true)}>
          <Upload size={14} strokeWidth={1.5} aria-hidden />
          Import a Playwright test
        </button>
      )}
      <span className="mt-1 block text-[11px] text-subtle">
        Steps a team member took, from their session&apos;s replay or a Playwright test, replayed on every push on a copy of the preview&apos;s data, so what they write never stays; each checkpoint is screenshotted and reviewed against main like a page. Up to 100, with 200 checkpoints in all.
      </span>
    </div>
  );
}

const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? "" : "s"}`;

function lastRun(f: PreviewFlow): string {
  const r = f.last_run;
  if (!r) return "not run yet";
  const stopped = r.checkpoints.find((c) => c.step);
  // A failed flow's reason, and a second try's first failure, are on lines of their own under it.
  // Failed in another engine only: said so (its own line under it says where and why).
  const elsewhere = r.engines?.find((x) => x.failed);
  const said = r.failed
    ? `, failed at step ${r.failed.step}`
    : elsewhere?.failed
      ? `, failed${inEngine(elsewhere.engine)} at step ${elsewhere.failed.step}`
      : stopped
        ? `, stopped at ${stopped.step}`
        : r.retried
          ? ", passed on its second try"
          : ", passed";
  // How often it's flaky, on main and on changes apart (each since its steps last changed).
  const often = (runs: string[] | undefined, where: string) => {
    const flaky = runs?.filter((o) => o === "flaky").length ?? 0;
    return flaky ? ` · flaky in ${flaky} of its last ${plural(runs?.length ?? 0, "run")} ${where}` : "";
  };
  return `ran ${since(r.at)} at ${r.head.slice(0, 7)}${r.on_copy ? " on a copy of the data" : ""}${said}${often(r.recent, "on main")}${often(r.recent_changes, "on changes")}`;
}

/** One flow opened: read again with its typed values (the list only says one is set), which only
 * the project's admins may; roll says so to anyone else. `others`: the checkpoints the project's
 * other flows take. */
function FlowEditor({ projectId, flow, signIns, others, onSaved, onDeleted }: { projectId: string; flow: PreviewFlow; signIns: SignIns; others: number; onSaved: (f: PreviewFlow) => void; onDeleted: () => void }) {
  const [full, setFull] = useState<PreviewFlow | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    previewsApi.flow(projectId, flow.id).then(
      (r) => live && setFull(r.flow),
      (e: unknown) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [projectId, flow.id, flow.version]);
  if (error) return <span role="alert" className="mt-2 block text-[11px] text-danger">{error}</span>;
  if (!full) return <span className="mt-2 block text-[11px] text-subtle">Reading its steps…</span>;
  return <FlowSteps key={full.version} projectId={projectId} flow={full} signIns={signIns} others={others} onSaved={onSaved} onDeleted={onDeleted} />;
}

/** One flow's steps, editable within its recording's: values given, checkpoints (within the
 * project's 200, beside the `others`' checkpoints), checks added anywhere, steps taken out. The step
 * its last run failed at says so. */
function FlowSteps({ projectId, flow, signIns, others, onSaved, onDeleted }: { projectId: string; flow: PreviewFlow; signIns: SignIns; others: number; onSaved: (f: PreviewFlow) => void; onDeleted: () => void }) {
  const [name, setName] = useState(flow.name);
  const [steps, setSteps] = useState<FlowStep[]>(flow.steps);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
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
  const shots = steps.filter((s) => s === "shot").length;
  // A checkpoint more would take the project's flows past what one flows' run takes.
  const full = others + checkpoints(steps) >= MAX_CHECKPOINTS;
  const over = others + checkpoints(steps) > MAX_CHECKPOINTS;
  const checkpointAfter = (i: number) => steps[i + 1] === "shot";
  const toggleCheckpoint = (i: number) => setSteps((all) => (checkpointAfter(i) ? all.filter((_, k) => k !== i + 1) : [...all.slice(0, i + 1), "shot", ...all.slice(i + 1)]));
  const changed = name !== flow.name || JSON.stringify(steps) !== JSON.stringify(flow.steps);
  const addCheck = (at: number) => setSteps((all) => [...all.slice(0, at), { text: "" }, ...all.slice(at)]);
  const checksOk = steps.every((s) => !isAssertion(s) || assertionOf(s)[1].trim() !== "");
  // The replay ends at the last checkpoint: a check after it would never run.
  const lastShot = steps.lastIndexOf("shot");
  const checkAfterLast = steps.some((s, i) => i > lastShot && isAssertion(s));
  // Where its last run failed, on the steps it ran (a checkpoint's own failure on the step before it).
  const failed = flow.last_run?.failed && JSON.stringify(steps) === JSON.stringify(flow.steps) ? flow.last_run.failed : null;
  const failedAt = failed ? (steps[failed.step - 1] === "shot" ? failed.step - 2 : failed.step - 1) : -1;
  return (
    <div className="mt-2 space-y-2 pb-1">
      <button type="button" className={btn} onClick={() => addCheck(0)}>
        Add a check first
      </button>
      <ol className="space-y-1">
        {steps.map((s, i) =>
          s === "shot" ? null : (
            <li key={i} className="flex flex-wrap items-center gap-x-2 gap-y-1">
              {isAssertion(s) ? (
                <CheckEditor step={s} onChange={(next) => setSteps((all) => all.map((x, k) => (k === i ? next : x)))} />
              ) : (
                <span title={"type" in s ? `type ${s.type[0]}` : stepWords(s)} className="min-w-0 flex-1 truncate font-mono text-[11.5px] max-sm:basis-full">{"type" in s ? `type ${s.type[0]}` : stepWords(s)}</span>
              )}
              {"type" in s && (
                <input
                  value={typeof s.type[1] === "string" ? s.type[1] : ""}
                  onChange={(e) => setSteps((all) => all.map((x, k) => (k === i ? { type: [s.type[0], e.target.value === "" ? null : e.target.value] } : x)))}
                  placeholder="a value that isn't a secret"
                  aria-label={`Value typed into ${s.type[0]}`}
                  className={`${field} h-7 w-48 text-[12px] max-sm:w-auto max-sm:min-w-0 max-sm:flex-1 max-sm:basis-full`}
                />
              )}
              <label className="flex items-center gap-1 text-[11px] text-subtle">
                <input type="checkbox" checked={checkpointAfter(i)} disabled={!checkpointAfter(i) && (shots >= FLOW_CHECKPOINTS || full)} onChange={() => toggleCheckpoint(i)} />
                checkpoint
              </label>
              <button type="button" className={btn} aria-label={`Add a check after ${stepWords(s)}`} onClick={() => addCheck(i + 1)}>
                Add a check
              </button>
              <button type="button" className={btn} aria-label={`Take out ${stepWords(s)}`} onClick={() => setSteps((all) => all.filter((_, k) => k !== i))}>
                Take out
              </button>
              {i === failedAt && failed && (
                <span role="note" className="basis-full text-[11px] text-danger">
                  Its last run failed here (step {failed.step}): {failed.why}
                </span>
              )}
            </li>
          ),
        )}
      </ol>
      <span className="flex flex-wrap items-center gap-2">
        <input value={name} onChange={(e) => setName(e.target.value)} aria-label="Flow name" className={`${field} h-7 w-72 min-w-0 font-mono text-[12px] max-sm:w-auto max-sm:flex-1`} spellCheck={false} />
        <button
          type="button"
          disabled={busy || !changed || !NAME.test(name) || shots < 1 || !checksOk || checkAfterLast || over}
          className={btn}
          onClick={() =>
            act(async () => {
              const r = await previewsApi.updateFlow(projectId, flow.id, { ...(name !== flow.name ? { name } : {}), steps, version: flow.version });
              onSaved(r.flow);
            })
          }
        >
          Save
        </button>
        <button
          type="button"
          disabled={busy}
          className={btn}
          onClick={async () => {
            if (!(await confirmAction(`Delete the flow ${flow.name}? Later pushes stop replaying it.`))) return;
            await act(async () => {
              await previewsApi.deleteFlow(projectId, flow.id);
              onDeleted();
            });
          }}
        >
          Delete
        </button>
        <button type="button" disabled={busy} className={`${btn} inline-flex items-center gap-1.5`} title="Its saved steps as a @playwright/test spec: typed values and sign-in values are read from the environment, never written" onClick={() => act(() => exportFlow(flow, signIns))}>
          <Download size={14} strokeWidth={1.5} aria-hidden />
          Export as Playwright test
        </button>
        {shots < 1 && <span className="text-[11px] text-subtle">A flow takes at least one checkpoint.</span>}
        {(over || (full && shots < FLOW_CHECKPOINTS)) && (
          <span className="text-[11px] text-subtle">
            The project&apos;s flows take {MAX_CHECKPOINTS} checkpoints in all, and its other flows have {others}: take one out of another flow first.
          </span>
        )}
        {!checksOk && <span className="text-[11px] text-subtle">Each check needs what it looks for.</span>}
        {checkAfterLast && <span className="text-[11px] text-subtle">A check after the last checkpoint never runs: put a checkpoint after it.</span>}
      </span>
      {error && <span role="alert" className="block text-[11px] text-danger">{error}</span>}
    </div>
  );
}

/** A service a flow can run on: one of the project's previews' (a fork's aside), with its repo. */
type Where = { repo: string; service: string };

/**
 * "Import a Playwright test" (docs/previews.md, "Made from a Playwright test"): a `.spec.ts` picked
 * or pasted, read in the browser into a flow's steps (`lib/flow-playwright-import.ts`), shown as
 * understood and not imported, its typed values to give (`$X` from the preview's environment for
 * the test's `process.env.X`), then made on the server, which checks the steps as it does an
 * edit's. `others`: the checkpoints the project's flows take now.
 */
function ImportFlow({ projectId, others, onMade, onClose }: { projectId: string; others: number; onMade: (f: PreviewFlow) => void; onClose: () => void }) {
  const [source, setSource] = useState("");
  const [file, setFile] = useState<string | null>(null);
  const [which, setWhich] = useState(0);
  const [name, setName] = useState<string | null>(null);
  const [where, setWhere] = useState<string>("");
  const [values, setValues] = useState<Record<number, string>>({});
  const [services, setServices] = useState<Where[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    previewsApi.list({ project: projectId }).then(
      (ps) => {
        if (!live) return;
        const all = new Map<string, Where>();
        for (const p of ps.filter((p) => p.trusted)) for (const s of p.services) all.set(`${p.repo}\u0000${s.name}`, { repo: p.repo, service: s.name });
        const list = [...all.values()].sort((a, b) => a.repo.localeCompare(b.repo) || a.service.localeCompare(b.service));
        setServices(list);
        if (list.length === 1) setWhere(`${list[0].repo}\u0000${list[0].service}`);
      },
      (e: unknown) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [projectId]);
  const tests = source.trim() ? importSpec(source) : [];
  const flow: ImportedFlow | undefined = tests[Math.min(which, tests.length - 1)];
  const flowName = name ?? flow?.name ?? "";
  const at = services?.find((s) => `${s.repo}\u0000${s.service}` === where);
  const repos = new Set(services?.map((s) => s.repo));
  const over = flow ? others + checkpoints(flow.steps) > MAX_CHECKPOINTS : false;
  const read = (text: string, from: string | null) => {
    setSource(text);
    setFile(from);
    setWhich(0);
    setName(null);
    setValues({});
  };
  const make = async () => {
    if (!flow || !at) return;
    setBusy(true);
    setError(null);
    try {
      onMade((await previewsApi.importFlow(projectId, importBody(flow, flowName, at, file ? specName(file) : null, values))).flow);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="mt-2 space-y-2 rounded-md border border-line-2 p-2.5 text-[12px]">
      <span className="flex flex-wrap items-center gap-2">
        <label className={`${btn} inline-flex cursor-pointer items-center`}>
          Pick a .spec.ts
          <input
            type="file"
            accept=".ts,.js,.mjs,.cjs,.mts,.cts"
            className="sr-only"
            onChange={async (e) => {
              const f = e.target.files?.[0];
              if (f) read(await f.text(), f.name);
            }}
          />
        </label>
        <span className="text-[11px] text-subtle">{file ? <span className="font-mono">{file}</span> : "or paste it below"}</span>
        <button type="button" className={`${btn} ml-auto`} onClick={onClose}>
          Cancel
        </button>
      </span>
      <textarea
        value={source}
        onChange={(e) => read(e.target.value, null)}
        aria-label="The Playwright test"
        placeholder={'test("checkout", async ({ page }) => {\n  await page.goto("/checkout");\n  …\n});'}
        spellCheck={false}
        rows={source ? 4 : 6}
        className={`${field} block w-full py-1.5 font-mono text-[11.5px]`}
      />
      {source.trim() && !flow && <span className="block text-[11px] text-danger">No test(…) in it: roll makes a flow of each test.</span>}
      {flow && (
        <>
          {tests.length > 1 && (
            <select value={which} onChange={(e) => (setWhich(Number(e.target.value)), setName(null), setValues({}))} aria-label="Which test" className={`${field} h-7 text-[12px]`}>
              {tests.map((t, i) => (
                <option key={i} value={i}>
                  {t.title || `test ${i + 1}`}
                </option>
              ))}
            </select>
          )}
          <div>
            <span className="block text-[11px] text-muted">
              Understood: <span className="font-mono">{flow.page}</span>, then {plural(flow.steps.length, "step")}
            </span>
            <ol className="mt-1 space-y-1">
              {flow.steps.map((s, i) => {
                const g = flow.given.find((x) => x.step === i + 1);
                return (
                  <li key={i} className="flex flex-wrap items-center gap-x-2 gap-y-1">
                    <span className="w-5 shrink-0 text-right font-mono text-[11px] text-subtle">{i + 1}</span>
                    <span className="min-w-0 flex-1 truncate font-mono text-[11.5px]">{"type" in (s as object) && g ? `type ${g.selector}` : stepWords(s)}</span>
                    {g && (
                      <input
                        value={values[g.step] ?? givenDefault(g)}
                        onChange={(e) => setValues((v) => ({ ...v, [g.step]: e.target.value }))}
                        placeholder="give it later"
                        aria-label={`Value typed into ${g.selector}`}
                        title={g.variable ? `$${g.variable} types the preview's variable ${g.variable}; or type a value that isn't a secret` : "a value that isn't a secret"}
                        className={`${field} h-7 w-48 font-mono text-[12px] max-sm:w-auto max-sm:min-w-0 max-sm:flex-1 max-sm:basis-full`}
                      />
                    )}
                  </li>
                );
              })}
            </ol>
            {flow.given.some((g) => g.variable) && <span className="mt-1 block text-[11px] text-subtle">$NAME types the preview&apos;s own variable at each run; a value of your own is kept sealed. Empty: give it later in the flow&apos;s editor.</span>}
          </div>
          {flow.said.length > 0 && <span className="block text-[11px] text-subtle">{flow.said.join("; ")}.</span>}
          {flow.skipped.length > 0 && (
            <div>
              <span className="block text-[11px] text-muted">Not imported ({flow.skipped.length})</span>
              <ul className="mt-1 space-y-0.5">
                {flow.skipped.map((x, i) => (
                  <li key={i} className="text-[11px]">
                    <span className="font-mono text-subtle">line {x.line}: </span>
                    <span className="font-mono">{x.source}</span>
                    <span className="block text-subtle">{x.why}</span>
                  </li>
                ))}
              </ul>
            </div>
          )}
          <span className="flex flex-wrap items-center gap-2">
            <input value={flowName} onChange={(e) => setName(e.target.value)} aria-label="Flow name" className={`${field} h-7 w-48 font-mono text-[12px]`} spellCheck={false} />
            <select value={where} onChange={(e) => setWhere(e.target.value)} aria-label="Runs on" className={`${field} h-7 text-[12px]`}>
              <option value="">{services === null ? "Reading the services…" : services.length ? "Runs on…" : "No preview to run it on yet"}</option>
              {services?.map((s) => (
                <option key={`${s.repo}\u0000${s.service}`} value={`${s.repo}\u0000${s.service}`}>
                  {repos.size > 1 ? `${s.repo}: ${s.service}` : s.service}
                </option>
              ))}
            </select>
            <button type="button" disabled={busy || !at || !NAME.test(flowName) || over} className={btn} onClick={() => void make()}>
              {busy ? "Importing…" : "Import"}
            </button>
            {over && <span className="text-[11px] text-subtle">The project&apos;s flows take {MAX_CHECKPOINTS} checkpoints in all, and they have {others}.</span>}
          </span>
        </>
      )}
      {error && <span role="alert" className="block text-[11px] text-danger">{error}</span>}
    </div>
  );
}

/** Saves a flow's saved steps as `<name>.spec.ts` (`lib/flow-playwright.ts`). Its service's address
 * and which service is first come from the preview it was recorded on, while that's still there
 * (its plain URL: never the one carrying the preview's access token). */
async function exportFlow(flow: PreviewFlow, signIns: SignIns) {
  const preview = await previewsApi.get(flow.from.preview).catch(() => null);
  const first = preview?.services[0]?.name;
  const service = flow.from.service ?? first;
  const spec = flowSpec(
    { name: flow.name, page: flow.page, steps: flow.steps, service },
    { baseUrl: preview?.services.find((s) => s.name === service)?.url ?? null, signIn: flowSignIn(flow.from.service, first, signIns) },
  );
  const url = URL.createObjectURL(new Blob([spec], { type: "text/plain;charset=utf-8" }));
  Object.assign(document.createElement("a"), { href: url, download: specFileName(flow.name) }).click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/** An assertion step in the editor: what it checks, and the words, selector or path. */
function CheckEditor({ step, onChange }: { step: FlowAssertion; onChange: (s: FlowAssertion) => void }) {
  const [kind, value] = assertionOf(step);
  return (
    <span className="flex min-w-0 flex-1 items-center gap-2 max-sm:basis-full">
      <select value={kind} onChange={(e) => onChange(assertion(e.target.value as CheckKind, value))} aria-label="What the check looks for" className={`${field} h-7 text-[12px]`}>
        {(Object.keys(CHECKS) as CheckKind[]).map((k) => (
          <option key={k} value={k}>
            {CHECKS[k].label}
          </option>
        ))}
      </select>
      <input
        value={value}
        onChange={(e) => onChange(assertion(kind, e.target.value))}
        placeholder={CHECKS[kind].placeholder}
        maxLength={kind === "text" ? 100 : 200}
        aria-label={`The check's ${kind === "text" ? "text" : kind === "path" ? "path" : "selector"}`}
        className={`${field} h-7 min-w-0 flex-1 text-[12px] ${kind === "text" ? "" : "font-mono"}`}
        spellCheck={false}
      />
    </span>
  );
}

/** A flow's result on a change's preview, in the flat shape both the preview (`visual_review.flows`)
 * and the change (roll code's `visual_review.flows`) can give. */
export interface FlowResultLine {
  name: string;
  /** The engine it replayed in, when not Chromium: a result of its own. */
  engine?: FlowEngine | null;
  state: "passed" | "failed" | "broken_on_main" | "stopped" | "flaky" | "needs_sign_in";
  step?: number | null;
  why?: string | null;
  /** needs_sign_in: the service its flows run on signed out. */
  sign_in?: string | null;
  /** In quarantine in its engine: flaky in `flaky` of main's last `runs` runs there. */
  quarantined?: { flaky: number; runs: number } | null;
  /** How its first try failed on timing, when it was replayed once more ("step 3: its 20 s were up"). */
  retried?: string | null;
  /** Flaky here where main never was: how many of main's runs of its steps there are, none flaky. */
  steady_on_main?: number | null;
  /** Not replayed at this head (nothing its run starts from changed since): the head whose result it keeps. */
  kept_from?: string | null;
  /** Why: nothing its run starts from changed, or its code isn't in the change (none of the files the push touches is one its run's flows ran on main). */
  kept_why?: "unchanged" | "not_its_code" | null;
}

/**
 * Each flow's result at a change's head (docs/previews.md, "Flows"): passed; failed at a step,
 * where main's same steps don't (red: its checkpoint waits for a review); broken on main (it fails
 * the same way there: not the change's, and it holds nothing); stopped by roll before a value to
 * give; or flaky (it failed on timing and passed when replayed once more: it holds nothing). A flow
 * not replayed at this head (nothing its run starts from changed) says whose result it keeps.
 * Nothing when every flow passed at this head.
 */
export function FlowResults({ flows, branch, missed = [] }: { flows: FlowResultLine[]; branch: string; missed?: EngineMissed[] }) {
  if (flows.every((f) => f.state === "passed" && !f.kept_from && !f.quarantined) && missed.length === 0) return null;
  return (
    <ul aria-label="Flows" className="mt-1 space-y-0.5 text-[11.5px]">
      {missed.map((m) => (
        <li key={`missed:${m.engine}`} className="break-words text-muted">
          Flows not replayed{inEngine(m.engine)} at this push: {MISSED_WHY[m.why] ?? "its run didn't come back"}. Nothing waits on it.
        </li>
      ))}
      {flows.map((f) => (
        <li key={`${f.name}@${f.engine ?? ""}`} className={`break-words ${f.state === "failed" ? "text-danger" : f.state === "passed" ? "text-subtle" : "text-muted"}`}>
          <span className="font-mono">{f.name}</span> flow{inEngine(f.engine)}{" "}
          {f.state === "failed"
            ? f.retried === `step ${f.step}: ${f.why}`
              ? `failed twice at step ${f.step}: ${f.why}`
              : `failed at step ${f.step}: ${f.why}${f.retried ? ` (its first try failed at ${f.retried})` : ""}`
            : f.state === "flaky"
              ? `passed on its second try, so it's flaky and holds nothing (its first try failed on timing at ${f.retried})${f.steady_on_main ? `; ${branch}'s last ${plural(f.steady_on_main, "run")} of these steps never needed a second, so this change may have made it slower` : ""}`
              : f.state === "needs_sign_in"
                ? `stops at a sign-in on ${branch} too (step ${f.step}: ${f.why}): ${f.sign_in ?? "its service"} has no sign-in for its flows, so they run signed out; give it one in the previews settings. It holds nothing`
                : f.state === "broken_on_main"
                ? `is broken on ${branch}: it fails the same way there (step ${f.step}: ${f.why}), so it isn't this change's and holds nothing`
                : f.state === "stopped"
                  ? `stopped: ${f.why}`
                  : "passed"}
          {f.kept_from && (
            <span className="text-subtle">
              {" "}
              at {f.kept_from.slice(0, 7)}, not replayed since: {f.kept_why === "not_its_code" ? `its code isn't in this change (none of the files it touches is one its flows ran on ${branch})` : "nothing its run starts from changed"}
            </span>
          )}
          {f.quarantined && (
            <span className="text-subtle">
              {" "}
              (in quarantine{inEngine(f.engine)}: flaky in {f.quarantined.flaky} of {branch}'s last {plural(f.quarantined.runs, "run")}, so it holds nothing until {branch} runs it cleanly 5 times in a row)
            </span>
          )}
        </li>
      ))}
    </ul>
  );
}
