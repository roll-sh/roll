import { useMemo, useState } from "react";
import { EXAMPLE_WORKFLOW, exampleJobs, MACHINES, onGitHub, onRoll, PLANS, readWorkflow, usd, type CiJob, type Machine, type PlanId } from "@/lib/tools/actions";
import { CI_OPEN, PLANS_OPEN } from "@/lib/plans";
import { words } from "@/lib/tools/words/github-actions-cost";
import { WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import { useHash } from "./hash";
import { Asked, Copy, Editor, Mistakes, Pick, Read, Slide, Switch, ToolPage } from "./kit";
import { Receipt, Row } from "./receipt";
import "./cost.css";

const cents = (n: number) => Math.round(n * 100) / 100;
const count = (n: number) => Math.round(n).toLocaleString("en-US");

export function CostPage({ now }: { now: number }) {
  const [text, setText] = useState(EXAMPLE_WORKFLOW);
  const [jobs, setJobs] = useState(() => exampleJobs(now));
  const [runs, setRuns] = useState(400);
  const [plan, setPlan] = useState<PlanId>("free");
  const [open, setOpen] = useState(false);
  const read = useMemo(() => readWorkflow(text, now), [text, now]);
  const bad = "error" in read ? read : null;

  // A link has the jobs' names and numbers. The workflow itself stays here: its steps are nobody else's business.
  useHash({ runs: String(runs), plan, ...(open ? { public: "1" } : {}), jobs: jobs.map((j) => [j.name.replace(/[~|]/g, "-"), j.machine, j.copies, j.minutes].join("~")).join("|") }, (was) => {
    const r = Number(was.get("runs"));
    if (r >= 1 && r <= 100_000) setRuns(Math.round(r));
    if (was.get("plan")! in PLANS) setPlan(was.get("plan") as PlanId);
    setOpen(was.get("public") === "1");
    const given = (was.get("jobs") ?? "").split("|").slice(0, 60).flatMap((j): CiJob[] => {
      const [name, machine, copies, minutes] = j.split("~");
      return name && machine && machine in MACHINES && Number(copies) >= 1 && Number(minutes) > 0 ? [{ name: name.slice(0, 80), machine: machine as Machine, copies: Math.min(4096, Number(copies)), minutes: Math.min(360, Number(minutes)), label: "" }] : [];
    });
    if (given.length) {
      setJobs(given);
      setText("");
    }
  });

  const paste = (t: string) => {
    setText(t);
    const w = readWorkflow(t, now);
    if ("error" in w) return;
    setJobs(w.jobs.map((j) => ({ ...j, minutes: jobs.find((o) => o.name === j.name)?.minutes ?? j.minutes })));
    if (w.scheduled) setRuns(Math.min(100_000, w.scheduled));
  };
  const change = (i: number, to: Partial<CiJob>) => setJobs(jobs.map((j, n) => (n === i ? { ...j, ...to } : j)));

  const gh = onGitHub(jobs, runs, plan, open);
  const roll = onRoll(jobs, runs, plan, open);
  const ran = jobs.reduce((a, j) => a + j.minutes * j.copies, 0) * runs;
  const billed = gh.lines.reduce((a, l) => a + l.minutes, 0);
  const moving = roll.lines.filter((l) => l.runsOn);
  // What a row has to say so that the receipt adds up to the cent it shows.
  const rest = cents(roll.atRoll) - moving.reduce((a, l) => a + cents(l.usd), 0);
  const matrix = jobs.some((j, i) => roll.lines[i]!.runsOn && /\(/.test(j.name));

  return (
    <ToolPage slug="github-actions-cost" words={words} hue="var(--kind-ci-mark)">
      <div className={`${WRAP} tl-cost`}>
        <div className="min-w-0 space-y-7">
          <div>
            <h2 className="tl-cost-h">Jobs, and how long each takes</h2>
            <ul className="mt-2">
              {jobs.map((j, i) => (
                <li key={`${j.name}-${i}`} className="tl-cost-job">
                  <span className="min-w-0 truncate font-mono text-[13px]" title={j.name}>{j.name}</span>
                  <select aria-label={`Machine of ${j.name}`} value={j.machine} onChange={(e) => change(i, { machine: e.target.value as Machine, label: "" })} className="tl-select">
                    {Object.entries(MACHINES).map(([id, m]) => <option key={id} value={id}>{m.name}</option>)}
                  </select>
                  <label className="tl-cost-n"><input aria-label={`Copies of ${j.name}`} type="number" min={1} max={4096} value={j.copies} onChange={(e) => change(i, { copies: Math.min(4096, Math.max(1, Math.round(Number(e.target.value)) || 1)) })} /><span>×</span></label>
                  <label className="tl-cost-n"><input aria-label={`Minutes of ${j.name}`} type="number" min={0.1} max={360} step={0.1} value={j.minutes} onChange={(e) => change(i, { minutes: Math.min(360, Math.max(0, Number(e.target.value) || 0)) })} /><span>min</span></label>
                  <button type="button" aria-label={`Remove ${j.name}`} onClick={() => setJobs(jobs.filter((_, n) => n !== i))} className={`size-8 rounded-md text-subtle transition-colors hover:text-fg ${FOCUS}`}>×</button>
                </li>
              ))}
            </ul>
            <button type="button" onClick={() => setJobs([...jobs, { name: `job ${jobs.length + 1}`, machine: "linux", copies: 1, minutes: 3, label: "" }])} className={`mt-2 rounded text-[13px] text-accent hover:underline ${FOCUS}`}>Add a job</button>
          </div>
          <div className="grid gap-x-10 gap-y-5 sm:grid-cols-2">
            <Slide label="Runs a month" value={runs} min={1} max={100_000} log set={setRuns} />
            <div className="space-y-2.5">
              <Pick label="Your GitHub plan" of={Object.entries(PLANS).map(([id, p]) => [id as PlanId, p.name.replace(" Cloud", "")] as const)} at={plan} pick={setPlan} className="-ml-2" />
              <Switch on={open} set={setOpen}>Public repository</Switch>
            </div>
          </div>
          <div>
            <h2 className="tl-cost-h mb-2.5">Or paste a workflow from .github/workflows</h2>
            <Editor label="A GitHub Actions workflow" value={text} set={paste} numbers={(n) => (bad?.line === n ? "bad" : undefined)} least={10} hint={"name: CI\non: push\njobs:\n  …"} className="tl-cost-yaml" />
            <div aria-live="polite" className="mt-2.5 space-y-1.5 text-[13px] leading-relaxed text-muted">
              {bad ? text.trim() && <p className="text-danger">{bad.line ? `Line ${bad.line}. ` : ""}{bad.error}</p> : "jobs" in read && (
                <>
                  {read.scheduled && <p>Its schedule runs it {count(read.scheduled)} times in 30 days.</p>}
                  {read.notes.map((n) => <p key={n}>{n}</p>)}
                </>
              )}
            </div>
          </div>
        </div>

        <div className="tl-cost-till">
          <h2 className="sr-only">The month’s bill</h2>
          <Receipt head="GitHub Actions" sub={`${count(runs)} runs, ${open ? "public" : "private"} repository`}>
            {gh.lines.map((l, i) => (
              <Row key={i} name={<>{l.job.name}{l.job.copies > 1 && `\u00a0×\u00a0${l.job.copies}`}</>} note={`${count(l.minutes)} min at $${MACHINES[l.job.machine].rate.toFixed(3)}`} sum={usd(l.usd)} />
            ))}
            {gh.included > 0 && <Row name={`In ${PLANS[plan].name}`} sum={`−${usd(gh.included)}`} />}
            <Row strong name="A month" sum={usd(gh.total)} />
            <p className="tl-receipt-foot">{billed > ran + 0.5 ? `Your jobs ran ${count(ran)} minutes. Rounded up job by job, that’s ${count(billed)}.` : `${count(billed)} minutes.`}</p>
          </Receipt>
          <Receipt head="The same on roll" sub="roll’s prices" className="tl-cost-second">
            {moving.map((l, i) => <Row key={i} name={<>{l.job.name}{l.job.copies > 1 && `\u00a0×\u00a0${l.job.copies}`}</>} note={`${count(l.minutes)} min on ${l.runsOn}`} sum={usd(l.usd)} />)}
            {moving.length > 0 && Math.abs(rest) >= 0.005 && <Row name={roll.plan.price ? `With ${roll.plan.name}, ${usd(roll.plan.price)}` : `In Free’s ${count(roll.plan.minutes)} minutes`} note={roll.plan.price ? `${count(roll.plan.minutes)} minutes and ${usd(roll.plan.usage)} of usage are in it` : undefined} sum={`${rest < 0 ? "−" : "+"}${usd(Math.abs(rest))}`} />}
            {roll.lines.some((l) => !l.runsOn) && <Row name="Stays at GitHub" note={roll.lines.filter((l) => !l.runsOn).map((l) => l.job.name).join(", ")} sum={usd(roll.stays)} />}
            <Row strong name="A month" sum={usd(roll.total)} />
            <p className="tl-receipt-foot">
              {moving.length ? "No rounding: jobs are billed by the millisecond." : "None of these jobs can move: roll runs Linux on x64."}{" "}
              {matrix && "A machine that comes from a matrix is a line you change by hand. "}{[!CI_OPEN && "CI on roll isn’t open to everyone yet.", !PLANS_OPEN && "Paid plans can’t be bought yet."].filter(Boolean).join(" ")}
            </p>
          </Receipt>
          <div className="tl-cost-share"><Copy label="Copy a link to this bill" text={() => window.location.href} /></div>
        </div>
      </div>

      <div className="border-t border-line">
        <Mistakes words={words} look="rows" />
        <Read words={words} look="right" />
        <Asked words={words} look="pairs" />
      </div>
    </ToolPage>
  );
}
