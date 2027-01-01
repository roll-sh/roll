import { useMemo, useState } from "react";
import { BOTH, CRAWLERS, EXAMPLE_ROBOTS, lostRules, parseRobots, verdict, writeRobots, type Choice, type Crawler, type Job, type Verdict } from "@/lib/tools/crawlers";
import { words } from "@/lib/tools/words/ai-crawlers";
import { WRAP } from "../layout";
import { CrawlerHead } from "./heads";
import { useHash } from "./hash";
import { Asked, Copy, Editor, Line, Mistakes, Pick, Read, Switch, ToolPage } from "./kit";
import "./crawlers.css";

const YARDS: readonly { job: Job; name: string; says: string }[] = [
  { job: "search", name: "AI search", says: "They find your pages, so an assistant can send people to you." },
  { job: "answers", name: "Somebody’s question", says: "They open one page because a person asked about it." },
  { job: "training", name: "Training", says: "They collect text to teach a model." },
];

function Yard({ name, says, all, lines, on, set }: { name: string; says: string; all: { c: Crawler; v: Verdict }[]; /** Say which line kept each out. */ lines: boolean; on: boolean; set: (on: boolean) => void }) {
  const side = (inside: boolean) => (
    <ul data-side={inside ? "in" : "out"} aria-label={inside ? `${name}, let in` : `${name}, kept out`}>
      {all.filter(({ v }) => v.allowed === inside).map(({ c, v }) => (
        <li key={c.token} title={`${c.owner}. ${c.does}`}>
          <CrawlerHead token={c.token} owner={c.owner} out={!inside} />
          <span>{c.token}<small>{!inside && [lines && v.line && `line ${v.line}`, c.obeys === "maybe" && "may come anyway"].filter(Boolean).join(", ")}</small></span>
        </li>
      ))}
    </ul>
  );
  const inside = all.filter(({ v }) => v.allowed).length;
  return (
    <section className="tl-yard" data-open={on || undefined}>
      <div className="tl-yard-head">
        <h3>{name}</h3>
        <Switch on={on} set={set}><span className="sr-only">Let them in: {name}</span><span aria-hidden>{on ? "Let in" : "Keep out"}</span></Switch>
        <p>{says}</p>
      </div>
      {side(true)}
      <div aria-hidden className="tl-fence"><b>{inside} in, {all.length - inside} out</b></div>
      {side(false)}
    </section>
  );
}

export function CrawlersPage() {
  const [text, setText] = useState(EXAMPLE_ROBOTS);
  const [choice, setChoice] = useState<Choice>({ search: true, answers: true, training: false });
  const [seen, setSeen] = useState<"now" | "new">("new");
  const [path, setPath] = useState("/");
  useHash({ search: choice.search ? "1" : "0", answers: choice.answers ? "1" : "0", training: choice.training ? "1" : "0" }, (was) => {
    setChoice({ search: was.get("search") !== "0", answers: was.get("answers") !== "0", training: was.get("training") === "1" });
    setSeen("new");
  });

  const made = useMemo(() => writeRobots(text, choice), [text, choice]);
  const yours = useMemo(() => parseRobots(text), [text]);
  const shown = useMemo(() => (seen === "now" ? yours : parseRobots(made)), [seen, yours, made]);
  const page = path.startsWith("/") ? path : `/${path}`;
  const all = CRAWLERS.map((c) => ({ c, v: verdict(shown, c.token, page, c.follows) }));
  const lost = lostRules(yours);
  const wrong = new Map([...yours.problems.map((p) => [p.line, p.text] as const), ...lost.map((l) => [l.line, `${l.agent} has a group of its own, so the rule for everybody against ${l.path} no longer counts for it.`] as const)]);

  return (
    <ToolPage slug="ai-crawlers" words={words} hue="var(--kind-repo-mark)">
      <div className="tl-gate">
        <div className={`${WRAP} tl-gate-bar`}>
          <Pick label="Which file decides" of={[["new", "With the new robots.txt"], ["now", "With yours today"]]} at={seen} pick={setSeen} />
          <Line label="Asking for" value={path} set={setPath} mono className="tl-gate-path" />
        </div>
        <div className={`${WRAP} tl-yards`}>
          {YARDS.map(({ job, name, says }) => (
            <Yard key={job} name={name} says={says} all={all.filter(({ c }) => c.job === job)} lines={seen === "now"} on={choice[job]} set={(on) => {
              setChoice({ ...choice, [job]: on });
              setSeen("new");
            }} />
          ))}
        </div>
        <div className={`${WRAP} tl-both`}>
          <p><b className="font-medium text-fg">Three of them do search and AI at once.</b> Shut one out here and you leave its search too, so this page never touches them.</p>
          {BOTH.map((b) => <p key={b.token} className="tl-both-one"><CrawlerHead token={b.token} owner={b.owner} size={34} /><span><b className="font-medium text-fg">{b.token}</b> {b.does}</span></p>)}
        </div>
      </div>

      <div className={`${WRAP} tl-robots`}>
        <div className="min-w-0">
          <h2 className="pb-3 text-[14px] text-muted">Your robots.txt today. Paste it over this one</h2>
          <Editor label="Your robots.txt" value={text} set={(t) => {
            setText(t);
            setSeen("now");
          }} numbers={(n) => (wrong.has(n) ? "warn" : undefined)} least={12} hint={"User-agent: *\nDisallow:"} />
          <ol className="mt-3 space-y-2 text-[13.5px] leading-relaxed text-muted">
            {[...wrong].sort((a, b) => a[0] - b[0]).map(([line, t]) => <li key={line} className="tl-note"><b className="font-medium text-fg">Line {line}.</b> {t}</li>)}
          </ol>
        </div>
        <div className="min-w-0">
          <div className="flex items-center justify-between gap-3 pb-1.5">
            <h2 className="text-[14px] text-muted">The new one, with your choices and your own rules kept</h2>
            <Copy text={made} />
          </div>
          <pre tabIndex={0} aria-label="The new robots.txt" className="tl-file tl-robots-new">{made}</pre>
        </div>
      </div>

      <div className="border-t border-line">
        <Read words={words} look="under" />
        <Mistakes words={words} look="rows" />
        <Asked words={words} look="pairs" />
      </div>
    </ToolPage>
  );
}
