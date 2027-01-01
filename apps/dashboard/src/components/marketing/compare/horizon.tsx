import { HorizonMark, useReducedMotion } from "@roll/brand";
import { useEffect, useMemo, useRef, useState, type CSSProperties, type PointerEvent, type ReactNode } from "react";
import type { Company } from "@/lib/compare/pages";
import { awakeOn, DAYS_A_MONTH, dollars, hoursOf, isOn, saidHours, saidTime, START_AT, visitsAt, visitsOf, type DayPlan, type DayScene, type MonthScene, type Scene, type TeamScene } from "@/lib/compare/scene";
import { useInView } from "../in-view";
import { WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import { colourOf, Mark } from "./marks";

/**
 * How two things are compared here: one line, the other company above it and roll below it, like a
 * thing and its reflection. Both get the same day, month or team, each by its own rules
 * (lib/compare/scene.ts), so what differs between them is what doesn't mirror. Theirs is in their
 * own colour; roll's is cut into bands, as the logo is.
 */
export function Horizon({ company, scene }: { company: Company; scene: Scene }) {
  const style = { "--cp-their": colourOf(company.mark) ?? "color-mix(in oklab, var(--fg) 46%, var(--bg))" } as CSSProperties;
  return (
    <div className="cp-scene" style={style}>
      {scene.kind === "day" ? <Day company={company} scene={scene} /> : scene.kind === "month" ? <Month company={company} scene={scene} /> : <Team company={company} scene={scene} />}
    </div>
  );
}

/** One side's name, its plans to choose from, and what the day comes to. */
function Side({ company, plans, at, pick, big, small, note }: { company?: Company; plans?: string[]; at?: number; pick?: (i: number) => void; big: string; small: string; note: string }) {
  return (
    <div className={`${WRAP} cp-side`}>
      <div className="min-w-0">
        <p className="cp-name">
          {company ? <Mark name={company.mark} size={26} /> : <HorizonMark size={26} interactive={false} label="" />}
          {company?.name ?? "roll"}
        </p>
        {plans && plans.length > 1 && (
          <div role="group" aria-label={`Plans of ${company?.name ?? "roll"}`} className="mt-3 flex flex-wrap gap-1.5">
            {plans.map((name, i) => (
              <button key={name} type="button" aria-pressed={i === at} onClick={() => pick?.(i)} className={`cp-plan ${FOCUS}`}>{name}</button>
            ))}
          </div>
        )}
        <p className="cp-note">{note}</p>
      </div>
      <p className="cp-said">
        <b>{big}</b>
        <span>{small}</span>
      </p>
    </div>
  );
}

function Slider({ label, value, said, min, max, onChange }: { label: string; value: number; said: string; min: number; max: number; onChange: (v: number) => void }) {
  return (
    <div className={WRAP}>
      <label className="cp-slider">
        <span>{label}</span>
        <input type="range" min={min} max={max} value={value} aria-valuetext={said} onChange={(e) => onChange(Number(e.target.value))} className={FOCUS} style={{ "--cp-at": (value - min) / (max - min) } as CSSProperties} />
        <output>{said}</output>
      </label>
    </div>
  );
}

const SLOT = 12;
/** How high it stands for being on, and for the visits on top of that, of 100. */
const SLAB = 44;
const BUSIEST = 50;

/** One side with no blocks under its visits fills the height with them, where both are like that. */
const combs = (visits: number[], tall: boolean) => {
  const slots = new Array<number>(1440 / SLOT).fill(0);
  for (const at of visits) slots[Math.floor(at / SLOT)]!++;
  const most = Math.max(...slots);
  return slots.map((n) => (n ? (7 + (BUSIEST - 7) * (n / Math.max(3, most)) ** 0.8) * (tall ? 1.7 : 1) : 0));
};

/** One side of the line: blocks where it's on, and the visits on top of them. `turns` colours the visits by whose plan answers. */
function Hills({ combs: bars, spans, flat, turns }: { combs: number[]; spans: [number, number][]; flat: boolean; turns?: string[] }) {
  const base = flat ? 0 : SLAB;
  const bar = (h: number, i: number) => (h ? `M${i * SLOT + 1.5} ${100 - base}v${-h.toFixed(1)}h${SLOT - 3}V${100 - base}Z` : "");
  const total = bars.reduce((a, b) => a + b, 0);
  const sets = (turns ?? ["currentColor"]).map((colour, t, all) => {
    let sum = 0;
    return { colour, d: bars.map((h, i) => { const mine = Math.min(all.length - 1, Math.floor((sum / total) * all.length)) === t; sum += h; return mine ? bar(h, i) : ""; }).join("") };
  });
  return (
    <svg aria-hidden viewBox="0 0 1440 100" preserveAspectRatio="none" className="cp-hills">
      {!flat && <path d={drawn(spans).map(([from, to]) => `M${from} 100V${100 - SLAB}H${to}V100Z`).join("")} fill="currentColor" />}
      {sets.map(({ colour, d }) => <path key={colour} d={d} fill={colour} />)}
    </svg>
  );
}

/** Where on the picture the pointer is, 0 to 1; by itself it goes along slowly while it's on screen. */
function useSweep(seconds: number, rest: number) {
  const ref = useRef<HTMLDivElement>(null);
  const [at, setAt] = useState(rest);
  const held = useRef(false);
  const inView = useInView(ref);
  const reduced = useReducedMotion();
  useEffect(() => {
    if (!inView || reduced) return;
    let last = performance.now();
    const id = setInterval(() => {
      const now = performance.now();
      if (!held.current) setAt((a) => (a + (now - last) / 1000 / seconds) % 1);
      last = now;
    }, 60);
    return () => clearInterval(id);
  }, [inView, reduced, seconds]);
  const on = {
    onPointerMove: (e: PointerEvent<HTMLDivElement>) => {
      held.current = true;
      const box = e.currentTarget.getBoundingClientRect();
      setAt(Math.min(0.9999, Math.max(0, (e.clientX - box.left) / box.width)));
    },
    onPointerLeave: () => { held.current = false; },
  };
  return { ref, at, on };
}

/** The two halves, and the moment the line across them is at. */
function Halves({ sweep, plain, above, below, up, down, now }: { sweep?: ReturnType<typeof useSweep>; /** roll's side as it is, not turned over and cut into bands. */ plain?: boolean; above: ReactNode; below: ReactNode; up?: ReactNode; down?: ReactNode; now?: string }) {
  return (
    <div ref={sweep?.ref} {...sweep?.on} className="cp-halves">
      <div className="cp-sky"><div className="cp-grow">{above}</div></div>
      <div className="cp-water" data-plain={plain}><div className="cp-grow">{below}</div></div>
      {sweep && (
        <div aria-hidden className="cp-now" data-late={sweep.at > 0.72 || undefined} style={{ left: `${sweep.at * 100}%` }}>
          <span>{up}</span>
          <i style={{ translate: `${-sweep.at * 100}% -50%` }}>{now}</i>
          <span>{down}</span>
        </div>
      )}
    </div>
  );
}

/** The blocks as they're drawn, to whole slots: what the line says is on is what's under it. */
const drawn = (spans: [number, number][]) => spans.map(([from, to]): [number, number] => [Math.floor(from / SLOT) * SLOT, Math.ceil(to / SLOT) * SLOT]);
const state = (plan: DayPlan, spans: [number, number][], minute: number) => (plan.rule.kind === "moment" ? "on when asked" : isOn(drawn(spans), minute) ? "awake" : "asleep");

function Day({ company, scene }: { company: Company; scene: DayScene }) {
  const [place, setPlace] = useState(START_AT);
  const [plan, setPlan] = useState(0);
  const sweep = useSweep(50, 0.34);
  const theirs = scene.theirs[plan]!;
  const visits = visitsAt(place);
  const day = useMemo(() => {
    const at = visitsOf(visits);
    return { combs: combs(at, !!scene.turns), theirs: awakeOn(at, theirs.rule), ours: awakeOn(at, scene.ours.rule) };
  }, [visits, theirs, scene]);
  const asked = visits * scene.each;
  const monthly = (spans: [number, number][]) => ({ visits: Math.round(asked * DAYS_A_MONTH), hours: hoursOf(spans) * DAYS_A_MONTH });
  const small = (p: DayPlan, spans: [number, number][]) => (p.rule.kind === "moment" ? `${asked.toLocaleString("en-US")} ${scene.unit} that day` : `awake ${saidHours(hoursOf(spans))} that day`);
  const minute = sweep.at * 1440;
  const tell = (p: DayPlan, spans: [number, number][]) => (scene.turns ? undefined : state(p, spans, minute));
  return (
    <>
      <Side company={company} plans={scene.theirs.map((p) => p.name)} at={plan} pick={setPlan} big={theirs.money(monthly(day.theirs))} small={small(theirs, day.theirs)} note={theirs.note} />
      <Halves
        sweep={sweep}
        above={<Hills combs={day.combs} spans={day.theirs} flat={theirs.rule.kind === "moment"} />}
        below={<Hills combs={day.combs} spans={day.ours} flat={scene.ours.rule.kind === "moment"} turns={scene.turns?.map((t) => t.colour)} />}
        up={tell(theirs, day.theirs)}
        down={tell(scene.ours, day.ours)}
        now={saidTime(minute)}
      />
      {scene.turns && (
        <ul className={`${WRAP} cp-turns`}>{scene.turns.map((t) => <li key={t.name}><i style={{ background: t.colour }} />{t.name}</li>)}</ul>
      )}
      <Side big={scene.ours.money(monthly(day.ours))} small={small(scene.ours, day.ours)} note={scene.ours.note} />
      <Slider label={`${scene.unit[0]!.toUpperCase()}${scene.unit.slice(1)} in a day`} min={0} max={100} value={place} said={asked.toLocaleString("en-US")} onChange={setPlace} />
    </>
  );
}

/** What a month costs, growing a day at a time. */
function Month({ company, scene }: { company: Company; scene: MonthScene }) {
  const [hours, setHours] = useState(24);
  const [ours, setOurs] = useState(0);
  const sweep = useSweep(40, 0.5);
  const theirs = scene.theirs[0]!;
  const mine = scene.ours[ours]!;
  const most = theirs.hour * 24 * DAYS_A_MONTH;
  const day = Math.floor(sweep.at * 30) + 1;
  const cost = (hour: number, days: number) => hour * hours * days;
  const bars = (hour: number) => (
    <svg aria-hidden viewBox="0 0 30 100" preserveAspectRatio="none" className="cp-hills">
      <path fill="currentColor" d={Array.from({ length: 30 }, (_, i) => `M${i + 0.06} 100V${(100 - (cost(hour, ((i + 1) / 30) * DAYS_A_MONTH) / most) * 100).toFixed(2)}h0.88V100Z`).join("")} />
    </svg>
  );
  return (
    <>
      <Side company={company} big={`${dollars(cost(theirs.hour, DAYS_A_MONTH))} a month`} small="2 vCPUs, 4 GB of memory" note={theirs.note} />
      <Halves sweep={sweep} above={bars(theirs.hour)} below={bars(mine.hour)} up={dollars(cost(theirs.hour, day))} down={dollars(cost(mine.hour, day))} now={`day ${day}`} />
      <Side plans={scene.ours.map((o) => o.name)} at={ours} pick={setOurs} big={`${dollars(cost(mine.hour, DAYS_A_MONTH))} a month`} small="2 vCPUs, 4 GB of memory, 8 GB disk" note={`${mine.note} Asleep it’s free.`} />
      <Slider label="Awake each day" min={1} max={24} value={hours} said={hours === 24 ? "24 hours" : hours === 1 ? "1 hour" : `${hours} hours`} onChange={setHours} />
    </>
  );
}

const MOST_PEOPLE = 40;

/** A price for each head: everyone stands on what they cost. */
function Team({ company, scene }: { company: Company; scene: TeamScene }) {
  const [people, setPeople] = useState(12);
  const [plan, setPlan] = useState(scene.theirs.length > 1 && scene.theirs[0]!.free ? 1 : 0);
  const theirs = scene.theirs[plan]!;
  const most = Math.max(...scene.theirs.map((t) => t.each));
  const heads = (height: (i: number) => number) => (
    <div aria-hidden className={`${WRAP} cp-heads`}>
      {Array.from({ length: MOST_PEOPLE }, (_, i) => (
        <i key={i} data-in={i < people || undefined} data-machine={(scene.unit !== "people" && i % 2 === 1) || undefined}><b style={{ height: `${(i < people ? height(i) : 0) * 100}%` }} /></i>
      ))}
    </div>
  );
  const bill = Math.max(0, people - theirs.free) * theirs.each;
  return (
    <>
      <Side company={company} plans={scene.theirs.map((p) => p.name)} at={plan} pick={setPlan} big={`${dollars(bill)} a month`} small={`for ${people} ${scene.unit}`} note={theirs.note} />
      <Halves plain above={heads((i) => (i < theirs.free ? 0 : theirs.each / most))} below={heads(() => 0)} />
      <Side big="No price per person" small={`for ${people} ${scene.unit}`} note={scene.ours.note} />
      <Slider label={scene.unit === "people" ? "People" : "People and machines"} min={1} max={MOST_PEOPLE} value={people} said={String(people)} onChange={setPeople} />
    </>
  );
}
