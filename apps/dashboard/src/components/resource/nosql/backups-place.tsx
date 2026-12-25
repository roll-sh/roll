import { useMemo, useState } from "react";
import { ArrowRight, GitBranch, History } from "lucide-react";
import type { NosqlDb } from "@/lib/nosql-api";
import { Timeline, useMoment, type Span } from "../moment";
import { PlaceTools } from "../named";
import { usePageAddress } from "../address";
import type { Mark } from "../chart";
import { useDeployMarks } from "../deploys";
import { Still } from "../doing";
import { useOpenCard } from "../open";
import { useNumbers } from "../numbers";
import { AskAdmins } from "../people";
import { Button, Say } from "../states";
import { momentAt } from "../trace";
import { UsedBy } from "../used-by";
import { BranchMenu } from "./branch-menu";
import { calledIn, keptFrom, keptName, pathOf, untilOf, useNosql, why } from "./data";
import { Keep } from "./keep";
import { reach } from "./moment";
import "./tables.css";
import "./cql.css";
import "./backups.css";

const DAY = 86_400;
/** What says best when it was used. */
const busiest = [["writes", "Writes"], ["reads", "Reads"]] as const;
/** The branches that have what it held before it was taken back. */
const keptOf = (all: readonly NosqlDb[], d: NosqlDb) =>
  all.flatMap((k) => {
    const was = k.parent_id === d.id && keptFrom(k.name);
    return was && keptName(was.of, was.at) === keptName(d.name, was.at) ? [{ db: k, at: was.at }] : [];
  });

/** A branch as it was: opened beside it as another, or the branch itself taken back to it. */
export function Backups() {
  const { db, all, change } = useNosql();
  const { can } = useOpenCard();
  const [wrong, tell] = useState("");
  const { start, end } = reach(db);
  const name = calledIn(all, db);
  return (
    <div className="ns-place">
      <PlaceTools of={<BranchMenu />}>
        <Keep />
      </PlaceTools>
      {!db.history_retention ? (
        <Say
          title={`${name} keeps no history`}
          action={
            can.change && (
              <Button data-main onClick={() => void change(db, { history_retention: 7 * DAY }).catch((e) => tell(why(e)))}>
                Keep 7 days
              </Button>
            )
          }
        >
          {wrong || "Once it does, you can go back to any second from then on."}
        </Say>
      ) : end - start > 60 ? (
        <Back key={db.id} start={start} end={end} />
      ) : (
        <Say title="Nothing to go back to yet">{`${name} was just made. In a minute there's something to go back to.`}</Say>
      )}
    </div>
  );
}

function Back(span: Span) {
  const { can } = useOpenCard();
  const { db, all, root, doing, restore, restored, setDraft } = useNosql();
  const { go } = usePageAddress();
  const name = calledIn(all, db);
  const moment = useMoment(span);
  const { at } = moment;
  const numbers = useNumbers(pathOf(db.id), moment.window);

  const deploys = useDeployMarks();
  const kept = keptOf(all, db);
  const marks: Mark[] = useMemo(() => [...(deploys ?? []), ...kept.map((k) => ({ at: k.at, label: `${name} was taken back` }))], [deploys, kept, name]);

  const busy = doing[db.id];
  const last = restored?.id === db.id ? restored : null;
  return (
    <div className="ns-back">
      <Timeline of={moment} path={pathOf(db.id)} before={db.created_at > Date.now() / 1000 - db.history_retention ? "Not made yet" : "Not kept"} by={busiest} numbers={numbers.value} marks={marks} />
      <div className="ns-ways">
        <section>
          <h2>Open it beside {name}</h2>
          <p>A branch with everything as it was then. {name} stays as it is.</p>
          {can.change && (
            <Button
              data-main
              disabled={!!busy?.says || moment.off}
              onClick={() => {
                setDraft({ from: db, at });
                go({ place: "branches", at: null, to: null });
              }}
            >
              <GitBranch />
              Branch from then
            </Button>
          )}
        </section>
        <section>
          <h2>Take {name} back</h2>
          <p>
            Takes out everything written in the last <b ref={moment.gone} />, whoever wrote it. What {name} holds now is kept as a branch.
          </p>
          {can.manage ? (
            <Button disabled={!!busy?.says || moment.off} onClick={() => void restore(db, at)}>
              <History />
              {busy?.says ? <Still {...busy} /> : `Take ${name} back`}
            </Button>
          ) : (
            <small>
              Only admins can {can.change ? "do this" : "do either"}. <AskAdmins />
            </small>
          )}
          {busy?.failed && (
            <p role="alert" className="ns-notdone">
              {busy.failed}
            </p>
          )}
        </section>
      </div>
      {(kept.length > 0 || last) && (
        <section className="ns-held">
          <header>
            <h2>{last ? `${name} is back at ${momentAt(last.at)}` : `What ${name} held before`}</h2>
            {/* They go on with what's older now. */}
            {last && db.id === root.id && <UsedBy />}
          </header>
          {kept
            .sort((a, b) => b.at - a.at)
            .map((k) => (
              <Held key={k.db.id} db={k.db} at={k.at} fresh={k.db.name === last?.kept} />
            ))}
        </section>
      )}
    </div>
  );
}

function Held({ db, at, fresh }: { db: NosqlDb; at: number; fresh: boolean }) {
  const { can } = useOpenCard();
  const { all, doing, remove } = useNosql();
  const { go } = usePageAddress();
  const now = doing[db.id];
  return (
    <div>
      <button className="ns-hold" data-fresh={fresh || undefined} onClick={() => go({ branch: db.name, place: "tables", at: null, to: null })}>
        <History />
        <span>As it was until {untilOf(at, all)}</span>
        <small>{now?.says ? <Still {...now} /> : now?.failed}</small>
        <b>
          Open
          <ArrowRight />
        </b>
      </button>
      {can.manage && (
        <button className="rp-place" disabled={!!now?.says} onClick={() => void remove(db)}>
          Delete
        </button>
      )}
    </div>
  );
}
