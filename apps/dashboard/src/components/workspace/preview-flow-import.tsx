import { useEffect, useState } from "react";
import { givenDefault, importBody, importSpec, specName, type ImportedFlow } from "@/lib/flow-playwright-import";
import { previewsApi, type PreviewFlow } from "@/lib/previews-api";
import { btn, checkpoints, field, MAX_CHECKPOINTS, NAME, plural, stepWords } from "./preview-flows";
import { errorText } from "./previews-common";

/** A service a flow can run on: one of the project's previews' (a fork's aside), with its repo. */
type Where = { repo: string; service: string };

/**
 * "Import a Playwright test" (docs/previews.md, "Made from a Playwright test"): a `.spec.ts` picked
 * or pasted, read in the browser into a flow's steps (`lib/flow-playwright-import.ts`), shown as
 * understood and not imported, its typed values to give (`$X` from the preview's environment for
 * the test's `process.env.X`), then made on the server, which checks the steps as it does an
 * edit's. `others`: the checkpoints the project's flows take now.
 */
export function ImportFlow({ projectId, others, onMade, onClose }: { projectId: string; others: number; onMade: (f: PreviewFlow) => void; onClose: () => void }) {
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
        for (const p of ps.filter((p) => p.trusted)) for (const s of p.services.filter((s) => !s.worker)) all.set(`${p.repo}\u0000${s.name}`, { repo: p.repo, service: s.name });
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
    <div className="mt-2 space-y-2 rounded-md border border-line-2 p-2.5 text-[13px]">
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
        <span className="text-[12.5px] text-subtle">{file ? <span className="font-mono">{file}</span> : "or paste it below"}</span>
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
        className={`${field} block w-full py-1.5 font-mono text-[13px]`}
      />
      {source.trim() && !flow && <span className="block text-[12.5px] text-danger">No test(…) in it: roll makes a flow of each test.</span>}
      {flow && (
        <>
          {tests.length > 1 && (
            <select value={which} onChange={(e) => (setWhich(Number(e.target.value)), setName(null), setValues({}))} aria-label="Which test" className={`${field} h-7 text-[13px]`}>
              {tests.map((t, i) => (
                <option key={i} value={i}>
                  {t.title || `test ${i + 1}`}
                </option>
              ))}
            </select>
          )}
          <div>
            <span className="block text-[12.5px] text-muted">
              Understood: <span className="font-mono">{flow.page}</span>, then {plural(flow.steps.length, "step")}
            </span>
            <ol className="mt-1 space-y-1">
              {flow.steps.map((s, i) => {
                const g = flow.given.find((x) => x.step === i + 1);
                return (
                  <li key={i} className="flex flex-wrap items-center gap-x-2 gap-y-1">
                    <span className="w-5 shrink-0 text-right font-mono text-[12.5px] text-subtle">{i + 1}</span>
                    <span className="min-w-0 flex-1 truncate font-mono text-[13px]">{g ? `type ${g.selector}` : stepWords(s)}</span>
                    {g && (
                      <input
                        value={values[g.step] ?? givenDefault(g)}
                        onChange={(e) => setValues((v) => ({ ...v, [g.step]: e.target.value }))}
                        placeholder="give it later"
                        aria-label={`Value typed into ${g.selector}`}
                        title={g.variable ? `$${g.variable} types the preview's variable ${g.variable}; or type a value that isn't a secret` : "a value that isn't a secret"}
                        className={`${field} h-7 w-48 font-mono text-[13px] max-sm:w-auto max-sm:min-w-0 max-sm:flex-1 max-sm:basis-full`}
                      />
                    )}
                    {g?.fallback && (values[g.step] ?? givenDefault(g)) !== g.fallback && (
                      <button
                        type="button"
                        onClick={() => setValues((v) => ({ ...v, [g.step]: g.fallback ?? "" }))}
                        title={`What the test types without ${g.variable}`}
                        className="max-w-40 truncate font-mono text-[12.5px] text-muted hover:text-fg"
                      >
                        or {JSON.stringify(g.fallback)}
                      </button>
                    )}
                  </li>
                );
              })}
            </ol>
            {flow.given.some((g) => g.variable) && <span className="mt-1 block text-[12.5px] text-subtle">$NAME types the preview&apos;s own variable at each run; a value of your own is kept sealed. Empty: give it later in the flow&apos;s editor.</span>}
          </div>
          {flow.said.length > 0 && <span className="block text-[12.5px] text-subtle">{flow.said.join("; ")}.</span>}
          {flow.skipped.length > 0 && (
            <div>
              <span className="block text-[12.5px] text-muted">Not imported ({flow.skipped.length})</span>
              <ul className="mt-1 space-y-0.5">
                {flow.skipped.map((x, i) => (
                  <li key={i} className="text-[12.5px]">
                    <span className="font-mono text-subtle">line {x.line}: </span>
                    <span className="font-mono">{x.source}</span>
                    <span className="block text-subtle">{x.why}</span>
                  </li>
                ))}
              </ul>
            </div>
          )}
          <span className="flex flex-wrap items-center gap-2">
            <input value={flowName} onChange={(e) => setName(e.target.value)} aria-label="Flow name" className={`${field} h-7 w-48 font-mono text-[13px]`} spellCheck={false} />
            <select value={where} onChange={(e) => setWhere(e.target.value)} aria-label="Runs on" className={`${field} h-7 text-[13px]`}>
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
            {over && <span className="text-[12.5px] text-subtle">The project&apos;s flows take {MAX_CHECKPOINTS} checkpoints in all, and they have {others}.</span>}
          </span>
        </>
      )}
      {error && <span role="alert" className="block text-[12.5px] text-danger">{error}</span>}
    </div>
  );
}
