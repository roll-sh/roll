import { useMemo } from "react";
import { X } from "lucide-react";
import { formatCount } from "@/lib/format-count";
import { rangeBounds } from "@/lib/search-discover";
import type { TimeBucket, TimeRange } from "@/lib/search-docs";

const DAY = 86_400_000;
/** As much as tells one bar from the next. */
const sayer = (zone: string) => {
  const at = (o: Intl.DateTimeFormatOptions) => new Intl.DateTimeFormat("en-US", { ...o, timeZone: zone, hourCycle: "h23" });
  const day = at({ month: "short", day: "numeric" });
  const minute = at({ month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
  const second = at({ hour: "2-digit", minute: "2-digit", second: "2-digit" });
  return (ms: number, step: number) => (step >= DAY ? day : step && step < 60_000 ? second : minute).format(ms);
};

/** How many documents there are over time. A bar shows only its own. */
export function Times({ by, of, range, pick, zone = "UTC" }: { /** In UTC, as the documents under it have it, unless they're shown in another. */ zone?: string; /** The field that says when. */ by: string; of: readonly TimeBucket[]; range: TimeRange; pick: (r: TimeRange) => void }) {
  const said = useMemo(() => sayer(zone), [zone]);
  if (!of.length && !("gte" in range)) return null;
  const most = Math.max(1, ...of.map((b) => b.count));
  const step = of.length > 1 ? of[1].key - of[0].key : 60_000;
  const end = (i: number) => of[i + 1]?.key ?? of[i].key + step;
  /** The one that isn't over yet, and the first where the time looked at begins within it: neither is all there. */
  const now = Date.now();
  const from = "gte" in range ? undefined : rangeBounds(range, now).gte;
  const partOf = (i: number) => (of[i].key <= now && now < end(i) ? ", so far" : i === 0 && from !== undefined && of[0].key < from ? ", not all of it" : "");
  return (
    <div className="se-times">
      {"gte" in range && (
        <div className="ns-looked">
          <button title="Show all of it" onClick={() => pick({ last: null })}>
            <span>
              From <b>{said(range.gte, 0)}</b> to <b>{said(range.lt, 0)}</b>
            </span>
            <X />
          </button>
        </div>
      )}
      {of.length > 1 && (
        <>
          <div role="group" aria-label="Documents over time">
            {of.map((b, i) => (
              <button key={b.key} disabled={!b.count} data-part={!!partOf(i) || undefined} title={`${said(b.key, step)}: ${formatCount(b.count)}${partOf(i)}`} aria-label={`${said(b.key, step)}: ${formatCount(b.count)} documents${partOf(i)}`} onClick={() => pick({ gte: b.key, lt: end(i) })}>
                <i style={{ transform: `scaleY(${b.count ? Math.max(0.05, b.count / most) : 0})` }} />
              </button>
            ))}
          </div>
          <p>
            <span>{said(of[0].key, step)}</span>
            <span>{by}, {zone === "UTC" ? "UTC" : zone.split("/").at(-1)!.replace(/_/g, " ") + " time"}</span>
            <span>{said(end(of.length - 1), step)}</span>
          </p>
        </>
      )}
    </div>
  );
}
