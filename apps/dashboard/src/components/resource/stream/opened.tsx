import { useState } from "react";
import { knownNow, useKnown } from "@/lib/known";
import { ApiError, callQuiet } from "@/lib/roll-api";
import { Button, Heard } from "../states";
import { Quiet } from "./parts";
import { many, whenExactly, whyOf } from "./words";

/** Who opened something, as the server wrote it down: never what was in it. */
type Row = { id: string; at: number; count: number; how?: string; item: string | null; items: number | null; refused: boolean; by: { kind: string; name: string | null } };
type Answer = { rows: Row[]; next: string | null; since: number; items_hidden: boolean };
const page = 50;
const read = (path: string, cursor?: string) => callQuiet<Answer>(`${path}/opened?limit=${page}${cursor ? `&cursor=${encodeURIComponent(cursor)}` : ""}`);

/** Whether this server keeps that list. Undefined until it has said: an error says neither. */
export function useKeepsOpened(path: string) {
  const { value, error } = useKnown<Answer>(`${path}/opened`, { every: 60_000, read: () => read(path) });
  if (error instanceof ApiError && error.status === 404) return false;
  return value ? true : undefined;
}
/** The same, where only an answer that has come counts. */
export const isListed = (path: string) => !!knownNow<Answer>(`${path}/opened`);
/** What's said before anything stored is opened, where the server does it. */
export const Recorded = ({ path }: { path: string }) => (useKeepsOpened(path) ? <Quiet>roll writes down who opened them and when.</Quiet> : null);
/** Everybody who opened messages here in the last 90 days. */
export function Opened({ path, of }: { path: string; /** How an item is said: "page.viewed, partition 4". */ of: (item: string) => string }) {
  const heard = useKnown<Answer>(`${path}/opened`, { every: 30_000, read: () => read(path) });
  const [older, set] = useState<{ rows: Row[]; next: string | null }>();
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const more = async (cursor: string) => {
    work(true);
    say("");
    try {
      const got = await read(path, cursor);
      set((had) => ({ rows: [...(had?.rows ?? []), ...got.rows], next: got.next }));
    } catch (e) {
      say(whyOf(e));
    }
    work(false);
  };
  return (
    <div className="fl-page">
      <h2>Opened messages</h2>
      <Quiet>Who opened what&apos;s stored here in the last 90 days</Quiet>
      <Heard of={heard} what="who opened messages">
        {(a) => {
          const rows = [...a.rows, ...(older?.rows ?? [])].filter((r, i, all) => all.findIndex((x) => x.id === r.id) === i);
          const next = older ? older.next : a.next;
          return (
            <>
              {rows.length ? (
                <ul className="fl-lines fl-opened">
                  {rows.map((r) => (
                    <li key={r.id}>
                      <div>
                        <strong>{r.by.name ?? (r.by.kind === "person" ? "Somebody" : "A key")}</strong>
                        <span>
                          {r.refused ? "was refused " : ""}
                          {r.how === "credentials" ? `the password of ${r.item ?? "a login"}, a new one` : r.how === "keys" ? "a new key's secret" : `${r.items ? many(r.items, "message") : "messages"}${r.item ? ` in ${of(r.item)}` : ""}`}
                          {r.count > 1 && `, ${r.count} times`}
                        </span>
                        <em>{whenExactly(r.at)}</em>
                      </div>
                    </li>
                  ))}
                </ul>
              ) : (
                <p className="fl-says">Nobody has.</p>
              )}
              {a.items_hidden && <Quiet>Which ones is shown to those who may open them.</Quiet>}
              {wrong && <Quiet bad>{wrong}</Quiet>}
              {next && (
                <Button className="fl-more" disabled={busy} onClick={() => void more(next)}>
                  {busy ? "Reading…" : "Older"}
                </Button>
              )}
            </>
          );
        }}
      </Heard>
    </div>
  );
}
