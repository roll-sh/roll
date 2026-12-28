import { ArrowUpToLine, ChevronRight, CircleCheck, CircleX, Pause, Play, X } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { Link } from "@/components/link";
import { Portrait } from "@/components/repo/avatar";
import { listHead, listRow } from "@/components/repo/list-look";
import { changesetHref } from "@/components/repo/paths";
import { formatCount } from "@/lib/format-count";
import { codeApi, type CodeInfo, type Queue, type QueueEntry, type Repo } from "@/lib/code-api";
import { shortId } from "@/lib/code-names";
import { batchSegments, canWrite, formatWait, queueBusy, queueHeadline, queueLanes, waitSeconds } from "@/lib/queue";
import { ago, btn, Connecting } from "../ui";
import { CheckIcon, POLL_MS, useNow, type Run } from "./shared";

/**
 * The way onto the default branch: what waits, what's tested together now, and what left recently. Refetched
 * on every repo event (`tick`) and polled while the page is open.
 */
export function QueueTab({ repo, info, tick, busy, run }: { repo: Repo; info: CodeInfo; tick: number; busy: string | null; run: Run }) {
  const [queue, setQueue] = useState<Queue | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [version, setVersion] = useState(0);
  const now = useNow();
  const writer = canWrite(info, repo);

  useEffect(() => {
    let alive = true;
    let timer: ReturnType<typeof setTimeout>;
    let sleeping = false;
    const load = async () => {
      sleeping = false;
      // A hidden tab reads nothing; shown again, it reads at once.
      if (document.visibilityState === "hidden") {
        if (alive) {
          sleeping = true;
          timer = setTimeout(load, POLL_MS);
        }
        return;
      }
      try {
        const q = await codeApi.queue(repo.full_name);
        if (alive) (setQueue(q), setError(null));
      } catch (e) {
        if (alive) setError(e instanceof Error ? e.message : String(e));
      }
      if (alive) {
        sleeping = true;
        timer = setTimeout(load, POLL_MS);
      }
    };
    load();
    const back = () => {
      // Only a loop that's waiting: one mid-read goes on as it is.
      if (document.visibilityState !== "visible" || !sleeping) return;
      clearTimeout(timer);
      void load();
    };
    document.addEventListener("visibilitychange", back);
    return () => {
      alive = false;
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", back);
    };
  }, [repo.full_name, tick, version]);

  const act = async (key: string, fn: () => Promise<unknown>) => {
    await run(key, fn);
    setVersion((v) => v + 1);
  };

  if (!queue) {
    return error ? (
      <p className="text-[13px] text-danger">{error}</p>
    ) : (
      <div className="text-[13px] text-subtle"><Connecting shape="lines" rows={2} label="Loading the queue…" /></div>
    );
  }

  const q = queue;
  const lanes = queueLanes(q);
  const busyNow = queueBusy(q.state);
  const s = q.stats;

  const waiting = lanes.urgent.length + lanes.normal.length;
  const main = repo.default_branch;

  return (
    <div className="space-y-9">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0">
          <h2 data-headline="" className="text-[15px] font-semibold tracking-[-0.02em]">{busyNow ? <span className="shimmer">{queueHeadline(q)}</span> : queueHeadline(q)}</h2>
          <p className="mt-1 max-w-xl text-[13px] text-muted">
            {q.policy === "queue"
              ? `Pull requests that are ready are tested together here before they reach ${main}. If one breaks something, only that one is taken out.`
              : `The queue is off: pull requests land as soon as they merge cleanly, and the checks run on ${main} afterwards. Turn it on in Settings to test them first.`}
          </p>
        </div>
        {writer && q.policy === "queue" && (
          <button
            onClick={() => act("queue-pause", () => (q.paused ? codeApi.resumeQueue(repo.full_name) : codeApi.pauseQueue(repo.full_name)))}
            disabled={busy !== null}
            title={q.paused ? "Goes on landing" : `Nothing lands on ${main} until somebody resumes it`}
            className={btn}
          >
            {q.paused ? <Play className="size-3.5" /> : <Pause className="size-3.5" />}
            {q.paused ? "Resume" : "Pause"}
          </button>
        )}
      </div>

      {q.settings.error && (
        <p className="rounded-lg bg-danger/10 px-3 py-2 text-[13px] text-danger">
          roll.toml on {main} couldn&apos;t be read, so the defaults apply: {q.settings.error}
        </p>
      )}
      {error && <p className="text-[13px] text-danger">{error}</p>}

      {q.policy === "queue" && <Way queue={q} waiting={[...lanes.urgent, ...lanes.normal]} batch={lanes.batch} main={main} />}

      {q.batch && <Testing queue={q} batch={lanes.batch} repo={repo} now={now} />}

      {waiting > 0 && (
        <Part title="Waiting">
          {lanes.urgent.length > 0 && <Lane label="Urgent" entries={lanes.urgent} repo={repo} now={now} writer={writer} busy={busy} act={act} />}
          {lanes.normal.length > 0 && <Lane label={lanes.urgent.length ? "Then" : undefined} entries={lanes.normal} repo={repo} now={now} writer={writer} busy={busy} act={act} />}
        </Part>
      )}

      {q.recent.length > 0 && (
        <Part
          title="Recently"
          aside={
            q.last_green && (
              <Link href={changesetHref(repo.full_name, q.last_green)} title={`The newest commit on ${main} that passed every check`} className="hover:text-fg">
                last to pass everything: <span className="font-mono text-[12px]">{shortId(q.last_green)}</span>
              </Link>
            )
          }
        >
          <ul>
            {q.recent.map((e) => (
              <RecentRow key={e.id} entry={e} repo={repo} now={now} />
            ))}
          </ul>
        </Part>
      )}
      {!q.batch && !waiting && !q.recent.length && q.policy === "queue" && <p className="text-[13px] text-muted">Press Land on a pull request and it goes through here.</p>}
    </div>
  );
}

function Part({ title, aside, children }: { title: string; aside?: ReactNode; children: ReactNode }) {
  return (
    <section>
      <div className={listHead}>
        <h2>{title}</h2>
        {aside && <span className="font-normal text-subtle">{aside}</span>}
      </div>
      <div className="py-1">{children}</div>
    </section>
  );
}

/** Whose they are, the first few. */
function Faces({ of, most = 5 }: { of: readonly Pick<QueueEntry, "id" | "author" | "title">[]; most?: number }) {
  return (
    <span className="flex items-center -space-x-1.5">
      {of.slice(0, most).map((e) => (
        <span key={e.id} title={e.title} className="rounded-full bg-canvas ring-2 ring-canvas">
          <Portrait name={e.author} size={24} />
        </span>
      ))}
      {of.length > most && <span className="pl-3 text-[12px] text-muted">+{of.length - most}</span>}
    </span>
  );
}

/** The way a pull request takes: it waits, is tested with others, and lands. */
function Way({ queue: q, waiting, batch, main }: { queue: Queue; waiting: readonly QueueEntry[]; batch: readonly QueueEntry[]; main: string }) {
  const s = q.stats;
  const landed = q.recent.filter((e) => e.state === "landed");
  const small = s.batch_size < s.max_batch_size;
  const line = "h-px flex-1 bg-line-2";
  const steps: { name: string; says: string; on?: boolean; of: readonly QueueEntry[] }[] = [
    { name: "Waiting", says: waiting.length ? `${waiting.length} in line` : "Nobody in line", of: waiting },
    {
      name: "Tested together",
      says: small ? `${s.batch_size} at a time for now, since one failed` : `Up to ${s.max_batch_size} at a time`,
      on: !!q.batch,
      of: batch,
    },
    { name: `On ${main}`, says: s.landed_1h ? `${formatCount(s.landed_1h)} in the last hour, ${formatWait(s.avg_wait_s)} each` : "None in the last hour", of: landed },
  ];
  return (
    <ol className="grid grid-cols-3" aria-label="How a pull request lands">
      {steps.map((step, i) => (
        <li key={step.name} className="min-w-0 pr-3">
          <span className="flex h-9 items-center gap-3">
            {step.of.length ? (
              <span className={`flex shrink-0 rounded-full p-1 ${step.on ? "ring-1 ring-accent" : ""}`}>
                <Faces of={step.of} most={i === 1 ? 4 : 3} />
              </span>
            ) : (
              <span aria-hidden className="size-6 shrink-0 rounded-full border border-dashed border-line-3" />
            )}
            {i < 2 && <span aria-hidden className={line} />}
            {i < 2 && <ChevronRight aria-hidden className="-ml-4 size-4 shrink-0 text-subtle" strokeWidth={1.5} />}
          </span>
          <p className="mt-2 text-[13px] font-medium">{step.name}</p>
          <p className="mt-0.5 text-[12.5px] text-muted">{step.says}</p>
        </li>
      ))}
    </ol>
  );
}

/** What's tested now, in the order it lands, and how its checks do. Those a search for the broken one leaves out for now are pale. */
function Testing({ queue, batch, repo, now }: { queue: Queue; batch: QueueEntry[]; repo: Repo; now: number }) {
  const b = queue.batch!;
  const { segments, split } = batchSegments(b, batch);
  return (
    <Part title={b.state === "landing" ? "Landing now" : "Testing now"} aside={<span title={b.tip ? `As ${shortId(b.tip)}` : undefined}>for {formatWait(Math.max(0, now - b.started_at))}</span>}>
      {b.state === "bisecting" && (
        <p className="px-3 pt-2 pb-1 text-[13px] text-muted">
          A check failed. roll tests {split != null ? `the first ${split} of ${b.changes.length}` : "fewer of them"} to find the one that broke it. That one is taken out, and the others go on.
        </p>
      )}
      {b.checks.length > 0 && (
        <ul className="flex min-h-11 flex-wrap items-center gap-x-5 gap-y-1.5 px-3" aria-label="Checks">
          {b.checks.map((ck) => (
            <li key={ck.name} className="flex min-w-0 items-center gap-2 text-[13px]">
              <CheckIcon status={ck.status} />
              <span>{ck.name}</span>
              {ck.summary && <span className="truncate text-[12.5px] text-muted">{ck.summary}</span>}
            </li>
          ))}
        </ul>
      )}
      <ol aria-label="Pull requests tested together, in the order they land">
        {segments.map((sg, i) => {
          const e = batch.find((e) => e.change === sg.change);
          return (
            <li key={sg.change} className={`transition-opacity duration-300 motion-reduce:transition-none ${sg.tested ? "" : "opacity-50"}`}>
              {split != null && i === split && <p className="px-3 pt-2 pb-1 text-[12px] text-muted">Tested after these</p>}
              <Link href={`/${repo.full_name}/changes/${sg.number ?? sg.change}`} title={sg.title} className={listRow}>
                {e && <Portrait name={e.author} size={20} />}
                <span className="min-w-0 truncate text-[13.5px] font-medium">{sg.title}</span>
                <span className="shrink-0 text-[12.5px] text-muted">
                  #{sg.number ?? "?"}
                  {e && ` ${e.author}`}
                </span>
              </Link>
            </li>
          );
        })}
      </ol>
    </Part>
  );
}

function Lane({
  label,
  entries,
  repo,
  now,
  writer,
  busy,
  act,
}: {
  label?: string;
  entries: QueueEntry[];
  repo: Repo;
  now: number;
  writer: boolean;
  busy: string | null;
  act: (key: string, fn: () => Promise<unknown>) => Promise<void>;
}) {
  return (
    <section aria-label={label ?? "In line"}>
      {label && <h3 className="px-3 pt-2 text-[12.5px] text-muted">{label}</h3>}
      <ul>
        {entries.map((e) => (
          <li key={e.id} className={`rise ${listRow}`}>
            <span className="w-4 shrink-0 text-[12.5px] text-muted tabular-nums">{e.position ?? ""}</span>
            <Portrait name={e.author} size={20} />
            <Link href={`/${repo.full_name}/changes/${e.number}`} className="min-w-0 flex-1 py-1.5">
              <p title={e.title} className="truncate text-[13.5px] font-medium">{e.title}</p>
              <p className="truncate text-[12px] text-muted">
                #{e.number} {e.author}
                {e.enqueued_by && e.enqueued_by !== e.author && `, sent by ${e.enqueued_by}`}
              </p>
            </Link>
            <span className="shrink-0 text-[12.5px] text-muted tabular-nums">waits {formatWait(waitSeconds(e, now))}</span>
            {writer && (
              <span className="flex shrink-0 items-center gap-1">
                {e.lane !== "urgent" && (
                  <button
                    // Keeps its place in time: it moves ahead of every normal entry, behind urgent ones queued earlier.
                    onClick={() => act(`urgent-${e.change}`, () => codeApi.moveLane(e.change, "urgent"))}
                    disabled={busy !== null}
                    className="min-h-6 min-w-6 p-1 text-subtle transition hover:text-fg disabled:opacity-40"
                    title="Move ahead of the others"
                    aria-label={`Move #${e.number} to the urgent lane`}
                  >
                    <ArrowUpToLine className="size-3.5" />
                  </button>
                )}
                <button
                  onClick={() => act(`dequeue-${e.change}`, () => codeApi.dequeue(e.change))}
                  disabled={busy !== null}
                  className="min-h-6 min-w-6 p-1 text-subtle transition hover:text-fg disabled:opacity-40"
                  title="Remove from the queue"
                  aria-label={`Remove #${e.number} from the queue`}
                >
                  <X className="size-3.5" />
                </button>
              </span>
            )}
          </li>
        ))}
      </ul>
    </section>
  );
}

/** One that left: it landed, or was taken out and why (the first line, then the end of its output when asked). */
function RecentRow({ entry: e, repo, now }: { entry: QueueEntry; repo: Repo; now: number }) {
  const out = e.state === "ejected";
  const first = e.error?.trim() ?? "";
  const tail = e.output?.trim() ?? "";
  const took = formatWait(waitSeconds(e, now));
  return (
    <li className="rounded-lg px-3 py-2 transition-colors hover:bg-fg/[0.035]">
      <div className="flex items-center gap-3">
        {out ? <CircleX className="size-4 shrink-0 text-danger" strokeWidth={1.75} /> : <CircleCheck className="size-4 shrink-0 text-ok" strokeWidth={1.75} />}
        <Link href={`/${repo.full_name}/changes/${e.number}`} className="min-w-0 flex-1">
          <p title={e.title} className="truncate text-[13.5px] font-medium">{e.title}</p>
          <p className="truncate text-[12px] text-muted">
            #{e.number} {e.author}, {out ? `taken out after ${took}` : `landed in ${took}`}
          </p>
        </Link>
        {e.finished_at && <span className="shrink-0 text-[12px] text-muted">{ago(e.finished_at)}</span>}
      </div>
      {out && first && (
        <details className="group mt-1.5 ml-7">
          <summary className={`min-h-6 list-none text-[12.5px] text-danger marker:hidden ${tail ? "cursor-pointer" : ""}`}>
            {first}
            {tail && <span className="ml-2 text-muted group-open:hidden">Show output</span>}
          </summary>
          {tail && (
            <pre className="mt-2 max-h-64 overflow-auto rounded-lg bg-fg/[0.04] px-3 py-2 font-mono text-[11.5px] leading-5 whitespace-pre-wrap text-muted">
              {tail}
            </pre>
          )}
        </details>
      )}
    </li>
  );
}
