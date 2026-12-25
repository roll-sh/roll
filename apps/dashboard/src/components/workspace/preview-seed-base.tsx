import { AlertTriangle } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { PreviewJob, SeedBaseCheck, SeedBaseStop } from "@/lib/previews-api";
import { Switch } from "../ui";

/** What roll said about the saved `seed.base` (`GET …/seed-base`), or why it couldn't say;
 *  `saved`: said by the save that just went through, so it's brought into view. */
export type SeedBaseSaid = { check?: SeedBaseCheck; error?: string; saved?: boolean };

/** The seed with `base` and `inputs` as given, left out when off or empty, as roll answers them
 *  (so a switch turned on and off again changes nothing). */
function withBase(seed: PreviewJob, base: boolean, inputs: string[]): PreviewJob {
  const { base: _base, inputs: _inputs, ...rest } = seed;
  return { ...rest, ...(base ? { base } : {}), ...(inputs.length ? { inputs } : {}) };
}

/** One of roll's stops or notes in words a person can act on here (roll's own `why` for one this
 *  form has no words for). `name`: a resource's name on the canvas, from its `kind:ref`. */
export function seedBaseLine(x: SeedBaseStop, name: (resource: string) => string): string {
  const resource = x.resource ? name(x.resource) : "";
  switch (x.code) {
    case "no_data":
      return "Previews branch no data here, so there is nothing to seed a base of.";
    case "kind":
      return `${resource} can't be branched from a seeded base (only Postgres can, so far). Set it to Skip under Data, or every preview runs the seed on its own data.`;
    case "mode":
      return `${resource} isn't branched in full. Set it to Branch under Data, or every preview runs the seed on its own data.`;
    case "no_masked_base":
      return `${resource} is masked, and this roll keeps no masked bases to seed on (ROLL_PREVIEWS_MASK_BASE_HOURS=0). Its operator turns them on; until then every preview runs the seed on its own data.`;
    case "data_at":
      return 'Previews get their data as of an earlier time. Clear "Data as of" under Data to branch from a seeded base.';
    case "no_head":
      return `${x.repo}'s default branch has no head yet. Push to it; until then its previews run the seed on their own data.`;
    case "input_missing":
      return `${x.path} isn't a file at the head of ${x.repo}'s default branch (or is over 16 MiB), so the base isn't keyed by what it holds. Check its path.`;
    case "no_inputs":
      return `No inputs are named and ${x.repo}'s roll.toml has no [preview] section, so the base is keyed by the seed's image and command alone: a change to the files it reads makes no new base. Name them above.`;
    default:
      return x.why;
  }
}

/** `seed.base` in the preview rules (docs/previews.md, "Seeded once, branched many"): its switch,
 *  the files it's keyed by, and what roll said would stop the saved one. */
export function SeedBase({ seed, onChange, said, name }: { seed: PreviewJob | null; onChange: (seed: PreviewJob) => void; said: SeedBaseSaid | null; name: (resource: string) => string }) {
  // The inputs as typed: a line being typed isn't dropped for being empty.
  const [lines, setLines] = useState((seed?.inputs ?? []).join("\n"));
  const inputs = (text: string) =>
    text
      .split("\n")
      .map((l) => l.trim())
      .filter(Boolean);
  const on = seed?.base ?? false;
  return (
    <div className="grid gap-2">
      <label className={`flex items-start gap-3 ${seed ? "cursor-pointer" : ""}`}>
        <span className="min-w-0 flex-1">
          <span className="block text-[13.5px] font-medium">Seed once, branch many</span>
          <span className="block text-[12.5px] text-subtle">
            {seed
              ? "The seed runs once, at the default branch's head, into a seeded base. A preview whose data is all fresh branches from it and runs no seed. Leave it off for a seed that writes a preview's own URL into its rows."
              : "Give the seed its image and command first: this runs that seed once for every preview."}
          </span>
        </span>
        <Switch checked={on} disabled={!seed} onChange={(v) => seed && onChange(withBase(seed, v, inputs(lines)))} />
      </label>
      {seed && on && (
        <label className="block">
          <span className="mb-1 block text-[13px] font-medium">Seed inputs</span>
          <textarea
            aria-label="Seed inputs"
            value={lines}
            onChange={(e) => {
              setLines(e.target.value);
              onChange(withBase(seed, true, inputs(e.target.value)));
            }}
            rows={2}
            placeholder="seed/data.sql"
            className="w-full rounded-lg border border-line-2 bg-canvas px-2.5 py-1.5 font-mono text-[13px] outline-none transition-colors focus:border-accent/60"
            spellCheck={false}
          />
          <span className="mt-1 block text-[12.5px] text-subtle">
            The files the seed reads, one path a line (32 at most). A new one on the default branch makes a new base, and a pull request that changes one runs its own seed. Empty: roll.toml's [preview] section.
          </span>
        </label>
      )}
      {on && said && <Said said={said} name={name} />}
    </div>
  );
}

/** What roll said about the saved rules' seeded base: what's known, never that a preview will use it. */
function Said({ said, name }: { said: SeedBaseSaid; name: (resource: string) => string }) {
  const box = useRef<HTMLDivElement>(null);
  // Save is at the form's foot: what it said is up here.
  useEffect(() => {
    if (said.saved) box.current?.scrollIntoView?.({ block: "center" });
  }, [said]);
  const { check } = said;
  const lead = said.saved ? "Saved. " : "";
  return (
    <div ref={box} role="status" className="space-y-1.5 rounded-lg border border-line-2 bg-canvas px-2.5 py-2 text-[13px] text-soft">
      {check ? (
        <>
          <p className="font-medium text-fg">
            {lead}
            {check.stops.length === 0
              ? "Nothing in the saved rules stops a seeded base."
              : check.stops.some((x) => !x.repo)
                ? "As the saved rules stand, no preview would branch from a seeded base:"
                : "As things stand, some previews wouldn't branch from a seeded base:"}
          </p>
          {check.stops.map((x) => (
            <p key={`${x.code} ${x.resource ?? x.repo}`} className="flex gap-1.5">
              <AlertTriangle className="mt-px size-3.5 shrink-0" strokeWidth={1.5} />
              {seedBaseLine(x, name)}
            </p>
          ))}
          {check.notes.map((x) => (
            <p key={`${x.code} ${x.repo} ${x.path}`}>{seedBaseLine(x, name)}</p>
          ))}
          <p className="text-subtle">
            Each preview decides when it's made: one whose pull request changes the seed's inputs, or whose data isn't all fresh, runs the seed on its own data.
          </p>
        </>
      ) : (
        <p>
          {lead}What would stop its seeded base couldn't be read: {said.error}
        </p>
      )}
    </div>
  );
}
