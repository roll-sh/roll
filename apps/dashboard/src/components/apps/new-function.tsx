import { useState } from "react";
import { SERVICE_NAME, type Service } from "@/lib/apps-api";
import { functionProblem, makeFunction, STARTER } from "@/lib/apps-function";
import { input, primary } from "../ui";
import { CodeArea } from "./code-area";

/** New → Function: a name and one file, deployed to production as a service of its own. */
export function NewFunction({ project, spot, onCreated }: { project: string; spot: { x: number; y: number }; onCreated: (s: Service) => void }) {
  const [name, setName] = useState("function");
  const [code, setCode] = useState(STARTER[0]!.text);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const files = [{ path: "index.ts", text: code }];
  const ready = SERVICE_NAME.test(name) && !functionProblem(files) && !busy;
  const make = async () => {
    if (!ready) return;
    setBusy(true);
    setError(null);
    try {
      onCreated((await makeFunction(project, name, files, spot)).service);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };
  return (
    <div className="space-y-3">
      <input value={name} onChange={(e) => setName(e.target.value.toLowerCase())} aria-label="Name" spellCheck={false} className={`${input} w-full font-mono`} />
      <div className="overflow-hidden rounded-lg border border-line bg-panel">
        <div className="border-b border-line px-3 py-1.5 font-mono text-[11.5px] text-muted">index.ts</div>
        <CodeArea value={code} onChange={setCode} onSave={() => void make()} label="index.ts" className="h-[260px]" />
      </div>
      <p className="text-[11.5px] leading-relaxed text-muted">Answers every path with its default export. Add files and edit it on its Code tab; each save deploys in seconds.</p>
      {error && <p className="rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-2 text-[11.5px] text-danger">{error}</p>}
      <button type="button" className={primary} disabled={!ready} onClick={() => void make()}>
        {busy ? "Deploying…" : "Deploy"}
      </button>
    </div>
  );
}
