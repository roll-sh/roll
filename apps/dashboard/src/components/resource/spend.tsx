import { useLayoutEffect, useMemo, useRef } from "react";
import { ArrowRight, ChevronLeft, ChevronRight, ChevronsUpDown } from "lucide-react";
import type { Follow } from "./chart";
import type { Bill } from "./numbers";
import "./chart.css";

const named = new Intl.DateTimeFormat("en-US", { month: "long", timeZone: "UTC" });
const short = new Intl.DateTimeFormat("en-US", { month: "short", timeZone: "UTC" });
const usd = new Intl.NumberFormat("en-US", { style: "currency", currency: "USD" });
/** "$4.18". Less than a cent is still something. */
export const money = (n: number) => (n > 0 && n < 0.005 ? "less than $0.01" : usd.format(n));
/** "2026-12" and one before or after it. */
export function monthBy(month: string, by: number) {
  const [y, m] = month.split("-").map(Number);
  return new Date(Date.UTC(y, m - 1 + by)).toISOString().slice(0, 7);
}
const thisMonth = () => new Date().toISOString().slice(0, 7);

type Props = {
  /** Nothing while it's on its way: its place is kept, and everything around it is there already. */
  bill?: Bill;
  /** The month that was asked for ("2026-11"), this one when it's left out. */
  month?: string;
  /** It couldn't be read: tries that again. */
  late?: () => Promise<void>;
  /** Whose it is, beside the month, where the page shows more than one: a branch, or all of them. */
  of?: string;
  /** Shows the other: this one's, or everything's. */
  other?: () => void;
  /** What each part is called, as `{ compute: "Compute", stored: "2.6 GB stored" }`. One without a name isn't shown. */
  parts: Readonly<Record<string, string>>;
  /** Another month, `null` for this one. */
  pick?: (month: string | null) => void;
  /** Its first month: there's nothing before it. */
  since?: number;
  /** Follows the chart: the day somebody points at there is lit here. */
  follow?: Follow;
};

/** What a month cost, a day at a time, and where it's going. */
export function Spend({ bill, late, ...props }: Props) {
  const waited = useRef(false);
  if (bill) return <Drawn {...props} bill={bill} came={waited.current} />;
  waited.current = true;
  const month = props.month ?? thisMonth();
  return (
    <section className="rc-spend" aria-busy={!late} aria-label={`${named.format(startOf(month))} spend`}>
      <Head {...props} month={month} />
      <div className="rc-costs">
        {late ? (
          <p role="status">
            Couldn't read it
            <button onClick={() => void late()}>Try again</button>
          </p>
        ) : (
          <strong>&nbsp;</strong>
        )}
      </div>
      <div className="rc-days" />
      <Days month={month} />
      <div className="rc-parts">&nbsp;</div>
    </section>
  );
}
const startOf = (month: string) => new Date(month + "-01T00:00:00Z");
const daysIn = (first: Date) => new Date(Date.UTC(first.getUTCFullYear(), first.getUTCMonth() + 1, 0)).getUTCDate();

function Head({ month, of, pick, since = 0, other }: Pick<Props, "of" | "pick" | "since" | "other"> & { month: string }) {
  const first = startOf(month);
  return (
    <header>
      <h2>{named.format(first)} spend</h2>
      {pick && (
        <>
          <button aria-label="The month before" disabled={first.getTime() / 1000 <= since} onClick={() => pick(monthBy(month, -1))}>
            <ChevronLeft />
          </button>
          {month !== thisMonth() && (
            <button aria-label="The month after" onClick={() => pick(monthBy(month, 1) === thisMonth() ? null : monthBy(month, 1))}>
              <ChevronRight />
            </button>
          )}
        </>
      )}
      {other ? (
        <button data-whose onClick={other}>
          <span data-day>{of}</span>
          <ChevronsUpDown />
        </button>
      ) : (
        <span data-day>{of}</span>
      )}
    </header>
  );
}
function Days({ month }: { month: string }) {
  const first = startOf(month);
  const length = daysIn(first);
  return (
    <footer aria-hidden>
      {[1, 8, 15, 22, length].map((d) => (
        <span key={d} style={{ left: (d === 1 ? 0 : d === length ? 100 : ((d - 0.5) / length) * 100) + "%" }}>
          {d === 1 ? `${short.format(first)} 1` : d}
        </span>
      ))}
    </footer>
  );
}

function Drawn({ bill, of = "", other, parts, pick, since, follow, came }: Omit<Props, "bill" | "late" | "month"> & { bill: Bill; /** Its place was empty until now. */ came: boolean }) {
  const root = useRef<HTMLElement>(null);
  const first = startOf(bill.month);
  const length = daysIn(first);
  const today = bill.days.length;
  const days = useMemo(() => {
    const left = length - today;
    const each = left ? Math.max(0, (bill.projected_usd ?? 0) - bill.total_usd) / left : 0;
    return [...bill.days.map((d) => d.usd), ...Array.from({ length: left }, () => each)];
  }, [bill, length, today]);
  const most = Math.max(...days, 1e-9);
  const now = bill.month === thisMonth();
  const name = short.format(first);

  const light = useRef<(day: number | null) => void>(() => {});
  useLayoutEffect(() => {
    const bars = root.current!.querySelectorAll<HTMLElement>(".rc-days > div");
    const label = root.current!.querySelector("[data-day]")!;
    light.current = (day) => {
      const lit = day ?? (now ? today - 1 : -1);
      bars.forEach((b, i) => b.toggleAttribute("data-current", i === lit));
      label.textContent = day === null ? of : `${name} ${day + 1}, ${money(days[day])}${day >= today ? " expected" : ""}`;
    };
    light.current(null);
    if (!follow) return;
    follow.current = (at) => {
      const d = at === null ? null : new Date(at * 1000).toISOString();
      light.current(d?.startsWith(bill.month) ? Number(d.slice(8, 10)) - 1 : null);
    };
    return () => {
      follow.current = () => {};
    };
  });
  return (
    <section className="rc-spend" ref={root} data-came={came || undefined} aria-label={`${named.format(first)} spend`}>
      <Head month={bill.month} of={of} pick={pick} since={since} other={other} />
      <div className="rc-costs">
        <strong>{money(bill.total_usd).replace(/^l/, "L")}</strong>
        {today < length && bill.projected_usd !== null && bill.projected_usd > bill.total_usd && (
          <span>
            <ArrowRight size={14} />
            about {money(bill.projected_usd)} by the end of the month
          </span>
        )}
      </div>
      <div className="rc-days" aria-hidden onPointerLeave={() => light.current(null)}>
        {days.map((usd, i) => (
          <div key={i} data-ahead={(i >= today && usd > 0) || undefined} onPointerEnter={() => light.current(i)}>
            <i style={{ height: (usd / most) * 100 + "%" }} />
          </div>
        ))}
      </div>
      <Days month={bill.month} />
      <div className="rc-parts">
        {bill.parts.map(
          (p) =>
            parts[p.key] && (
              <span key={p.key}>
                {parts[p.key]} <b>{money(p.usd)}</b>
              </span>
            ),
        )}
      </div>
    </section>
  );
}
