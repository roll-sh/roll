import { Plus, X } from "lucide-react";
import { useEffect, useState } from "react";
import { appsApi, type Deployment } from "@/lib/apps-api";
import { deployFunction, ENTRIES, functionProblem, MAX_FILES, nameProblem, SCHEDULED, STARTER, type FunctionFile } from "@/lib/apps-function";
import { input, LoadError, panel, primary } from "../ui";
import { CodeArea } from "./code-area";
import { BuildLog } from "./deployments";
import { FunctionLog, SendRequest } from "./function-tools";

/**
 * A function's Code tab (Railway Functions, Cloud Run's inline editor): its files in a plain
 * editor; Save uploads them as `roll up` would and deploys them. Under it, a request to send it
 * (a function on a schedule has its runs instead), and the deploy's build log with its runtime
 * log beside it.
 */
export function FunctionCode({ service, env, latest, scheduled, onSaved }: { service: string; env: string; latest: Deployment | null; scheduled: boolean; onSaved: () => void }) {
  const [files, setFiles] = useState<FunctionFile[] | null>(null);
  const [saved, setSaved] = useState("");
  const [open, setOpen] = useState("");
  const [adding, setAdding] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [reload, setReload] = useState(0);

  useEffect(() => {
    let live = true;
    setLoadError(null);
    appsApi.functionFiles(service, env).then(
      (r) => {
        if (!live) return;
        // None yet, or a service just turned into a function (its older uploads aren't one's).
        const f = r.files.length ? r.files : scheduled ? SCHEDULED : STARTER;
        setFiles(f);
        setSaved(r.files.length ? JSON.stringify(f) : "");
        setOpen(f.find((x) => ENTRIES.includes(x.path))?.path ?? f[0]!.path);
      },
      (e: unknown) => live && setLoadError(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      live = false;
    };
  }, [service, env, reload, scheduled]);

  if (loadError) return <LoadError what="its files" error={loadError} onRetry={() => setReload((n) => n + 1)} className="" />;
  if (!files) return <div className={`${panel} h-[420px] animate-pulse motion-reduce:animate-none`} />;

  const dirty = JSON.stringify(files) !== saved;
  const current = files.find((f) => f.path === open) ?? files[0]!;
  const edit = (text: string) => setFiles(files.map((f) => (f.path === current.path ? { ...f, text } : f)));
  const save = async () => {
    if (busy) return;
    setError(null);
    setBusy(true);
    try {
      // A package.json written for its imports joins its files (and says so in the build log).
      const sent = (await deployFunction(service, env, files)).files;
      setFiles(sent);
      setSaved(JSON.stringify(sent));
      onSaved();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const add = () => {
    const path = (adding ?? "").trim();
    const bad = nameProblem(path) ?? (files.some((f) => f.path === path) ? `${path} is there already` : null) ?? (files.length >= MAX_FILES ? `a function is at most ${MAX_FILES} files` : null);
    if (bad) return setError(bad);
    setError(null);
    setFiles([...files, { path, text: "" }]);
    setOpen(path);
    setAdding(null);
  };
  const tab = "relative flex shrink-0 items-center gap-1 rounded-md px-2 py-1 font-mono text-[12px] transition-colors duration-150";

  return (
    <div className="space-y-5">
      <section className={`${panel} overflow-hidden`}>
        <div className="flex items-center gap-1 border-b border-line px-2 py-1.5">
          <div className="scroll-fade-x flex min-w-0 flex-1 items-center gap-0.5 overflow-x-auto [scrollbar-width:none]" role="tablist" aria-label="Files">
            {files.map((f) => (
              <span key={f.path} className={`${tab} ${f.path === current.path ? "bg-fg/[0.07] text-fg" : "text-muted hover:text-fg"}`}>
                <button type="button" role="tab" aria-selected={f.path === current.path} onClick={() => setOpen(f.path)}>
                  {f.path}
                </button>
                {!ENTRIES.includes(f.path) && (
                  <button
                    type="button"
                    aria-label={`Remove ${f.path}`}
                    className="text-subtle hover:text-fg"
                    onClick={() => {
                      const rest = files.filter((x) => x.path !== f.path);
                      setFiles(rest);
                      if (open === f.path) setOpen(rest[0]?.path ?? "");
                    }}
                  >
                    <X className="size-3.5" strokeWidth={1.5} />
                  </button>
                )}
              </span>
            ))}
            {adding === null ? (
              <button type="button" className={`${tab} text-subtle hover:text-fg`} onClick={() => setAdding("")} aria-label="Add a file" disabled={files.length >= MAX_FILES}>
                <Plus className="size-3.5" strokeWidth={1.5} />
              </button>
            ) : (
              <input
                autoFocus
                value={adding}
                onChange={(e) => setAdding(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") add();
                  if (e.key === "Escape") setAdding(null);
                }}
                onBlur={() => !adding?.trim() && setAdding(null)}
                placeholder="lib/util.ts"
                aria-label="New file's name"
                className={`${input} !py-0.5 w-36 font-mono !text-[12px]`}
              />
            )}
          </div>
          <span className="shrink-0 px-1 font-mono text-[11px] text-subtle tabular-nums">
            {files.length}/{MAX_FILES}
          </span>
          <button type="button" className={`${primary} !py-1 !text-[12px]`} disabled={busy || (!dirty && !!saved) || !!functionProblem(files)} onClick={() => void save()} title="⌘S">
            {busy ? "Deploying…" : dirty || !saved ? "Save and deploy" : "Saved"}
          </button>
        </div>
        <CodeArea key={current.path} value={current.text} onChange={edit} onSave={() => void save()} label={current.path} className="h-[420px]" />
      </section>
      <p className="text-[12px] text-muted">
        {error ? (
          <span className="text-danger">{error}</span>
        ) : (
          <>
            Saving uploads its files and deploys them to {env}. {scheduled ? "Each run on its schedule calls index.ts's default export once (its runs are on Jobs)" : "It answers every path with index.ts's default export"}; keys go in Variables, read from process.env. Imports without a package.json get one, each at its latest.
          </>
        )}
      </p>
      {!scheduled && <SendRequest service={service} env={env} />}
      <div className="grid gap-5 xl:grid-cols-2">
        {latest && <BuildLog key={latest.id} service={service} env={env} d={latest} />}
        <FunctionLog service={service} env={env} scheduled={scheduled} />
      </div>
    </div>
  );
}
