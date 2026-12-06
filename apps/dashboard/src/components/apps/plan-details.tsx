import { ChevronRight } from "lucide-react";
import { useState } from "react";
import type { Plan } from "@/lib/apps-api";
import { Label, Rows } from "../workspace/sheet-rows";

/*
 * A build plan as roll detected it: New service shows it before the first deploy, a deployment's
 * details after. Its own module: the service page shows it without loading New service (and the
 * clients its import panel brings).
 */

export function PlanDetails({ plan }: { plan: Plan }) {
  return (
    <>
      <Label>Build plan</Label>
      <PlanBody plan={plan} />
    </>
  );
}

export function PlanBody({ plan }: { plan: Plan }) {
  const rows: [string, string][] = [
    ["provider", plan.provider + (plan.language_version ? ` ${plan.language_version}` : "")],
    ["framework", plan.framework ?? "—"],
    ...(plan.install ? ([["install", plan.install]] as [string, string][]) : []),
    ...(plan.build ? ([["build", plan.build]] as [string, string][]) : []),
    ["start", plan.start ?? "the image's command"],
    ["port", String(plan.port)],
  ];
  return (
    <>
      <Rows rows={rows} />
      {plan.notes.length > 0 && (
        <ul className="mt-2 space-y-0.5 text-[11px] text-subtle">
          {plan.notes.map((n) => (
            <li key={n}>· {n}</li>
          ))}
        </ul>
      )}
      <Dockerfile text={plan.dockerfile} generated={plan.provider !== "dockerfile"} />
    </>
  );
}

/** The Dockerfile behind a build, in a disclosure that animates its height. */
export function Dockerfile({ text, generated }: { text: string; generated: boolean }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="mt-2 rounded-lg border border-line-2 bg-raised inset-shadow-highlight">
      <button onClick={() => setOpen((o) => !o)} aria-expanded={open} className="flex w-full items-center gap-1.5 px-2.5 py-1.5 text-left text-[11.5px] text-muted hover:text-fg">
        <ChevronRight className={`size-3.5 transition-transform duration-150 motion-reduce:transition-none ${open ? "rotate-90" : ""}`} />
        Dockerfile
        <span className="ml-auto font-mono text-[10.5px] text-subtle">{generated ? "generated" : "the repo's own"}</span>
      </button>
      <div className={`grid transition-[grid-template-rows] duration-200 ease-out-soft motion-reduce:transition-none ${open ? "grid-rows-[1fr]" : "grid-rows-[0fr]"}`}>
        <div className="overflow-hidden">
          <pre className="max-h-72 overflow-auto border-t border-line px-2.5 py-2 font-mono text-[10.5px] leading-relaxed whitespace-pre text-soft">{text}</pre>
        </div>
      </div>
    </div>
  );
}
