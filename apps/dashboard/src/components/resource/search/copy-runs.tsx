import { useEffect, useRef, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { aliasOffer, droppedByReason, isSaas, nextSteps, sinceProblem, type SaasPlan, type TaskState } from "@/lib/search-migrate";
import { Folded } from "../settings";
import { Button } from "../states";
import { deleteRow, farOf, forgetRun, nameRow, sawRun, stateOf, stepRow, stopRow, under, type Row, type Run } from "./copying";
import { useSearch, why } from "./data";
import { Far } from "./file-new";

const many = (n: number, one: string, more = `${one}s`) => `${formatCount(n)} ${n === 1 ? one : more}`;
const docs = (n: number) => many(n, "document");

/** The copies on their way here, and what's left to do once they came. */
export function Runs({ run, taken, open, more }: { run: Run; taken: readonly string[]; open: (index: string) => void; more: () => void }) {
  const { cluster: c } = useSearch();
  const going = under(run);
  const waits = going.some((r) => r.queued);
  const head = useRef<HTMLHeadingElement>(null);
  useEffect(() => head.current?.focus(), []);
  const over = !going.length && !run.seen;
  useEffect(() => {
    if (over) sawRun(c.id);
  }, [c.id, over]);
  const failed = run.rows.filter((r) => !["running", "waiting", "done"].includes(stateOf(r))).length;
  const far = farOf(run.rows);
  return (
    <div className="se-feed">
      <div>
        <header>
          <div>
            <h2 ref={head} tabIndex={-1}>
              {`From ${run.from}`}
            </h2>
            <p role="status">{going.length ? `${run.rows.length === 1 ? "It" : `${going.length} of ${run.rows.length}`} ${going.length === 1 ? "is on its" : "are on their"} way${far === undefined ? "" : `, ${Math.floor(far * 100)}% is here`}` : failed ? `${failed} of ${run.rows.length} didn't come through` : run.rows.length === 1 ? "It's here" : `All ${run.rows.length} are here`}</p>
          </div>
          {!going.length && (
            <div>
              <Button onClick={() => (forgetRun(c.id), more())}>Copy more</Button>
            </div>
          )}
        </header>
        <ul className="se-runs">
          {run.rows.map((r) => (
            <One key={r.dest} row={r} run={run} taken={taken} open={() => open(r.dest)} />
          ))}
        </ul>
        {going.length > 0 && <p>{waits ? "Two are copied at a time. Those that wait begin only while this tab is open; the others go on without it." : "They go on without this page, also when you close it."}</p>}
      </div>
    </div>
  );
}

const SAYS: Record<TaskState | "waiting", string> = { waiting: "Waits for its turn", running: "Copying", done: "Here", cancelled: "Stopped", lost: "Stopped", failed: "Failed" };
function One({ row: r, run, taken, open }: { row: Row; run: Run; taken: readonly string[]; open: () => void }) {
  const { cluster: c } = useSearch();
  const state = stateOf(r);
  const busy = !!r.busy;
  const half = !!r.task && ["cancelled", "lost", "failed"].includes(state);
  const next = run.form && !r.deleted ? nextSteps(r, state === "waiting" ? undefined : state) : null;
  const offer = state === "done" && !r.plan && !r.step && !r.named ? aliasOffer(r.index, r.dest, new Set(taken)) : null;
  const same = r.dest === r.index;
  // An index can't have its own name as another one.
  const [name, call] = useState(same ? "" : r.index);
  const [key, type] = useState("");
  const [since, tell] = useState("");
  const [stays, say] = useState("");
  const keyed = run.form && isSaas(run.form.kind) && run.form.kind !== "meilisearch";
  const step = (what: "copy" | "catch_up") => {
    const not = keyed && !key.trim() ? "It needs the key again, since roll didn't keep it." : what === "catch_up" ? sinceProblem(since) : null;
    say(not ?? "");
    if (!not) void stepRow(c.id, r, what, { key, since: what === "catch_up" ? since.trim() : "" }).then(() => type(""));
  };
  const moves = (from: string[]) => confirmAction(`Let ${name.trim()} lead to ${r.dest}? It leads to ${from.join(", ")} now. Apps that ask for it get what was copied from then on.`, { action: "Let it lead here" });
  const remove = async () => {
    if (await confirmAction(`Delete ${r.dest}? The ${docs(r.at?.copied ?? 0)} that came go with it. Nothing changes where they came from.`, { action: "Delete", danger: true })) await deleteRow(c.id, r);
  };
  const says = r.deleted ? "Deleted" : r.step === "cutover" ? `${r.alias ?? r.index} leads to it now` : r.step === "catch_up" && state === "done" ? "Here, with what changed since" : SAYS[state];
  const error = r.error ?? (state === "lost" ? "The cluster started again while it was copied, so only a part of it came." : r.at?.error);
  const dropped = droppedByReason(r.dropped ?? []);
  return (
    <li>
      <header>
        <h3>
          {r.dest}
          {r.dest !== r.index && <small>{`from ${r.index}`}</small>}
        </h3>
        <span data-bad={state === "failed" || state === "lost" || undefined} data-busy={state === "running" || undefined}>
          {says}
        </span>
        {state === "running" && (
          <Button disabled={busy} onClick={() => void stopRow(c.id, r)}>
            {r.busy === "stop" ? "Stopping" : "Stop"}
          </Button>
        )}
        {half && !r.deleted && (
          <Button disabled={busy} onClick={() => void remove()}>
            Delete what came
          </Button>
        )}
        {state === "done" && <Button onClick={open}>Open it</Button>}
      </header>
      {state === "running" && <Far part={r.at?.fraction ?? undefined} label={r.dest} />}
      {r.task && r.at && !r.deleted && state !== "lost" && <p>{state === "running" && r.at.total ? `${formatCount(r.at.copied)} of ${docs(r.at.total)}` : docs(r.at.copied)}</p>}
      {error && !r.deleted && <p role="alert">{why(new Error(error))}</p>}
      {r.plan && !r.step && state !== "running" && <Becomes plan={r.plan} />}
      {dropped.length > 0 && (
        <Folded title={`${r.dropped!.length} ${r.dropped!.length === 1 ? "setting" : "settings"} didn't come along`}>
          <dl className="se-left">
            {dropped.map((d) => (
              <div key={d.reason}>
                <dt>{d.settings.join(", ")}</dt>
                <dd>{d.reason}</dd>
              </div>
            ))}
          </dl>
        </Folded>
      )}
      {offer !== null && (
        <div className="se-after">
          <p>{`Apps that ask for ${r.index} find it here too, if that name leads to it.`}</p>
          <div>
            <input className="ls-text" aria-label="The name that leads to it" spellCheck={false} autoCapitalize="none" autoComplete="off" value={name} onChange={(e) => call(e.target.value)} />
            <Button disabled={busy || !name.trim()} onClick={() => void nameRow(c.id, r, name.trim(), moves)}>
              Let it lead here
            </Button>
          </div>
        </div>
      )}
      {r.named && <p>{`${r.named} leads to it now.`}</p>}
      {next && (
        <div className="se-after">
          {next === "after" && <p>{`Something may have changed there since the copy began. Bring that too${same ? " before your apps ask here." : ", and then let the old name lead here."}`}</p>}
          {next === "resume" && <p>It goes on where it stopped.</p>}
          <div>
            {keyed && <input className="ls-text" type="password" aria-label={`The key for ${r.index} again`} placeholder="The key again" autoComplete="off" value={key} onChange={(e) => (type(e.target.value), say(""))} />}
            {next === "after" && <input className="ls-text" aria-label="The field with the time of the last change" title="With it only what changed is read" placeholder="updated_at, if it has one" spellCheck={false} autoCapitalize="none" autoComplete="off" value={since} onChange={(e) => (tell(e.target.value), say(""))} />}
            <Button disabled={busy} onClick={() => step(next === "resume" ? "copy" : "catch_up")}>
              {next === "resume" ? "Go on" : "Bring what changed"}
            </Button>
          </div>
          {next === "after" && (
            <div>
              <input className="ls-text" aria-label="The name that leads to it" placeholder={same ? "Another name for it, if apps ask for one" : undefined} spellCheck={false} autoCapitalize="none" autoComplete="off" value={name} onChange={(e) => call(e.target.value)} />
              <Button disabled={busy || !name.trim()} onClick={() => void stepRow(c.id, r, "cutover", { alias: name.trim(), moves })}>
                Let it lead here
              </Button>
            </div>
          )}
        </div>
      )}
      {(stays || r.wrong) && <p role="alert">{stays || why(new Error(r.wrong))}</p>}
    </li>
  );
}

const LEFT: Record<string, string> = { setting: "Settings", field: "Fields", replica: "Other orders", synonym: "Synonyms", rule: "Rules" };
/** What an index of one of the others becomes here, and what of it doesn't come along. */
export function Becomes({ plan: p }: { plan: SaasPlan }) {
  const left = p.not_mapped.length + p.not_mapped_more;
  const sorts = Object.keys(p.sort_templates ?? {}).length;
  return (
    <>
      <p>{`${[many(p.mappings, "field"), p.synonyms > 0 && many(p.synonyms, "synonym"), p.rules > 0 && many(p.rules, "rule"), sorts > 0 && many(sorts, "other order")].filter(Boolean).join(", ")}. Its ${p.id_field} tells documents apart. Apps search it by the template ${p.search_template}.`}</p>
      {(left > 0 || p.notes.length > 0) && (
        <Folded title={left ? `${many(left, "thing doesn't", "things don't")} come along` : "Good to know"}>
          <dl className="se-left">
            {p.not_mapped.map((n, i) => (
              <div key={i}>
                <dt>
                  {n.name}
                  <small>{LEFT[n.kind] ?? n.kind}</small>
                </dt>
                <dd>{n.reason}</dd>
              </div>
            ))}
          </dl>
          {p.not_mapped_more > 0 && <p>{`And ${formatCount(p.not_mapped_more)} more.`}</p>}
          {p.notes.map((n) => (
            <p key={n}>{n}</p>
          ))}
        </Folded>
      )}
    </>
  );
}
