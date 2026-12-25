import { useMemo } from "react";
import { ArrowRight, GitBranch, History, Trash2 } from "lucide-react";
import { usePageAddress } from "../address";
import type { Mark } from "../chart";
import { useDeployMarks } from "../deploys";
import { Still } from "../doing";
import { Timeline, useMoment } from "../moment";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { span } from "../postgres/words";
import { Button, Say } from "../states";
import { clockAt, dateAt, momentAt } from "../trace";
import { UsedBy } from "../used-by";
import { BranchMenu, Naming } from "./branch-menu";
import { awake, pathOf, useArchives, markOf, useRedis, useRedisNumbers, type Db } from "./data";
import { bytes } from "./words";
import "../postgres/backups.css";

const when = (s: number) => `${dateAt(s)}, ${clockAt(s)}`;
const busiest = [["commands", "Commands"], ["connections_max", "Connections"]] as const;

/** The database as it was: opened as a branch beside it, or brought back to it. And its branches. */
export function Past() {
  const { db, draft, setDraft, all, can } = useRedis();
  const { go } = usePageAddress();
  const now = Date.now() / 1000;
  // What it still goes back to in a minute: somebody has to read the question first.
  const start = Math.ceil(Math.max(now + 60 - db.history_retention_s, db.created_at, db.restorable_from ?? 0));
  return (
    <div className="rd-place">
      <div className="rd-bar">
        <BranchMenu />
        <button className="rp-place rd-end" onClick={() => go({ place: "settings", item: "storage" })}>
          {db.history_retention_s ? `Goes back ${span(db.history_retention_s)}` : "No history kept"}
        </button>
      </div>
      <div className="rd-past pg-back">
        {!db.history_retention_s ? (
          <Say title="Its history isn't kept">{`${db.name} can't go back to an earlier moment. Settings has how long its history is kept.`}</Say>
        ) : now - start < 60 ? (
          <Say title="Nothing to go back to yet">{`${db.name} was made a moment ago. From now on you can go back to any second.`}</Say>
        ) : (
          <Back key={db.id} start={start} />
        )}
        {draft && !draft.at && !draft.archive && (
          <section className="rd-making">
            <h2>New branch</h2>
            <Naming from={db.name} says={`Everything ${db.name} holds now. What's written to one isn't seen in the other.`} done={() => setDraft(null)} />
          </section>
        )}
        <section className="pg-kept rd-branches">
          <header>
            <h2>
              Branches <span>{all.length - 1 || ""}</span>
            </h2>
            {can.change && !draft && (
              <Button onClick={() => setDraft({})}>
                <GitBranch />
                New branch
              </Button>
            )}
          </header>
          {all.length > 1 ? all.slice(1).map((d) => <Branch key={d.id} of={d} />) : <p className="rd-quiet">A branch is a copy with everything in it, made in a moment. It costs nothing while it sleeps but what it stores.</p>}
        </section>
      </div>
    </div>
  );
}

function Back({ start }: { start: number }) {
  const { db, can, doing, restore, restored, draft, setDraft } = useRedis();
  const { usedBy } = useOpenCard();
  const moment = useMoment({ start, end: Math.floor(Date.now() / 1000) });
  const { at } = moment;
  const numbers = useRedisNumbers(db.id, moment.window);
  const deploys = useDeployMarks();
  const { value: held, again: read } = useArchives(db.id);
  const archives = useMemo(() => held ?? [], [held]);
  const marks: Mark[] = useMemo(() => [...(deploys ?? []), ...archives.map((a) => ({ at: a.until, label: `${db.name} was brought back` }))], [deploys, archives, db.name]);
  const busy = doing[db.id];
  const last = restored?.id === db.id ? restored : null;
  return (
    <>
      <Timeline of={moment} path={pathOf(db.id)} by={busiest} numbers={numbers.value} marks={marks} />
      {draft?.at || draft?.archive ? (
        <section className="rd-making">
          <h2>New branch</h2>
          <Naming from={db.name} says={draft.archive ? `What ${db.name} held until ${when(draft.archive.until)}.` : `What ${db.name} held at ${momentAt(draft.at!)}.`} done={() => setDraft(null)} />
        </section>
      ) : (
        <div className="pg-ways">
          <section>
            <h2>Open it beside {db.name}</h2>
            <p>A branch with everything as it was then. {db.name} stays as it is.</p>
            {can.change && (
              <Button data-main disabled={!!busy?.says || moment.off} onClick={() => setDraft({ at })}>
                <GitBranch />
                Branch from then
              </Button>
            )}
          </section>
          <section>
            <h2>Bring {db.name} back</h2>
            <p>
              Takes back everything written in the last <b ref={moment.gone} />, whoever wrote it.{held && " What it holds now can still be opened as a branch."}
            </p>
            {can.manage ? (
              <Button disabled={!!busy?.says || moment.off} onClick={() => void restore(at, !!held).then(read)}>
                <History />
                {busy?.says ? <Still {...busy} /> : `Restore ${db.name}`}
              </Button>
            ) : (
              <small>
                {can.change ? "Only admins can bring it back. " : db.protected ? "Only admins can do either. " : "Your role can't do either. "}
                <AskAdmins environment={markOf(db)} />
              </small>
            )}
            {busy?.failed && (
              <p role="alert" className="pg-notdone">
                {busy.failed}
              </p>
            )}
          </section>
        </div>
      )}
      {(archives.length > 0 || last) && (
        <section className="pg-kept">
          <header>
            <h2>{last ? `${db.name} is back at ${momentAt(last.at)}` : `What ${db.name} held before`}</h2>
            {last && usedBy.length > 0 && <UsedBy />}
          </header>
          {last && !held && (
            <p className="rd-quiet">
              What it held before that is kept as <code>{last.before}</code>
            </p>
          )}
          {[...archives]
            .sort((a, z) => z.until - a.until)
            .map((a) => (
              <div key={a.archive}>
                <button className="pg-hold" disabled={!can.change} onClick={() => setDraft({ archive: a })}>
                  <History />
                  <span>As it was until {when(a.until)}</span>
                  <small>{`kept until ${when(a.until + db.history_retention_s)}`}</small>
                  {can.change && (
                    <b>
                      Open as a branch
                      <ArrowRight />
                    </b>
                  )}
                </button>
              </div>
            ))}
        </section>
      )}
    </>
  );
}

function Branch({ of: d }: { of: Db }) {
  const { pick, db, all, can, doing, remove } = useRedis();
  const now = doing[d.id];
  const from = all.find((p) => p.id === d.parent_id);
  return (
    <div>
      <button className="pg-hold" aria-current={d.id === db.id || undefined} onClick={() => pick(d)}>
        <GitBranch />
        <span>{d.name}</span>
        <small>{now?.says ? <Still {...now} /> : now?.failed ?? [from && `from ${from.name}`, d.parent_at && when(d.parent_at), awake(d) ? bytes(d.status.used_memory ?? 0) : "asleep"].filter(Boolean).join(", ")}</small>
        {d.id !== db.id && (
          <b>
            Open
            <ArrowRight />
          </b>
        )}
      </button>
      {can.manage && (
        <button
          className="rp-place"
          aria-label={"Delete " + d.name}
          title="Delete"
          disabled={!!now?.says}
          onClick={() => void remove(d)}
        >
          <Trash2 />
        </button>
      )}
    </div>
  );
}
