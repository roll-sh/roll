import { useState } from "react";
import { Check, RotateCcw, Send, Trash2 } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { setKnown } from "@/lib/known";
import { showNotice } from "@/lib/notice";
import { call } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { useOpenCard } from "../open";
import { Button, Heard } from "../states";
import { dropDead, failing, read, unanswered, useDead, useTasks, type Letter, type OpenRun, type Run } from "./data";
import { To, unread } from "./overview";
import { through } from "./went";
import { listed, stopOf, wentOf, when } from "./words";

/** Asks `work` of each, a few at a time, and stops at the first that can't. */
async function each<T, R>(all: readonly T[], work: (t: T) => Promise<R>, done?: (n: number) => void): Promise<{ got: R[]; error?: unknown }> {
  const got: R[] = [];
  let next = 0;
  let error: unknown;
  await Promise.all(
    [0, 1, 2, 3].map(async () => {
      while (next < all.length && error === undefined) {
        const t = all[next++];
        try {
          got.push(await work(t));
          done?.(got.length);
        } catch (e) {
          error ??= e;
        }
      }
    }),
  );
  return { got, error };
}
const many = (n: number, one: string) => `${n.toLocaleString("en-US")} ${n === 1 ? one : one + "s"}`;
const sinceOf = (all: readonly { at: number }[]) => (all.length > 1 ? `since ${when(all.at(-1)!.at)}` : when(all[0].at));

/** Goes on with failed runs from where each stopped, or starts one over. */
export function useAgain() {
  const { base, act, latest, functions, follow } = useTasks();
  const { go } = usePageAddress();
  const [busy, set] = useState<string>();
  const does = async (key: string, work: () => Promise<void>) => {
    set(key);
    try {
      await work();
    } finally {
      set(undefined);
      void latest.again();
      void functions.again();
    }
  };
  const started = async (r: Run, how: "retry" | "rerun", says: string) => {
    const path = `${base}/runs/${encodeURIComponent(r.id)}`;
    const done = await act(r.fn, how === "retry" ? "It didn't go on" : "It wasn't started again", () => call<{ id: string }>("POST", `${path}/${how}`));
    if (!done) return;
    if (how === "retry") setKnown<OpenRun>(path, (was) => ({ ...was, next: done.got.id }));
    follow(r.fn, [done.got.id]);
    showNotice({ text: `${r.fn} ${says}`, action: { label: "See", run: () => go({ place: "runs", item: done.got.id }) } });
  };
  /** What's done stays done, so there's nothing to ask first. */
  const goOn = (r: Run) => does(r.id, () => started(r, "retry", "goes on"));
  /** Every step happens again, so it says which had gone through. */
  const over = (run: Run | OpenRun) =>
    does("over", async () => {
      const r = "steps" in run ? run : (await act(run.fn, "It wasn't started again", () => read.run(base, run.id)))?.got;
      if (!r) return;
      const twice = [...new Set(r.steps.filter((s) => !s.failed && s.op === "run").map((s) => s.name))];
      const says = twice.length ? `Done already, and done a second time: ${twice.length > 4 ? `${twice.length} steps` : listed(twice)}.` : "No step had gone through, so nothing happens twice.";
      if (twice.length && !(await confirmAction(`Run ${r.fn} again? It starts from its first step, with the same data. ${says}`, { action: "Run it again", danger: false }))) return;
      await started(r, "rerun", "started");
    });
  const all = (fn: string, says: string) =>
    does(fn, async () => {
      if (!(await confirmAction(`Continue ${says} of ${fn}? Each goes on from where it stopped. What's done isn't done again.`, { action: "Continue them", danger: false }))) return;
      const done = await act(fn, "They didn't go on", async () => {
        const ids: string[] = [];
        for (;;) {
          const { runs, more } = await call<{ runs: string[]; more: boolean }>("POST", `${base}/functions/${encodeURIComponent(fn)}/retry`, {});
          ids.push(...runs);
          // Those that are on their way are followed even when the next can't be asked.
          follow(fn, runs);
          if (!more || !runs.length) return ids.length;
        }
      });
      if (done) showNotice({ text: done.got ? `${many(done.got, "run")} of ${fn} ${done.got === 1 ? "goes" : "go"} on` : "Somebody was faster: none was left", action: { label: "See", run: () => go({ place: "runs", of: fn }) } });
    });
  return { goOn, over, all, busy };
}

export function Failed() {
  const { base, fns, latest, went } = useTasks();
  const dead = useDead(base);
  const ill = new Set(fns.filter(failing).map((f) => f.id));
  const left = latest.value ? unanswered(latest.value.failed) : [];
  // What was just continued stays, to see how it went.
  const groups = [...left, ...Object.keys(went).filter((fn) => !left.some((g) => g.fn === fn)).map((fn) => ({ fn, runs: [] as Run[] }))].sort((a, b) => Number(ill.has(b.fn)) - Number(ill.has(a.fn)) || a.fn.localeCompare(b.fn));
  const queues = new Map<string, Letter[]>();
  for (const l of dead.value?.list ?? []) queues.set(l.queue ?? "", [...(queues.get(l.queue ?? "") ?? []), l]);
  const nothing = latest.value && dead.value && !groups.length && !queues.size;
  return (
    <div className="tk">
      <div className="tk-top">
        <h2>Failed</h2>
      </div>
      <Heard of={latest} what="what failed">
        {() =>
          nothing ? (
            <p className="tk-fine">
              <Check />
              Nothing failed that still needs you.
            </p>
          ) : (
            <>
              {groups.length > 0 && (
                <ul className="tk-failed" aria-label="Runs">
                  {groups.map((g) => (
                    <Runs key={g.fn} {...g} well={!ill.has(g.fn)} more={latest.value!.more} />
                  ))}
                </ul>
              )}
              {latest.value?.more && <p className="tk-quiet tk-none">These are the last 100 failed runs. There are older ones in Runs.</p>}
              {queues.size > 0 && (
                <>
                  <div className="tk-title tk-under">
                    <h2>Messages</h2>
                  </div>
                  <ul className="tk-failed" aria-label="Messages">
                    {[...queues].map(([queue, letters]) => (
                      <Letters key={queue} queue={queue} letters={letters} more={!!dead.value?.more} heard={dead.again} />
                    ))}
                  </ul>
                </>
              )}
              {dead.error && !dead.value && <p className="tk-quiet tk-none">Messages: {unread(dead.error)}</p>}
            </>
          )
        }
      </Heard>
    </div>
  );
}

function Runs({ fn, runs, well, more }: { fn: string; runs: readonly Run[]; /** It went through since: these are still to be looked at, but nothing is on fire. */ well: boolean; /** There may be older ones that aren't here. */ more: boolean }) {
  const { fns, went } = useTasks();
  const { can } = useOpenCard();
  const { goOn, over, all, busy } = useAgain();
  const last = runs[0] as Run | undefined;
  const w = went[fn];
  const going = w && !through(w);
  const says = more ? "every failed run" : many(runs.length, "run");
  return (
    <li>
      <To className="tk-fn" change={{ place: "runs", of: fn, show: last && !going ? "failed" : null }}>
        <strong>{fn}</strong>
        {going || !last ? (
          <span role="status">{w ? wentOf(w) : ""}</span>
        ) : (
          <span data-bad={well ? undefined : ""}>{w ? wentOf(w) : well ? `Works again. ${stopOf(last.stopped, true, false)}` : stopOf(last.stopped)}</span>
        )}
      </To>
      <span>{!going && last && `${many(runs.length, "run")}, ${sinceOf(runs)}`}</span>
      {can.change && !going && last && fns.some((f) => f.id === fn) && (
        <span className="tk-does">
          {/* It stopped in its code: going on ends there again unless that changed. */}
          {last.stopped?.at === "code" && runs.length === 1 && !more && (
            <button className="rp-place" disabled={!!busy} title="From its first step. What's done is done a second time." onClick={() => void over(last)}>
              {busy === "over" ? "Starting…" : "Start over"}
            </button>
          )}
          <Button disabled={!!busy} title="From where it stopped. What's done isn't done again." onClick={() => void (runs.length > 1 || more ? all(fn, says) : goOn(last))}>
            <RotateCcw />
            {busy && busy !== "over" ? "One moment…" : more ? "Continue all" : runs.length > 1 ? `Continue ${runs.length}` : "Continue"}
          </Button>
        </span>
      )}
    </li>
  );
}

function Letters({ queue, letters, more, heard }: { queue: string; letters: readonly Letter[]; /** There may be ones that aren't here. */ more: boolean; heard: () => Promise<void> }) {
  const { base, busy, act } = useTasks();
  const { can } = useOpenCard();
  const key = "dead:" + queue;
  const [done, count] = useState<number>();
  /** All there are, not only those that were read for the list. */
  const all = async () => (more ? (await read.allDead(base, queue || undefined)).list.filter((l) => (l.queue ?? "") === queue) : letters).map((l) => l.id);
  const send = async () => {
    const known = await act(key, "They weren't sent again", all);
    if (!known?.got.length) return void heard();
    const ids = known.got;
    if (ids.length > 1 && !(await confirmAction(`Send all ${many(ids.length, "message")} ${queue ? `of ${queue} ` : ""}again? They go out as fast as ${queue ? "the queue's limits let them" : "roll can send them"}.`, { action: "Send them", danger: false }))) return;
    let sent = 0;
    let asked = 0;
    const whole = await act(key, ids.length > 200 ? "Not all were sent again" : "They weren't sent again", async () => {
      for (; asked < ids.length; asked += 200) {
        const some = ids.slice(asked, asked + 200);
        const { retried } = await call<{ retried: number }>("POST", `${base}/dlq/retry`, { ids: some });
        sent += retried;
        if (retried >= some.length) dropDead(base, new Set(some));
        count(sent);
      }
    });
    count(undefined);
    if (whole && !sent) showNotice({ text: `${ids.length === 1 ? "It wasn't sent again, it" : "None were sent again, they"} changed in the meantime.` });
    else if (whole || sent) showNotice({ text: sent >= ids.length ? `${many(sent, "message")} on the way again` : `${sent.toLocaleString("en-US")} of ${many(ids.length, "message")} on the way again. ${whole ? "The others changed in the meantime." : "The rest is still here."}` });
    void heard();
  };
  const remove = async () => {
    const known = await act(key, "They weren't deleted", all);
    if (!known?.got.length) return void heard();
    const ids = known.got;
    if (!(await confirmAction(`Delete ${many(ids.length, "message")}? ${ids.length > 1 ? "They never went through, and they" : "It never went through, and it"} can't be sent again after this.`))) return;
    await act(key, "Not all were deleted", async () => {
      const { got, error } = await each(ids, (id) => call("DELETE", `${base}/dlq/${encodeURIComponent(id)}`).then(() => id), count);
      count(undefined);
      dropDead(base, new Set(got));
      if (error) throw error;
    });
    void heard();
  };
  const answers = [...new Set(letters.map((l) => (l.last?.status ? `${l.last.status}` : "nothing")))];
  return (
    <li>
      <To className="tk-fn" change={{ place: "messages", queue: queue || null, show: "failed" }}>
        <strong>{queue || "Without a queue"}</strong>
        <span data-bad="">{letters[0].kind === "pull" ? "Whoever took them never finished" : `Got ${listed(answers.slice(0, 3))} back, after ${letters[0].tries === 1 ? "1 try" : `${letters[0].tries} tries`}`}</span>
      </To>
      <span>
        {more ? `At least ${many(letters.length, "message")}` : `${many(letters.length, "message")}, ${sinceOf(letters)}`}
      </span>
      {can.change && (
        <span className="tk-does">
          {can.manage && (
            <button className="rp-place" disabled={busy === key} aria-label={`Delete those of ${queue || "no queue"}`} title="Delete" onClick={() => void remove()}>
              <Trash2 />
            </button>
          )}
          <Button disabled={busy === key} onClick={() => void send()}>
            <Send />
            {busy === key ? (done ? `${done.toLocaleString("en-US")} so far…` : "One moment…") : more ? "Send all again" : letters.length > 1 ? `Send ${letters.length.toLocaleString("en-US")} again` : "Send again"}
          </Button>
        </span>
      )}
    </li>
  );
}
