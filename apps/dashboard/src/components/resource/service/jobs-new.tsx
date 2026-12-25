import { useState, type ComponentProps, type ReactNode, type Ref } from "react";
import { Clock, Play, Plus } from "lucide-react";
import type { Scheduled } from "@/lib/apps-api";
import { toDo } from "@/lib/reauth";
import { Choice, Folded, Pick, Refused } from "../settings";
import { Button } from "../states";
import { oftenOf } from "../tasks/words";
import { Command } from "./deploy";
import type { Desk } from "./desk";
import { looksLikePath, nameFrom, wrongName, wrongTimes, wrongZone } from "./jobs-model";
import type { Doing } from "./jobs-save";
import { useWait } from "./settings-parts";
import { envName, memory } from "./words";

const OFTEN = [["", "Once, now"], ["*/5 * * * *", "Every 5 minutes"], ["0 * * * *", "Every hour"], ["0 9 * * *", "Every day at 9"], ["0 9 * * 1-5", "Weekdays at 9"], ["0 9 * * 1", "Mondays at 9"], ["own", "Another time"]] as const;
type Often = (typeof OFTEN)[number][0];
const CALLS = [["path", "Call it"], ["command", "Run it"]] as const;
const mine = Intl.DateTimeFormat().resolvedOptions().timeZone;
/** Up to a day, as somebody writes it: "90" is minutes. */
const seconds = (typed: string) => (Number(typed) > 0 ? Math.min(86_400, Math.round(Number(typed) * 60)) : undefined);
const count = (typed: string) => (Number(typed) > 0 ? Math.round(Number(typed)) : undefined);

export const Bit = ({ what, children }: { what: string; children: ReactNode }) => (
  <div className="ap-bit">
    <span>{what}</span>
    {children}
  </div>
);
export const Typed = ({ what, ...rest }: ComponentProps<"input"> & { what: string }) => (
  <Bit what={what}>
    <input aria-label={what} autoComplete="off" autoCapitalize="off" spellCheck={false} {...rest} />
  </Bit>
);

type Props = { desk: Desk; doing: Doing; /** What's typed, which "Again" fills in. */ typed: string; type: (v: string) => void; field: Ref<HTMLInputElement> };
/** One field for both: a command that runs now, or one that runs by itself from then on. */
export function NewJob({ desk, doing, typed, type, field }: Props) {
  const { app, rights } = desk;
  const run = app.service.value!.run;
  const web = run.type === "web" && !run.tcp && !run.udp;
  const [often, setOften] = useState<Often>("");
  const [how, setHow] = useState<"path" | "command">();
  const [times, setTimes] = useState("");
  const [zoned, setZone] = useState(mine);
  const [name, setName] = useState<string>();
  const [wrong, say] = useState<string>();
  const { busy, no, run: wait } = useWait();
  const taken = [...doing.set.map((s) => s.name), ...(app.env.value?.schedules ?? []).map((s) => s.name)];
  const later = often !== "";
  /** Said above the field: nothing runs until that's over. */
  const still = app.env.value?.paused || app.env.value?.attention?.includes("capped");
  const calls = later && web && looksLikePath(typed) && how !== "command";
  const named = name ?? (typed.trim() ? nameFrom(typed, taken) : "");
  // Only who may change what every environment runs with sets up one that comes back.
  const choices = rights.service && run.type !== "cron" ? OFTEN : OFTEN.slice(0, 1);
  /** Every few minutes and every hour are the same everywhere. */
  const daily = often === "own" || /^\S+ \d/.test(often);
  const zone = zoned.trim() || "UTC";
  const submit = (form: HTMLFormElement) => {
    const of = new FormData(form);
    const said = (k: string) => String(of.get(k) ?? "").trim();
    const what = typed.trim();
    if (!what || (!later && still)) return;
    const size = { timeout_s: seconds(said("minutes")), cpu: Number(said("cpu")) || undefined, memory_mb: count(said("memory")) };
    if (!later) return void wait(async () => {
      await toDo(`Run a command in ${envName(app.name)}`, () => doing.run({ command: what, ...size, tasks: count(said("tasks")), parallelism: count(said("at_once")), retries: count(said("retries")) }));
      type("");
    });
    const schedule = often === "own" ? times.trim() : often;
    const bad = wrongName(named, taken) ?? wrongTimes(schedule) ?? (daily ? wrongZone(zone) : undefined);
    if (bad) return say(bad);
    const one: Scheduled = { name: named, schedule, ...(calls ? { path: what, timeout_s: size.timeout_s } : { command: what, ...size }), ...(daily && zone !== "UTC" && { timezone: zone }) };
    void wait(async () => {
      await doing.add(one);
      type("");
      setName(undefined);
      setOften("");
      setTimes("");
    });
  };
  return (
    <form
      className="ap-ask-run"
      onChange={() => say(undefined)}
      onSubmit={(e) => {
        e.preventDefault();
        if (!busy) submit(e.currentTarget);
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape" || (!later && !typed && !no)) return;
        e.preventDefault();
        e.stopPropagation();
        // What's typed stays: it may be long.
        if (later) setOften("");
        else (e.target as HTMLElement).blur();
      }}
    >
      <div className="ap-typed">
        <input ref={field} value={typed} onChange={(e) => type(e.target.value)} placeholder={later && web ? "A command, or a path to call" : "Command to run"} aria-label={later && web ? "A command, or a path to call" : "Command to run"} autoComplete="off" autoCapitalize="off" spellCheck={false} />
        {choices.length > 1 && (
          <span className="ap-often">
            <Clock />
            <Pick label="When" plain value={often} options={choices} onChange={(v) => (setOften(v), say(undefined))} />
          </span>
        )}
        <Button type="submit" disabled={busy || !typed.trim() || (!later && still)}>
          {later ? <Plus /> : <Play />}
          {busy ? "One moment…" : later ? "Add" : "Run"}
        </Button>
      </div>
      {later && (
        <div className="ap-bits">
          <Typed what="Name" value={named} onChange={(e) => setName(e.target.value.toLowerCase())} placeholder="clear-old-carts" />
          {often === "own" && <Typed what="When" autoFocus value={times} onChange={(e) => setTimes(e.target.value)} placeholder="0 9 * * 1" />}
          {daily && <Typed what="Time zone" value={zoned} onChange={(e) => setZone(e.target.value)} placeholder="UTC" />}
          {web && looksLikePath(typed) && (
            <Bit what="A path">
              <Choice label="What to do with it" value={calls ? "path" : "command"} options={CALLS} onChange={setHow} />
            </Bit>
          )}
          {often === "own" && <p>{times.trim() && !wrongTimes(times.trim()) && !wrongZone(zone) ? oftenOf(times.trim(), zone) : "Minute, hour, day, month and weekday. 30 7 * * 1-5 is 07:30 on weekdays."}</p>}
        </div>
      )}
      {!!typed.trim() && !calls && (
        <Folded title="More">
          <div className="ap-bits">
            <Typed what="At most, in minutes" name="minutes" placeholder="60" inputMode="decimal" />
            <Typed what="CPU" name="cpu" placeholder={String(run.cpu)} inputMode="decimal" />
            <Typed what="Memory, in MB" name="memory" placeholder={String(run.memory_mb)} inputMode="numeric" />
            {!later && (
              <>
                <Typed what="Copies" name="tasks" placeholder="1" inputMode="numeric" />
                <Typed what="At once" name="at_once" placeholder="All, up to 10" inputMode="numeric" />
                <Typed what="Tries again" name="retries" placeholder="Never" inputMode="numeric" />
              </>
            )}
          </div>
          <p>
            Without these it has {run.cpu} CPU and {memory(run.memory_mb)}, as the app does{later ? "." : ", and runs once. Each copy knows which one it is by ROLL_TASK_INDEX."}
          </p>
          {!later && (
            <div className="ap-terminal">
              <span>From a terminal</span>
              <Command>{`roll apps run -s ${app.id} -e ${app.name} -- ${typed.trim()}`}</Command>
            </div>
          )}
        </Folded>
      )}
      {wrong && (
        <p className="ap-wrong" role="alert">
          {wrong}
        </p>
      )}
      {no && <Refused {...no} />}
      {typed.trim() && !later && <p className="ap-none">It runs in {envName(app.name)} with what&apos;s live there and its variables, beside the app and not in it.</p>}
    </form>
  );
}
