import { Link } from "@/components/link";
import { productBySlug } from "@/lib/marketing";
import type { Day } from "./day";
import { command, hhmm } from "./job";

interface Row {
  key: string;
  /** Minutes into the day. An interval has none. */
  min: number | null;
  says: string;
  code: string;
  own?: boolean;
}

const theDay = (zone: string): Row[] => [
  { key: "tidy", min: 120, says: "Tidy up every night.", code: `roll tasks schedules create '0 2 * * *' --url https://example.com/tidy --tz ${zone}` },
  { key: "paper", min: 540, says: "Send the paper every morning.", code: `roll tasks schedules create '0 9 * * *' --url https://example.com/paper --tz ${zone}` },
  {
    key: "steps",
    min: 787,
    says: "A long job in steps. A finished step keeps its result.",
    code: `await step.run("charge the card", () => charge(order));\nawait step.run("print the label", () => print(order));\nawait step.run("send the email", () => email(order));`,
  },
  {
    key: "line",
    min: 930,
    says: "Ten calls at once, let through one at a time.",
    code: `roll tasks queues set courier --parallelism 1\nroll tasks publish https://example.com/courier --queue courier`,
  },
  { key: "nap", min: 1080, says: "Wait in the middle of a job, then go on.", code: `await step.sleep("wait", "3d");` },
];

/** The same day as commands and code, with the visitor's own jobs in their places. */
export function Written({ day, zone }: { day: Day | null; zone: string }) {
  const own: Row[] = (day?.owns.list ?? []).map((o) => ({
    key: `own${o.id}`,
    min: o.job.kind === "interval" ? null : o.job.min,
    says: `Yours: ${o.job.says}.`,
    code: command(o.job, zone),
    own: true,
  }));
  const rows = [...theDay(zone), ...own].sort((a, b) => (a.min ?? -1) - (b.min ?? -1));
  return (
    <section id="written" aria-labelledby="written-title" className="td-written">
      <h2 id="written-title">
        Tomorrow it does <br />
        the same again.
      </h2>
      <p className="td-lead">
        This is that day, written down. You keep your own code where it is. roll calls it at the right moment and signs every call, so your code can check that it came from roll.
      </p>
      <ol className="td-list">
        {rows.map((r) => {
          const time = r.min === null ? "00–24" : hhmm(r.min);
          return (
            <li key={r.key} data-own={r.own || undefined}>
              <a
                href="#day"
                aria-label={`${r.min === null ? "All day" : time}. Go back to it.`}
                onClick={(e) => {
                  if (!day) return;
                  e.preventDefault();
                  day.glideTo((r.min ?? 0) / 60 + 0.03);
                }}
              >
                {time}
              </a>
              <div>
                <p>{r.says}</p>
                <pre>{r.code.split(/(--\w+)/).map((part, i) => (i % 2 ? <span key={i}>{part}</span> : part))}</pre>
              </div>
            </li>
          );
        })}
      </ol>
      <div className="td-end">
        <Link href="/dashboard" className="td-go">
          Get started
        </Link>
        {productBySlug("tasks")?.status && <p>{productBySlug("tasks")?.status}</p>}
        <p>Now and then a call arrives twice, so your code should be able to handle a repeat.</p>
        <p>
          The commands go to your own Tasks server: its address in <code>ROLL_TASKS_URL</code> and an API key in <code>ROLL_TASKS_TOKEN</code>.
        </p>
      </div>
    </section>
  );
}
