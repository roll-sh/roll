import { minutesSaid } from "@/lib/ci-ran";

const DAY = 86_400_000;
const named = new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric", timeZone: "UTC" });

/** A month's minutes, a bar a day, in UTC as they're billed: the days still to come have their place. */
export function CiDays({ days, height = 48 }: { days: readonly { day: string; minutes: number }[]; height?: number }) {
  const now = new Date();
  const first = Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), 1);
  const n = new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth() + 1, 0)).getUTCDate();
  const by = new Map(days.map((d) => [d.day, d.minutes]));
  const most = Math.max(1, ...by.values());
  return (
    <div role="img" aria-label="Minutes a day this month" className="flex items-stretch gap-[3px]" style={{ height }}>
      {Array.from({ length: n }, (_, i) => {
        const at = new Date(first + i * DAY);
        const minutes = by.get(at.toISOString().slice(0, 10)) ?? 0;
        const later = i + 1 > now.getUTCDate();
        return (
          <span key={i} title={later ? undefined : `${named.format(at)}: ${minutesSaid(minutes)} min`} className="group/day flex min-w-0 flex-1 items-end">
            <i
              className={`block w-full rounded-[2px] transition-opacity duration-150 group-hover/day:opacity-70 ${minutes ? "bg-(--kind-ci)" : later ? "bg-fg/[0.05]" : "bg-fg/[0.12]"}`}
              style={{ height: minutes ? `${Math.max(8, (minutes / most) * 100)}%` : 2 }}
            />
          </span>
        );
      })}
    </div>
  );
}

/** Every repository's days, added up. */
export function daysOf(repos: readonly { days: { day: string; minutes: number }[] }[]) {
  const sum = new Map<string, number>();
  for (const r of repos) for (const d of r.days) sum.set(d.day, (sum.get(d.day) ?? 0) + d.minutes);
  return [...sum].map(([day, minutes]) => ({ day, minutes }));
}
