import { useCallback, useEffect, useState } from "react";
import { redisApi, type RedisSlow } from "@/lib/redis-api";
import { ApiError } from "@/lib/roll-api";
import { Button, Say, Wait } from "../states";
import { clockAt, dateAt } from "../trace";
import { Asleep, BranchMenu } from "./branch-menu";
import { awake, useRedis, why } from "./data";
import { counted } from "./words";

type Known = Extract<RedisSlow, { over_ms: unknown }>;
const took = (ms: number) => (ms < 1000 ? `${ms < 10 ? ms.toFixed(1) : Math.round(ms)} ms` : `${(ms / 1000).toFixed(1)} s`);
const when = (s: number) => (dateAt(s) === dateAt(Date.now() / 1000) ? clockAt(s) : `${dateAt(s)}, ${clockAt(s)}`);

/** The commands that took longest. What was sent with them is stored content, so it's asked for. */
export function Slow() {
  const { db } = useRedis();
  return <In key={db.id} />;
}
function In() {
  const { db, can } = useRedis();
  const up = awake(db);
  const [slow, set] = useState<Known | null>();
  const [text, show] = useState(false);
  const [failed, fail] = useState("");
  const again = useCallback(async () => {
    try {
      const s = await redisApi.slow(db.id, text);
      if (!s.asleep) set(s);
      fail("");
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) set(null);
      else fail(why(e));
    }
  }, [db.id, text]);
  useEffect(() => {
    if (up) void again();
  }, [up, again]);
  return (
    <div className="rd-place">
      <div className="rd-bar">
        <BranchMenu />
        {up && slow && slow.entries.length > 0 && (
          <div className="rd-end">
            {can.contents && (
              <button className="rp-place" aria-pressed={text} onClick={() => show(!text)}>
                {text ? "Hide what was sent" : "Show what was sent"}
              </button>
            )}
            <button className="rp-place" onClick={() => void again()}>
              Read again
            </button>
          </div>
        )}
      </div>
      {!up ? (
        <Asleep>Its slow commands are kept while it's awake, and start again when it wakes.</Asleep>
      ) : failed && !slow ? (
        <Say title="Couldn't read its slow commands" action={<Button onClick={() => void again()}>Try again</Button>}>
          {failed}
        </Say>
      ) : slow === null ? (
        <Say title="Not kept here">This server doesn&apos;t keep slow commands.</Say>
      ) : !slow ? (
        <Wait />
      ) : !slow.entries.length && slow.over_ms === null ? (
        <Say title="Slow commands aren't kept">Its setting slowlog-log-slower-than is off.</Say>
      ) : !slow.entries.length ? (
        <Say title="Nothing slow">{`No command took longer than ${took(slow.over_ms!)} since it woke.`}</Say>
      ) : (
        <div className="rd-list">
          <header>
            <span>{`${counted(slow.entries.length, "command")}${slow.over_ms === null ? "" : ` over ${took(slow.over_ms)}`} since it woke`}</span>
          </header>
          <div className="rd-rows rd-slow" role="list">
            {slow.entries.map((c, i) => (
              <div key={i} role="listitem">
                <code title={c.text?.join(" ")}>{c.text ? c.text.join(" ") : c.command}</code>
                <span>{c.client}</span>
                <span>{when(c.at)}</span>
                <strong>{took(c.ms)}</strong>
              </div>
            ))}
          </div>
        </div>
      )}
    </div>
  );
}
