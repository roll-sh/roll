import { Pause, Play } from "lucide-react";
import { useRef, useState, type FormEvent, type KeyboardEvent, type RefObject } from "react";
import { copyPlain } from "@/lib/clipboard";
import { DIAL, type Day } from "./day";
import { command, understand, type Job } from "./job";
import { MIDNIGHT } from "./saying";
import type { Own } from "./scenes/own";
import { STEPS } from "./scenes/stairs";

const FIRST = "every weekday at 7";

/** What roll makes of what was typed, and the command for it. */
function Made({ job, zone }: { job: Job; zone: string }) {
  const [copied, setCopied] = useState(false);
  const line = command(job, zone);
  return (
    <>
      {job.kind === "once" ? "That’s once, with " : "roll writes that as "}
      <b>{job.kind === "once" ? `--delay ${job.delay}` : job.cron}</b>.{" "}
      <button type="button" onClick={() => void copyPlain(line).then(() => setCopied(true), () => {})}>
        {copied ? "Copied" : "Copy the command"}
      </button>
    </>
  );
}

/** Where the words of the sky stand until day.ts lays them out, and what it changes them in. */
function Sky({ of, over = false, children }: { of: RefObject<HTMLDivElement | null>; over?: boolean; children: React.ReactNode }) {
  const Head = over ? "p" : "h1";
  return (
    <div ref={of} aria-hidden={over || undefined} className={over ? "td-say td-over" : "td-say"}>
      <Head data-head className="td-head">
        {[MIDNIGHT.a, MIDNIGHT.b].map((line) => (
          <span key={line} data-line className="td-line">
            <i>{line}</i>{" "}
          </span>
        ))}
      </Head>
      <p data-sub className="td-sub">
        {MIDNIGHT.sub}
      </p>
      {children}
    </div>
  );
}

export interface StageRefs {
  day: RefObject<HTMLElement | null>;
  stage: RefObject<HTMLDivElement | null>;
  sky: RefObject<HTMLCanvasElement | null>;
  world: RefObject<HTMLCanvasElement | null>;
  say: RefObject<HTMLDivElement | null>;
  over: RefObject<HTMLDivElement | null>;
  hits: RefObject<HTMLDivElement | null>;
  disc: RefObject<HTMLButtonElement | null>;
  ground: RefObject<HTMLDivElement | null>;
  clock: RefObject<HTMLSpanElement | null>;
  heard: RefObject<HTMLParagraphElement | null>;
}

/** The planet and its sky, which stay in the window while the day goes by. */
export function Stage({ refs, day, zone }: { refs: StageRefs; day: Day | null; zone: string }) {
  const field = useRef<HTMLInputElement>(null);
  const [hint, setHint] = useState(FIRST);
  const [made, setMade] = useState<Own | null>(null);
  const [note, setNote] = useState("");
  const owns = day?.owns.list ?? [];

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!day || !field.current) return;
    const text = field.current.value.trim() || hint;
    const job = understand(text, Math.round(day.world.T * 60));
    if (!job) {
      setMade(null);
      setNote("I can’t read that one. Try “every day at 18:30” or “fridays at noon”.");
      return;
    }
    field.current.value = "";
    field.current.blur();
    setHint(text);
    setMade(day.add(job));
  };
  const onOwnKey = (e: KeyboardEvent, own: Own) => {
    const by = { ArrowRight: 15, ArrowLeft: -15 }[e.key];
    if (by) {
      e.preventDefault();
      day?.nudge(own, by);
      setMade(own);
    } else if (e.key === "Delete" || e.key === "Backspace") {
      e.preventDefault();
      day?.remove(own);
      setMade(null);
      setNote("Taken out of the day.");
      field.current?.focus({ preventScroll: true });
    }
  };

  return (
    <section ref={refs.day} id="day" aria-label="One day, from midnight to midnight" className="td-day">
      <div ref={refs.stage} className="td-stage">
        <a className="td-skip" href="#written">
          Skip the day
        </a>
        <canvas ref={refs.sky} aria-hidden className="td-canvas" />
        <Sky of={refs.say}>
          <button type="button" data-act className="td-act" onClick={() => day?.act()} />
        </Sky>
        <Sky of={refs.over} over>
          <span data-act className="td-act" />
        </Sky>
        <canvas ref={refs.world} aria-hidden className="td-canvas td-world" onPointerDown={(e) => day?.grabGround(e)} />
        <div ref={refs.hits} className="td-hits">
          {STEPS.map((step, i) => (
            <button key={i} type="button" hidden data-hit={`step${i}`} aria-label={`Step ${i + 1}: ${step.join(" ").toLowerCase()}. Take it away or put it back.`} onClick={() => day?.pressStep(i)} />
          ))}
          <button type="button" hidden data-hit="letterbox" aria-label="The letterbox. Send another paper." onClick={() => day?.pressLetterbox()} />
          <button type="button" hidden data-hit="calendar" aria-label="The calendar. Tear off a day." onClick={() => day?.pressCalendar()} />
          {DIAL.map(([says, hour], i) => (
            <button key={hour} type="button" hidden data-hit={`dial${i}`} aria-label={`${says}. Go back to it.`} onClick={() => day?.glideTo(hour)} />
          ))}
          {owns.map((o) => (
            <button
              key={o.id}
              type="button"
              hidden
              data-hit={`own${o.id}`}
              className="td-own"
              aria-label={`Yours, ${o.job.says}. ${o.job.kind === "interval" ? "" : "Drag it to another hour, or use the arrow keys. "}Delete takes it out.`}
              onPointerDown={(e) => {
                setMade(o);
                day?.grabOwn(o, e);
              }}
              onKeyDown={(e) => onOwnKey(e, o)}
            />
          ))}
        </div>
        <button
          ref={refs.disc}
          type="button"
          role="slider"
          className="td-disc"
          aria-label="Time of day. Drag the sun or the moon."
          aria-valuemin={0}
          aria-valuemax={1440}
          aria-valuenow={0}
          onPointerDown={(e) => day?.grabDisc(e)}
          onKeyDown={(e) => day?.discKey(e)}
        />
        <div ref={refs.ground} className="td-ground">
          <div className="td-clock">
            <button type="button" data-play aria-label={day?.playing ? "Stop the clock" : "Let the day run"} onClick={() => day?.toggle()}>
              {day?.playing ? <Pause className="size-4 fill-current" strokeWidth={0} /> : <Play className="size-4 fill-current" strokeWidth={0} />}
            </button>
            <span ref={refs.clock}>00:00</span>
          </div>
          <form autoComplete="off" noValidate onSubmit={submit}>
            <label htmlFor="day-when">Put something of your own in the day</label>
            <div className="td-field">
              <input ref={field} id="day-when" type="text" maxLength={60} spellCheck={false} enterKeyHint="done" placeholder={hint} />
              <button type="submit">Add it</button>
            </div>
            <p className="td-note" aria-live="polite">
              {made ? <Made key={command(made.job, zone)} job={made.job} zone={zone} /> : note}
            </p>
          </form>
        </div>
        <p ref={refs.heard} className="sr-only" aria-live="polite" />
      </div>
    </section>
  );
}
