import { useMemo, useState } from "react";
import { ArrowRight, GitBranch, History, Undo2 } from "lucide-react";
import type { SearchCluster } from "@/lib/search-api";
import { PlaceTools } from "../named";
import { usePageAddress } from "../address";
import { sizeOf, type Mark } from "../chart";
import { useDeployMarks } from "../deploys";
import { Still } from "../doing";
import { Timeline, useMoment, type Span } from "../moment";
import { none, useNumbers } from "../numbers";
import { AskAdmins } from "../people";
import { Button, Say } from "../states";
import { inWords, momentAt } from "../trace";
import { UsedBy } from "../used-by";
import { ends } from "./branches-place";
import { BranchMenu } from "./branch-menu";
import { Copies } from "./copies";
import { calledIn, isUndo, markOf, moment, pathOf, reachOf, untilOf, useMetrics, useSearch, why } from "./data";
import { Keep } from "./keep";
import "../nosql/tables.css";
import "../nosql/cql.css";
import "../nosql/backups.css";
import "./backups.css";

const BUSIEST = [
  ["writes", "Documents added"],
  ["searches", "Searches"],
] as const;

/** A branch as it was: opened beside it as another, or the branch itself taken back to it. Further back, its daily copies. */
export function Backups() {
  const { cluster: c, all, can, change } = useSearch();
  const [wrong, tell] = useState("");
  const span = reachOf(c);
  const name = calledIn(all, c);
  return (
    <div className="ns-place">
      <PlaceTools of={<BranchMenu />}>
        <Keep />
      </PlaceTools>
      <div className="ns-back">
        {!span ? (
          <Say
            title={`${name} keeps no history`}
            action={
              can.manage && (
                <Button data-main onClick={() => (tell(""), void change(c, { history_s: null }).catch((e) => tell(why(e))))}>
                  Keep it
                </Button>
              )
            }
          >
            {wrong || "Once it does, you can go back to any second from then on."}
          </Say>
        ) : span.end - span.start > 60 ? (
          <Back key={c.id} {...span} />
        ) : (
          <Say title="Nothing to go back to yet">{`${name} was just made. In a minute there's something to go back to.`}</Say>
        )}
        <Copies key={"copies " + c.id} />
        {c.kept_bytes > 0 && <p className="se-kept">{`What's kept to go back to takes ${sizeOf(c.kept_bytes).join(" ")}, charged like everything it stores.`}</p>}
      </div>
    </div>
  );
}

function Back(span: Span) {
  const { cluster: c, all, root, can, doing, back, went, setDraft } = useSearch();
  const { go } = usePageAddress();
  const name = calledIn(all, c);
  const when = useMoment(span);
  const { at, window } = when;
  const numbers = useNumbers(pathOf(c.id), window);
  // An older server has only the stretch up to now.
  const older = useMetrics(c, window.range, numbers.value === none && !window.to);
  const deploys = useDeployMarks();
  const held = all.filter((k) => k.parent_id === c.id && isUndo(k)).sort((a, b) => b.parent_at! - a.parent_at!);
  const marks: Mark[] = useMemo(() => [...(deploys ?? []), ...held.map((k) => ({ at: k.parent_at!, label: `${name} was taken back` }))], [deploys, held, name]);

  const busy = doing[c.id];
  const last = went?.id === c.id ? went : null;
  return (
    <>
      <Timeline of={when} path={pathOf(c.id)} before={c.created_at > Date.now() / 1000 - c.history_window_s ? "Not made yet" : "Not kept"} numbers={numbers.value === none ? (older.value ?? none) : numbers.value} by={BUSIEST} marks={marks} />
      <div className="ns-ways">
        <section>
          <h2>Open it beside {name}</h2>
          <p>A branch with every index as it was then. {name} stays as it is.</p>
          {can.change && (
            <Button
              data-main
              disabled={!!busy?.says || when.off}
              onClick={() => {
                setDraft({ from: c, at });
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
            Undoes every change of the last <b ref={when.gone} />, whoever made it. What {name} holds now is kept as a branch for {inWords(Math.max(c.history_window_s, 3600))}.
          </p>
          {can.manage ? (
            <Button disabled={(!!busy && !(busy.failed && busy.again)) || when.off} onClick={() => void back(c, at)}>
              <History />
              {busy?.says ? <Still {...busy} /> : `Take ${name} back`}
            </Button>
          ) : (
            <small>
              Only admins can {can.change ? "do this" : "do either"}. <AskAdmins environment={markOf(c)} />
            </small>
          )}
          {busy?.failed && (
            <p role="alert" className={busy.again ? "ns-notdone" : "se-waits"}>
              {busy.failed}
            </p>
          )}
        </section>
      </div>
      {(held.length > 0 || last) && (
        <section className="ns-held se-was">
          <header>
            <h2>{last ? (last.undone ? `${name} holds again what it held until ${moment(last.at)}` : `${name} is back at ${momentAt(last.at)}`) : `What ${name} held before`}</h2>
            {/* They go on with what's older now. */}
            {last && c.id === root.id && <UsedBy />}
          </header>
          {last && !last.kept && !last.undone && <p className="se-kept">No copy of what it held before could be kept, so this can&apos;t be undone here.</p>}
          {held.map((k) => (
            <Held key={k.id} cluster={k} fresh={k.id === last?.kept} />
          ))}
        </section>
      )}
    </>
  );
}

/** What it held before it was taken back. It's deleted by itself unless somebody keeps it. */
function Held({ cluster: k, fresh }: { cluster: SearchCluster; fresh: boolean }) {
  const { all, can, doing, putBack, change, parentOf } = useSearch();
  const { go } = usePageAddress();
  const [wrong, say] = useState("");
  const now = doing[k.id];
  const of = parentOf(k);
  return (
    <div>
      <button className="ns-hold" data-fresh={fresh || undefined} onClick={() => go({ branch: k.name, place: "indexes", at: null, to: null })}>
        <History />
        <span>As it was until {untilOf(k.parent_at!, all)}</span>
        <small>{wrong || (now?.says ? <Still {...now} /> : now?.failed ?? ends(k))}</small>
        <b>
          Open
          <ArrowRight />
        </b>
      </button>
      {can.manage && (
        <>
          {k.expires_at && (
            <button className="rp-place" onClick={() => (say(""), void change(k, { expires_at: null }).catch((e) => say(why(e))))}>
              Keep
            </button>
          )}
          <button className="rp-place" disabled={!of || !!doing[of.id]?.says} onClick={() => void putBack(k)}>
            <Undo2 />
            Put it back
          </button>
        </>
      )}
    </div>
  );
}
