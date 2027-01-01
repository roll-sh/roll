import { useEffect, useMemo, useState, type CSSProperties } from "react";
import { atChange, away, cronNotes, cronWords, isZone, nextRuns, parseCron, stamp, wall } from "@/lib/tools/cron";
import { fromWords } from "@/lib/tools/cron-words";
import { words } from "@/lib/tools/words/cron";
import { WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import { Dial } from "./dial";
import { useHash } from "./hash";
import { Asked, Copy, Line, Mistakes, Read, ToolPage } from "./kit";
import "./cron.css";

const NAMES = ["minute", "hour", "day", "month", "weekday"];
const INK = ["--kind-tasks-mark", "--kind-secrets-mark", "--kind-bucket-mark", "--kind-search-mark", "--kind-queue-mark"];
const COMMON = ["*/5 * * * *", "0 * * * *", "0 9 * * 1-5", "30 2 * * 0", "0 0 1 * *"];
const START = "30 8 * * 1-5";

export function CronPage({ now: opened }: { now: number }) {
  const [text, setText] = useState(START);
  const [said, setSaid] = useState("");
  const [zone, setZone] = useState("UTC");
  const [zones, setZones] = useState<string[]>(["UTC"]);
  const [now, setNow] = useState(opened);

  useEffect(() => {
    const own = Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
    setZones(["UTC", ...Intl.supportedValuesOf("timeZone").filter((z) => z !== "UTC")]);
    setZone((was) => (was === "UTC" && isZone(own) ? own : was));
    setNow(Date.now());
    const tick = setInterval(() => setNow(Date.now()), 20_000);
    return () => clearInterval(tick);
  }, []);
  useHash({ cron: text, tz: zone }, (was) => {
    if (was.get("cron")) setText(was.get("cron")!.slice(0, 200));
    if (was.get("tz") && isZone(was.get("tz")!)) setZone(was.get("tz")!);
  });

  const read = useMemo(() => parseCron(text), [text]);
  const cron = "fields" in read ? read : null;
  const problem = "error" in read ? read : null;
  const runs = useMemo(() => (cron ? nextRuns(cron, zone, now, 10) : []), [cron, zone, now]);
  const change = useMemo(() => (cron && runs.length ? atChange(cron, zone, now) : null), [cron, zone, now, runs.length]);
  const notes = cron ? cronNotes(cron) : [];
  const written = said.trim() ? fromWords(said) : null;
  const parts = [...text.matchAll(/\S+/g)].map((m) => ({ at: m.index, size: m[0].length, text: m[0] }));
  const five = parts.length === 5;
  const first = runs[0];

  return (
    <ToolPage slug="cron" words={words} hue="var(--kind-tasks-mark)">
      <div className="tl-cron">
        <div className={`${WRAP} tl-cron-top`}>
          <div className="tl-cron-type" style={{ "--n": Math.max(11, text.length + 1) } as CSSProperties}>
            <span aria-hidden className="tl-cron-paint">
              {text.split(/(\s+)/).map((t, i) => <span key={i} style={five && i % 2 === 0 ? { color: `var(${INK[i / 2]})` } : undefined}>{t}</span>)}
            </span>
            <input aria-label="Cron expression" aria-invalid={!!problem} aria-describedby="cron-says" value={text} onChange={(e) => setText(e.target.value)} spellCheck={false} autoCapitalize="off" autoCorrect="off" autoComplete="off" />
            <span aria-hidden className="tl-cron-names">
              {five && parts.map((p, i) => (
                <span key={i} data-bad={problem?.field === i || undefined} style={{ left: `${p.at}ch`, width: `${p.size}ch`, "--ink": `var(${INK[i]})` } as CSSProperties}><i>{NAMES[i]}</i></span>
              ))}
            </span>
          </div>
          <p id="cron-says" aria-live="polite" className={`tl-cron-says ${problem ? "text-danger" : ""}`}>
            {cron ? cronWords(cron) : problem!.error}
            {problem?.fix && <> <button type="button" onClick={() => setText(problem.fix!)} className={`rounded text-accent ${FOCUS}`}>Use {problem.fix}</button></>}
          </p>
          <div className="mt-4 flex flex-wrap items-center justify-center gap-1.5">
            {COMMON.map((c) => <button key={c} type="button" onClick={() => setText(c)} aria-pressed={c === text} className={`tl-cron-chip ${FOCUS}`}>{c}</button>)}
            <Copy text={text} className="ml-1" />
          </div>
        </div>

        <div className={`${WRAP} tl-cron-under`}>
          <Dial cron={cron} next={first ? Math.floor((wall(first.at, zone) % 86_400_000) / 60_000) : undefined}>
            {first ? <><span>Next</span><b>{stamp(first.at, zone).time}</b><span>{away(first.at - now)}</span></> : <span>{cron ? "It never runs" : "No time yet"}</span>}
          </Dial>

          <div className="min-w-0">
            <h2 className="sr-only">The next ten runs</h2>
            <label className="flex items-center gap-3 text-[13px] text-muted">
              <span className="shrink-0">The clock in</span>
              <select value={zone} onChange={(e) => setZone(e.target.value)} className="tl-select h-9! w-auto! min-w-0 flex-1">
                {(zones.includes(zone) ? zones : [zone, ...zones]).map((z) => <option key={z}>{z}</option>)}
              </select>
            </label>
            <ol className="tl-cron-runs">
              {runs.map((r, i) => {
                const s = stamp(r.at, zone);
                const day = i === 0 || stamp(runs[i - 1]!.at, zone).day !== s.day;
                return (
                  <li key={r.at} data-day={day || undefined}>
                    <span>{day ? s.day : ""}</span>
                    <b>{s.time}</b>
                    <span>{r.change === "skipped" ? `${r.asked} doesn’t exist that day` : r.change === "twice" ? "comes twice, runs once" : s.year !== stamp(now, zone).year ? `${s.year}, ${away(r.at - now)}` : away(r.at - now)}</span>
                  </li>
                );
              })}
              {cron && !runs.length && <li><span /><b>Never</b><span>No such day comes in the next nine years</span></li>}
            </ol>
          </div>

          <div className="space-y-6">
            <div>
              <Line label="Or say it, and get the expression" value={said} hint="every weekday at half past eight" set={(v) => {
                setSaid(v);
                const w = fromWords(v);
                if ("cron" in w) setText(w.cron);
              }} />
              <p aria-live="polite" className="mt-2 min-h-10 text-[13px] leading-relaxed text-muted">
                {written ? ("cron" in written ? <>That’s <code className="text-fg">{written.cron}</code></> : written.why) : "Try “every 15 minutes from 9 to 17 on weekdays” or “the 1st of every month at noon”."}
              </p>
            </div>
            {(change || notes.length > 0) && (
              <ul className="space-y-3 border-t border-line pt-5 text-[13.5px] leading-relaxed text-muted">
                {notes.map((n) => <li key={n} className="tl-note">{n}</li>)}
                {change && <li className="tl-note">{change}</li>}
              </ul>
            )}
          </div>
        </div>
      </div>

      <div className="border-t border-line">
        <Read words={words} look="left" />
        <Mistakes words={words} look="side" />
        <Asked words={words} look="beside" />
      </div>
    </ToolPage>
  );
}
