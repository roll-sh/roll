import { FileUp } from "lucide-react";
import { useMemo, useRef, useState } from "react";
import { needsApproval, type Environment, type FileDiff, type Secret } from "@/lib/secrets-api";
import { parseDotenv, parseJsonExport, previewImport } from "@/lib/secrets-dotenv";
import { Dialog } from "../agents/ui/dialog";
import { Switch } from "../agents/ui/switch";
import { useSecrets } from "./secrets-page";
import { button, ErrorNote, errorText, ghost, primary, textareaField } from "./ui";

const ACTION_TONE = { new: "text-ok", replace: "text-accent", skip: "text-subtle" } as const;

/**
 * Bulk paste: a `.env` file, previewed here (which keys are new, replaced or skipped against the
 * folder), then imported by the server as one change. The text is dropped when the dialog closes.
 */
export function ImportDialog({
  open,
  onClose,
  env,
  path,
  current,
  onImported,
}: {
  open: boolean;
  onClose: () => void;
  env: Environment;
  path: string;
  current: Secret[];
  onImported: (summary: string, warnings: string[]) => void;
}) {
  const [n, setN] = useState(0);
  return (
    <Dialog
      open={open}
      onClose={onClose}
      onExited={() => setN((k) => k + 1)}
      title={`Paste a .env into ${env.name}`}
      lead={`Into ${path}. Paste or drop a .env (each line KEY=value; comments above a key become its comment), or a Doppler or Infisical JSON export.`}
      className="w-[min(640px,100%)]"
    >
      <Form key={n} env={env} path={path} current={current} onClose={onClose} onImported={onImported} />
    </Dialog>
  );
}

function Form({ env, path, current, onClose, onImported }: { env: Environment; path: string; current: Secret[]; onClose: () => void; onImported: (summary: string, warnings: string[]) => void }) {
  const { api, project } = useSecrets();
  const [text, setText] = useState("");
  const [overwrite, setOverwrite] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [needsRequest, setNeedsRequest] = useState(false);
  const [dragging, setDragging] = useState(false);
  const file = useRef<HTMLInputElement>(null);
  /** Skipped keys checked against the folder by fingerprint (`…/diff`, audited): asked for, never on each keystroke. */
  const [checked, setChecked] = useState<{ text: string; diff: FileDiff } | null>(null);
  // A JSON export goes to the server as JSON; anything else is a .env, its bad lines skipped.
  const json = useMemo(() => parseJsonExport(text), [text]);
  const parsed = useMemo(() => (json ? { entries: json.entries, errors: [], dotenv: "" } : parseDotenv(text)), [json, text]);
  const source = json ? { json: json.json } : { dotenv: parsed.dotenv };
  const rows = useMemo(() => previewImport(parsed.entries, current, overwrite), [parsed.entries, current, overwrite]);
  const writes = rows.filter((r) => r.action !== "skip").length;
  const skips = rows.filter((r) => r.action === "skip").length;
  const diff = checked?.text === text ? checked.diff : null;
  const same = new Set(diff?.same ?? []);

  const read = async (f: File | undefined) => {
    if (!f) return;
    // A file this big isn't a .env: the server takes at most 64 KiB a value.
    if (f.size > 4 * 1024 * 1024) return setError(`${f.name} is ${Math.round(f.size / 1024 / 1024)} MiB: not a .env or a JSON export`);
    setError(null);
    setText(await f.text());
  };
  const check = async () => {
    setError(null);
    try {
      setChecked({ text, diff: await api.diffFile(env.slug, { ...source, path }) });
    } catch (e) {
      setError(errorText(e));
    }
  };

  const run = async (asRequest: boolean) => {
    setBusy(true);
    setError(null);
    const body = { ...source, path, overwrite, message: `imported ${writes} ${writes === 1 ? "key" : "keys"} from ${json ? "a JSON export" : "a .env"}` };
    try {
      if (asRequest) {
        const r = await api.importAsRequest(env.slug, body);
        onImported(`Opened change request ${r.request.id} for ${r.request.items.length} keys${r.skipped.length ? `, skipped ${r.skipped.length}` : ""}`, []);
      } else {
        const r = await api.importDotenv(env.slug, body);
        onImported(`Imported ${r.items.length} ${r.items.length === 1 ? "key" : "keys"}${r.change ? ` as change #${r.change.seq}` : ""}${r.skipped.length ? `, skipped ${r.skipped.length} that exist` : ""}`, r.warnings);
      }
      setText("");
      onClose();
    } catch (e) {
      if (needsApproval(e)) setNeedsRequest(true);
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="space-y-3">
      <textarea
        autoFocus
        value={text}
        onChange={(e) => setText(e.target.value)}
        onDragOver={(e) => {
          if (!e.dataTransfer.types.includes("Files")) return;
          e.preventDefault();
          setDragging(true);
        }}
        onDragLeave={() => setDragging(false)}
        onDrop={(e) => {
          if (!e.dataTransfer.files.length) return;
          e.preventDefault();
          setDragging(false);
          void read(e.dataTransfer.files[0]);
        }}
        rows={8}
        spellCheck={false}
        autoComplete="off"
        placeholder={"# the database\nDATABASE_URL=postgres://…\nSTRIPE_KEY=sk_live_…\n\nor drop a .env or JSON file here"}
        aria-label=".env contents"
        className={`${textareaField} resize-y font-mono text-[12px] leading-relaxed ${dragging ? "border-accent/60" : ""}`}
      />
      <div className="flex flex-wrap items-center gap-2">
        <button type="button" className={button} onClick={() => file.current?.click()}>
          <FileUp className="size-3.5" /> Choose a file…
        </button>
        <input ref={file} type="file" accept=".env,.json,.txt,text/plain,application/json" className="hidden" onChange={(e) => void read(e.target.files?.[0])} />
        {json && <span className="text-[11.5px] text-muted">A JSON export: {json.entries.length} keys</span>}
      </div>
      {parsed.errors.length > 0 && (
        <div className="text-[11.5px] text-danger" role="note">
          {parsed.errors.length === 1 ? "Skipped a line it can't read" : `Skipped ${parsed.errors.length} lines it can't read`}, and imports the rest:
          <ul className="mt-0.5 list-inside list-disc">
            {parsed.errors.slice(0, 5).map((e) => (
              <li key={e}>{e}</li>
            ))}
            {parsed.errors.length > 5 && <li>and {parsed.errors.length - 5} more</li>}
          </ul>
        </div>
      )}
      {!text && (
        <details className="text-[11.5px] text-subtle">
          <summary className="cursor-pointer text-muted hover:text-fg">Moving from Doppler, Vault, Infisical or AWS?</summary>
          <p className="mt-1.5">From a terminal, with your own token (read on your machine, never through roll's server), one change per environment:</p>
          <pre className="mt-1.5 overflow-x-auto rounded-md border border-line-2 bg-panel-2 px-2 py-1.5 font-mono text-[11px] text-fg">
            {`roll secrets import -p ${project.name} --from doppler --source <doppler project> --map dev=development,prd=production
roll secrets import -p ${project.name} --from vault --source secret/<app> --recursive -e ${env.slug}
roll secrets import -p ${project.name} --from infisical --source <workspace id>/<env> -e ${env.slug}
roll secrets import -p ${project.name} --from aws --source <prefix>/ -e ${env.slug}`}
          </pre>
        </details>
      )}
      {rows.length > 0 && (
        <div className="max-h-56 overflow-y-auto rounded-lg border border-line-2 bg-panel px-2.5 py-1 inset-shadow-highlight">
          {rows.map((r) => (
            <div key={r.key} className="flex items-center gap-2 py-1 text-[12px]">
              <span className={`w-14 shrink-0 text-[11px] font-medium ${ACTION_TONE[r.action]}`}>{r.action === "replace" ? "replace" : r.action}</span>
              <span title={r.key} className="min-w-0 flex-1 truncate font-mono">{r.key}</span>
              {r.action === "skip" && diff && <span className={`shrink-0 text-[11px] ${same.has(r.key) ? "text-subtle" : "text-soft"}`}>{same.has(r.key) ? "same value" : "differs"}</span>}
              {r.over && <span className="truncate text-[11px] text-subtle">overrides the key {r.over}</span>}
              <span className="font-mono text-[10.5px] text-faint">line {r.line}</span>
            </div>
          ))}
        </div>
      )}
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <label className="flex items-center gap-2 text-[12px] text-muted">
          <Switch size="sm" checked={overwrite} onCheckedChange={setOverwrite} />
          Replace keys that exist (otherwise they're skipped)
        </label>
        {skips > 0 && !overwrite && !diff && (
          <button type="button" className="text-[11.5px] text-accent hover:underline" onClick={check} title="Compares the skipped keys' values with the folder's by fingerprint (audited); no value is shown">
            Which skipped keys differ?
          </button>
        )}
      </div>
      <ErrorNote error={error} />
      <div className="flex items-center justify-end gap-2 border-t border-line pt-3">
        <span className="mr-auto text-[11.5px] text-subtle">
          {rows.length > 0 && `${rows.filter((r) => r.action === "new").length} new · ${rows.filter((r) => r.action === "replace").length} replaced · ${rows.filter((r) => r.action === "skip").length} skipped`}
        </span>
        <button className={ghost} onClick={onClose}>
          Cancel
        </button>
        {needsRequest ? (
          <button className={primary} disabled={busy || !writes} onClick={() => run(true)}>
            Open a change request
          </button>
        ) : (
          <button className={primary} disabled={busy || !writes} onClick={() => run(false)}>
            {busy ? "Importing…" : `Import ${writes || ""}`.trim()}
          </button>
        )}
      </div>
    </div>
  );
}
