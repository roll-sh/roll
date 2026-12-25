import { useState } from "react";
import { Portrait } from "@/components/repo/avatar";
import { formatCount } from "@/lib/format-count";
import { useKnown } from "@/lib/known";
import { ApiError } from "@/lib/roll-api";
import { Line, Lines, Setting } from "../settings";
import { calledIn, pathOf, useNosql, why } from "./data";
import { FEW, readOpened, type Answer, type Row } from "./keeps";
import { when } from "./moment";

const what = ({ how, items, count, refused }: Row) => {
  if (refused) return count > 1 ? `was refused ${count} times` : "was refused";
  const n = items ?? 0;
  const of = how === "statements" ? (n ? `the text of ${formatCount(n)} ${n === 1 ? "statement" : "statements"}` : "statements' text") : n ? `${formatCount(n)} ${n === 1 ? "row" : "rows"}` : "rows";
  return `${of}${count > 1 ? `, ${count} times` : ""}`;
};

/** Everybody who opened rows of the page's branch in the last 90 days. Nothing where the server keeps no such record for whoever looks. */
export function Opened() {
  const { db, all } = useNosql();
  return <OpenedBy key={db.id} path={pathOf(db.id)} name={all.length > 1 ? `Who opened rows of ${calledIn(all, db)}` : "Who opened rows"} what={what} />;
}
type Props = { path: string; name: string; /** "20 rows, 3 times". */ what: (row: Row) => string };
export function OpenedBy({ path, name, what }: Props) {
  const heard = useKnown<Answer>(`${path}/opened`, { every: 60_000, read: () => readOpened(path, FEW) });
  const [older, set] = useState<Answer>();
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const missing = heard.error instanceof ApiError && [403, 404].includes(heard.error.status);
  if (missing && !heard.value) return null;
  const rows = [...(heard.value?.rows ?? []), ...(older?.rows ?? [])].filter((r, i, all) => all.findIndex((x) => x.id === r.id) === i);
  const next = older ? older.next : heard.value?.next;
  const more = async () => {
    work(true);
    say("");
    try {
      const got = await readOpened(path, 50, next!);
      set((was) => ({ rows: [...(was?.rows ?? []), ...got.rows], next: got.next }));
    } catch (e) {
      say(why(e));
    }
    work(false);
  };
  return (
    <Setting name={name} hint="In the last 90 days.">
      <Lines>
        {rows.map((r) => {
          const who = r.by.name ?? (r.by.kind === "person" ? "Somebody" : "A key");
          return (
            <Line key={r.id}>
              <Portrait name={who} size={22} />
              <b>{who}</b>
              <span data-wide className="ns-read">{what(r)}</span>
              <span className="ls-gap" />
              <span>{when(r.at / 1000)}</span>
            </Line>
          );
        })}
        {!rows.length && (
          <Line>
            <span data-wide>{heard.value ? "Nobody has" : heard.error ? "Couldn't read who has" : "Looking…"}</span>
            {heard.error && !heard.value && (
              <button type="button" className="ls-button" data-quiet onClick={() => void heard.again()}>
                Try again
              </button>
            )}
          </Line>
        )}
        {wrong && (
          <Line>
            <span data-wide role="alert">
              {wrong}
            </span>
          </Line>
        )}
        {next && (
          <button type="button" className="ls-add" disabled={busy} onClick={() => void more()}>
            {busy ? "Reading…" : "Show older"}
          </button>
        )}
      </Lines>
    </Setting>
  );
}
