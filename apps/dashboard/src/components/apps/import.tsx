import { FileUp } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { Service } from "@/lib/apps-api";
import { looksSecret } from "@/lib/secret-names";
import type { Template } from "@/lib/templates";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { refreshInventory } from "@/lib/workspace-store";
import { Label } from "../workspace/inspector";
import { Connecting } from "../loading";
import { applyImport, fileOf, readImport, stepLine, type ImportRead } from "./import-run";

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/**
 * New service's "From a file": a project's roll.toml or a Compose file, read by rolld, planned
 * against what the project has (as `roll up --all` plans it), and applied with the usual calls:
 * databases made and placed first, so their variables are in the services' first deploys.
 *
 * `repo`: its own roll.toml (a "deploy to roll" link), `git`: a public repository's by URL, or
 * `template`: a starter's; any of them read at
 * once, with no file to paste.
 */
export function ImportPane({ project, spot, onDone, repo, git, template }: { project: WorkspaceProject; spot: { x: number; y: number }; onDone: (made: Service[]) => void; repo?: string; git?: string; template?: Template }) {
  const [answers, setAnswers] = useState<Record<string, Record<string, string>>>({});
  const [text, setText] = useState("");
  const [filename, setFilename] = useState("");
  const [read, setRead] = useState<ImportRead | null>(null);
  const [busy, setBusy] = useState<"" | "reading" | "applying">("");
  const [step, setStep] = useState("");
  const [error, setError] = useState<string | null>(null);
  const picker = useRef<HTMLInputElement>(null);
  // Bumped on every change to the text: a read that answers after it is dropped.
  const gen = useRef(0);

  const look = async () => {
    const g = gen.current;
    setBusy("reading");
    setError(null);
    try {
      const now = await readImport(project, repo ? { repo } : git ? { git } : template ? { roll_toml: template.rollToml } : fileOf(text, filename));
      if (g === gen.current) setRead(now);
    } catch (e) {
      if (g === gen.current) {
        setRead(null);
        setError(message(e));
      }
    } finally {
      setBusy("");
    }
  };

  const apply = async () => {
    if (!read) return;
    setBusy("applying");
    setError(null);
    const made: Service[] = [];
    try {
      await applyImport({ project, read, spot, answers, step: setStep, made });
      void refreshInventory();
      onDone(made);
    } catch (e) {
      // What's made stays; importing again does only what's left.
      setError(message(e));
      setRead(null);
      void refreshInventory();
    } finally {
      setBusy("");
      setStep("");
    }
  };

  // A repo's or a template's file is read at once: nothing to paste.
  const given = repo ?? git ?? template?.id;
  useEffect(() => {
    if (given) void look();
    // Once per repo or template.
  }, [given]); // eslint-disable-line react-hooks/exhaustive-deps
  // Questions for the services it makes (one already here keeps its variables).
  const asks = read ? Object.entries(read.imp.apps).filter(([n]) => !read.have.services.has(n)).flatMap(([n, a]) => (a.ask ?? []).map((q) => ({ app: n, ...q }))) : [];
  const madeSecrets = read ? Object.entries(read.imp.apps).filter(([n]) => !read.have.services.has(n)).flatMap(([n, a]) => (a.generate ?? []).map((g) => `${n}: ${g}`)) : [];
  const unanswered = asks.some((q) => !(answers[q.app]?.[q.name] ?? q.default ?? "").trim());
  const stops = read?.steps.some((s) => s.op === "conflict") ?? false;
  const todo = read?.steps.filter((s) => s.op !== "have-db" && s.op !== "have-service" && s.op !== "note").length ?? 0;

  return (
    <>
      {repo || git ? (
        <p className="text-[12px] text-muted">
          <span className="font-mono text-fg">{repo ?? git}</span>'s roll.toml, read by rolld; nothing is made until you apply.
        </p>
      ) : template ? (
        <details className="text-[12px] text-muted">
          <summary className="cursor-pointer select-none">The {template.name} template's roll.toml: nothing is made until you apply</summary>
          <pre className="mt-2 overflow-x-auto rounded-lg border border-line bg-canvas px-3 py-2 font-mono text-[12.5px] leading-relaxed text-fg">{template.rollToml}</pre>
        </details>
      ) : (
      <>
      <p className="mb-2 text-[12px] leading-relaxed text-pretty text-muted">Paste a roll.toml, a Compose file, or a render.yaml, fly.toml, railway.json or app.json. You see what it makes before anything is made.</p>
      <textarea
        value={text}
        onChange={(e) => {
          setText(e.target.value);
          // Typed or pasted over: what it is comes from the text now, not the file opened before.
          setFilename("");
          setRead(null);
          gen.current++;
        }}
        placeholder={'[apps.web]\nimage = "ghcr.io/acme/web:1"\nlinks = ["db"]\n[databases.db]\nkind = "postgres"'}
        spellCheck={false}
        rows={9}
        aria-label="roll.toml or Compose file"
        className="w-full resize-y rounded-lg border border-line-2 bg-canvas px-2.5 py-2 font-mono text-[12px] outline-none placeholder:text-subtle focus:border-accent/60"
      />
      <div className="mt-2 flex items-center gap-2">
        <input
          ref={picker}
          type="file"
          accept=".toml,.yaml,.yml"
          className="hidden"
          onChange={async (e) => {
            const f = e.target.files?.[0];
            if (!f) return;
            setFilename(f.name);
            setText(await f.text());
            setRead(null);
            gen.current++;
            e.target.value = "";
          }}
        />
        <button type="button" onClick={() => picker.current?.click()} className="inline-flex h-7 items-center gap-1.5 rounded-md border border-line-2 px-2 text-[12px] text-muted hover:text-fg">
          <FileUp className="size-3.5" /> Open a file
        </button>
        {filename && <span title={filename} className="truncate font-mono text-[12px] text-subtle">{filename}</span>}
        <button type="button" disabled={!text.trim() || busy !== ""} onClick={() => void look()} className="ml-auto inline-flex h-7 items-center rounded-md bg-fg/[0.07] px-2.5 text-[12px] text-fg hover:bg-fg/[0.1] disabled:opacity-50">
          {busy === "reading" ? <span className="shimmer">Reading…</span> : "Read it"}
        </button>
      </div>
      </>
      )}
      {given && busy === "reading" && <div className="mt-2 text-[12px] text-subtle"><Connecting shape="lines" rows={2} label="Reading it…" /></div>}
      {error && <p className="mt-2 text-[12.5px] text-danger">{error}</p>}
      {read && (
        <div className="rise mt-3">
          <Label>What it does</Label>
          <ul className="space-y-0.5 font-mono text-[12.5px]">
            {read.steps.map((s, i) => {
              const l = stepLine(s);
              return (
                <li key={i} className={`flex gap-2 ${s.op === "conflict" ? "text-danger" : l.mark === "=" ? "text-subtle" : "text-fg"}`}>
                  <span className={`w-3 shrink-0 ${l.mark === "+" || l.mark === "↑" ? "text-accent" : ""}`}>{l.mark}</span>
                  <span className="min-w-0 break-words">{l.text}</span>
                </li>
              );
            })}
          </ul>
          {read.imp.notes.length > 0 && (
            <ul className="mt-2 space-y-0.5 text-[12px] leading-relaxed text-muted">
              {read.imp.notes.map((n) => (
                <li key={n}>{n}</li>
              ))}
            </ul>
          )}
          {asks.length > 0 && (
            <div className="mt-3">
              <Label>It asks</Label>
              <div className="space-y-2">
                {asks.map((q) => (
                  <label key={`${q.app}.${q.name}`} className="block">
                    <span className="text-[12.5px] text-muted">
                      <span className="font-mono text-fg">{q.name}</span> for {q.app}: {q.ask}
                    </span>
                    <input
                      value={answers[q.app]?.[q.name] ?? q.default ?? ""}
                      onChange={(e) => setAnswers((all) => ({ ...all, [q.app]: { ...all[q.app], [q.name]: e.target.value } }))}
                      spellCheck={false}
                      autoComplete="off"
                      type={looksSecret(q.name) ? "password" : "text"}
                      aria-label={`${q.name} for ${q.app}`}
                      className="mt-1 h-8 w-full rounded-md border border-line-2 bg-canvas px-2 font-mono text-[12px] outline-none focus:border-accent/60"
                    />
                  </label>
                ))}
              </div>
            </div>
          )}
          {madeSecrets.length > 0 && <p className="mt-2 text-[12px] text-subtle">Made for you, once, never shown: {madeSecrets.join(", ")}</p>}
          {!given && !("roll_toml" in fileOf(text, filename)) && (
            <a
              href={`data:text/plain;charset=utf-8,${encodeURIComponent(read.imp.roll_toml)}`}
              download="roll.toml"
              className="mt-2 inline-block text-[12.5px] text-accent hover:underline"
            >
              Save it as roll.toml
            </a>
          )}
          <div className="mt-3 flex items-center gap-2">
            {step ? <span className="shimmer text-[12.5px] text-muted">{step}</span> : <span className="text-[12px] text-subtle">{stops ? "Rename the service in the file, or in roll, then read it again." : todo ? "Nothing is ever deleted: what the file leaves out stays." : "Everything in it is already here."}</span>}
            <button type="button" disabled={stops || !todo || unanswered || busy !== ""} onClick={() => void apply()} className="ml-auto inline-flex h-7 items-center rounded-md bg-fg px-2.5 text-[12px] font-medium text-bg disabled:opacity-50">
              {busy === "applying" ? "Applying…" : "Apply"}
            </button>
          </div>
        </div>
      )}
    </>
  );
}
