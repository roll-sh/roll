import { useCallback, useEffect, useState } from "react";
import { ArrowRight, ChevronRight } from "lucide-react";
import { redisApi, type RedisGroups, type RedisPart } from "@/lib/redis-api";
import { ApiError } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { Button } from "../states";
import { awake, partOf, useRedis, why } from "./data";
import { bytes, counted, dropOf, kindsOf, startsWith } from "./words";

type Looked = Extract<RedisGroups, { keys: number }>;
/** `null`: this server can't say it. */
type Asked = { id: string; value?: Looked | null; asleep?: true; failed?: string };
const EVERY = 60_000;

/**
 * What fills the memory, asked while it's awake: it never wakes for this. How keys' names start is
 * kept here and nowhere else, and only for who may open values.
 */
export function useFill(on = true) {
  const { db, can } = useRedis();
  const [asked, set] = useState<Asked>({ id: "" });
  const up = awake(db);
  const names = can.contents;
  const again = useCallback(
    () =>
      redisApi.groups(db.id, names).then(
        (g) => set(g.asleep ? { id: db.id, asleep: true } : { id: db.id, value: g }),
        (e) => set((was) => (e instanceof ApiError && e.status === 404 ? { id: db.id, value: null } : { id: db.id, value: was.id === db.id ? was.value : undefined, failed: why(e) })),
      ),
    [db.id, names],
  );
  useEffect(() => {
    if (!on || !up) return;
    void again();
    const id = setInterval(() => document.visibilityState === "visible" && void again(), EVERY);
    return () => clearInterval(id);
  }, [on, up, again]);
  const mine = asked.id === db.id ? asked : { id: db.id };
  return { ...mine, asleep: !up, again };
}
export type Fill = ReturnType<typeof useFill>;

/** One line of it: the start of the keys' names, a type, or the rest. */
export type Row = RedisPart & { is: "start" | "type" | "rest"; title: string };
export function rowsOf(g: Looked): Row[] {
  if (!g.groups) return g.types.map((t) => ({ ...t, is: "type", title: kindsOf(t.name) }));
  const rest = g.other?.keys ? [{ ...g.other, is: "rest", title: g.groups.length ? "Everything else" : "All keys" } as const] : [];
  return [...g.groups.map((p) => ({ ...p, is: "start", title: p.name }) as const), ...rest];
}
/** "expire", where that says something of all of them. */
const goes = (p: RedisPart) => (!p.keys ? "" : p.expiring >= p.keys ? "all expire" : !p.expiring ? "never expire" : `${Math.max(1, Math.min(99, Math.round((p.expiring / p.keys) * 100)))}% expire`);

export function FillLines({ rows, most, open }: { rows: readonly Row[]; most?: number; open?: (row: Row) => void }) {
  const whole = rows.reduce((n, r) => n + r.bytes, 0) || 1;
  const shown = most && rows.length > most ? folded(rows, most) : rows;
  return (
    <div className="rd-fill">
      {shown.map((r) => {
        const line = (
          <>
            <span className="rd-lane">
              <span>
                {r.is === "start" ? <code>{r.title}</code> : <b>{r.title}</b>}
                <small>{goes(r)}</small>
              </span>
              <i>
                <i style={{ width: (r.bytes / whole) * 100 + "%" }} />
              </i>
            </span>
            <span>{counted(r.keys, "key")}</span>
            <strong>{bytes(r.bytes)}</strong>
          </>
        );
        return open && r.is !== "rest" ? (
          <button key={r.is + r.name} onClick={() => open(r)}>
            {line}
          </button>
        ) : (
          <div key={r.is + r.name} data-rest={r.is === "rest" || undefined}>
            {line}
          </div>
        );
      })}
    </div>
  );
}
/** The biggest, and the others in one line at the end. */
function folded(rows: readonly Row[], most: number): Row[] {
  const [top, more] = [rows.slice(0, most - 1), rows.slice(most - 1)];
  const sum = (of: "keys" | "bytes" | "expiring") => more.reduce((n, r) => n + r[of], 0);
  return [...top, { is: "rest", name: "rest", title: "Everything else", keys: sum("keys"), bytes: sum("bytes"), expiring: sum("expiring") }];
}

/** What makes room in a full one. One that refuses writes says so at the top. */
const whatGoes = { no: "", lru: "the least recently used are dropped", lfu: "the least often used are dropped", random: "some are dropped", ttl: "what expires soonest is dropped" } as const;

/** The overview's own: five lines, and what else is worth knowing of the keys. */
export function WhatFills({ fill }: { fill: Fill }) {
  const { db, can, look, wake, doing } = useRedis();
  const { go } = usePageAddress();
  const { value, failed, asleep } = fill;
  const now = doing[db.id];
  const goes = partOf(db) >= 0.95 && whatGoes[dropOf(db.eviction_policy).drop];
  return (
    <section className="rd-memory" aria-label="What fills the memory">
      <header>
        <h2>
          What fills the memory {value && !asleep && <span>{counted(value.keys, "key")}</span>}
        </h2>
        <button className="rp-place" onClick={() => go({ place: "keys" })}>
          Keys
          <ChevronRight />
        </button>
      </header>
      {asleep ? (
        <div className="rd-empty">
          <p>It&apos;s asleep, so its keys can&apos;t be counted.</p>
          <Button disabled={!!now?.says} onClick={() => void wake(db)}>
            {now?.says ?? "Wake it"}
          </Button>
          {now?.failed && <p role="alert">{now.failed}</p>}
        </div>
      ) : failed && !value ? (
        <div className="rd-empty">
          <p role="alert">{failed}</p>
          <Button onClick={() => void fill.again()}>Try again</Button>
        </div>
      ) : !value ? (
        <div className="rd-fill" data-waiting aria-busy="true">
          {[0, 1, 2, 3, 4].map((i) => (
            <i key={i} />
          ))}
        </div>
      ) : !value.keys ? (
        <div className="rd-empty">
          <p>No keys in it.</p>
        </div>
      ) : (
        <>
          <FillLines rows={rowsOf(value)} most={5} open={can.contents ? (r) => (r.is === "start" ? look(startsWith(r.name)) : go({ place: "keys" })) : undefined} />
          <footer>
            <span>
              Expire within the hour <b>{counted(value.expire_within_hour, "key")}</b>
            </span>
            {goes && <span>It&apos;s full: {goes}</span>}
            {value.looked_at < value.keys && <span>Worked out from {counted(value.looked_at, "key")}</span>}
            <button onClick={() => go({ place: "slow" })}>
              Slow commands
              <ArrowRight />
            </button>
          </footer>
        </>
      )}
    </section>
  );
}
