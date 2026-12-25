import type { NosqlDb } from "@/lib/nosql-api";
import { into, MomentField, type Span } from "../moment";
import { clockAt, dateAt } from "../trace";
import { earliest } from "./data";

const AGO = [[900, "15 minutes ago"], [3600, "An hour ago"], [86_400, "A day ago"], [7 * 86_400, "A week ago"]] as const;
export const when = (s: number) => `${dateAt(s)}, ${clockAt(s)}`;
/** What it can go back to, also in a minute: somebody has to read the question first. */
export const reach = (d: NosqlDb, now = Date.now() / 1000): Span => ({ start: Math.ceil(earliest(d, now + 60)), end: Math.floor(now) });
export const within = (d: NosqlDb, at: number) => into(reach(d), at);

/** A moment in a branch's history: typed, or one of the usual ones. `null` while what's typed is none. */
export function Moment({ span, value, onChange, label }: { span: Span; value: number | null; onChange: (at: number | null) => void; label: string }) {
  const { start, end } = span;
  return (
    <div className="ns-when">
      <MomentField className="ls-text" label={label} span={span} value={value} onChange={onChange} />
      <div>
        {AGO.filter(([s]) => end - s >= start).map(([s, says]) => (
          <button key={s} type="button" onClick={() => onChange(end - s)}>
            {says}
          </button>
        ))}
      </div>
    </div>
  );
}
