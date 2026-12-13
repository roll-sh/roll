import { useId, useState } from "react";
import { SERVICE_NAME, type Service } from "@/lib/apps-api";
import { functionProblem, makeFunction, SCHEDULED, scheduleProblem, STARTER } from "@/lib/apps-function";
import { input, primary } from "../ui";
import { CodeArea } from "./code-area";

const WHEN = [
  { scheduled: false, label: "On requests" },
  { scheduled: true, label: "On a schedule" },
] as const;

/** New → Function: a name and one file, deployed to production as a service of its own: a web service, or a cron whose runs call it once. */
export function NewFunction({ project, spot, onCreated }: { project: string; spot: { x: number; y: number }; onCreated: (s: Service) => void }) {
  const [name, setName] = useState("function");
  const [code, setCode] = useState(STARTER[0]!.text);
  const [scheduled, setScheduled] = useState(false);
  const [schedule, setSchedule] = useState("0 * * * *");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const why = useId();
  const files = [{ path: "index.ts", text: code }];
  const badSchedule = scheduled ? scheduleProblem(schedule) : null;
  const ready = SERVICE_NAME.test(name) && !functionProblem(files) && !badSchedule && !busy;
  const pick = (s: boolean) => {
    // An untouched starter follows the choice; an edited file stays.
    if (code === (s ? STARTER : SCHEDULED)[0]!.text) setCode((s ? SCHEDULED : STARTER)[0]!.text);
    setScheduled(s);
  };
  const make = async () => {
    if (!ready) return;
    setBusy(true);
    setError(null);
    try {
      onCreated((await makeFunction(project, name, files, spot, scheduled ? schedule.trim() : undefined)).service);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };
  return (
    <div className="space-y-3">
      <input value={name} onChange={(e) => setName(e.target.value.toLowerCase())} aria-label="Name" spellCheck={false} className={`${input} w-full font-mono`} />
      <div className="flex flex-wrap items-center gap-2">
        <div className="flex rounded-lg border border-line p-0.5" role="radiogroup" aria-label="Runs">
          {WHEN.map((w) => (
            <button key={w.label} type="button" role="radio" aria-checked={scheduled === w.scheduled} onClick={() => pick(w.scheduled)} className={`h-6 rounded-md px-2 text-[11.5px] transition-colors duration-150 ${scheduled === w.scheduled ? "bg-fg/[0.08] text-fg" : "text-muted hover:text-fg"}`}>
              {w.label}
            </button>
          ))}
        </div>
        {scheduled && <input value={schedule} onChange={(e) => setSchedule(e.target.value)} aria-label="Schedule" aria-invalid={!!badSchedule} aria-describedby={badSchedule ? why : undefined} title="Five cron fields in UTC (minute hour day month weekday), or @hourly, @daily…" spellCheck={false} className={`${input} !py-1 w-36 font-mono !text-[12px]`} />}
      </div>
      <div className="overflow-hidden rounded-lg border border-line bg-panel">
        <div className="border-b border-line px-3 py-1.5 font-mono text-[11.5px] text-muted">index.ts</div>
        <CodeArea value={code} onChange={setCode} onSave={() => void make()} label="index.ts" className="h-[260px]" />
      </div>
      {badSchedule && (
        <p id={why} className="text-[11.5px] text-danger">
          {badSchedule}
        </p>
      )}
      <p className="text-[11.5px] leading-relaxed text-muted">
        {scheduled ? "Each run calls its default export once, in UTC on that schedule; its runs and their output are on its Jobs tab." : "Answers every path with its default export."} Add files and edit it on its Code tab; each save deploys in seconds.
      </p>
      {error && <p className="rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-2 text-[11.5px] text-danger">{error}</p>}
      <button type="button" className={primary} disabled={!ready} onClick={() => void make()}>
        {busy ? "Deploying…" : "Deploy"}
      </button>
    </div>
  );
}
