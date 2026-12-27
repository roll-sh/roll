import { useMemo } from "react";
import { ArrowRight, GitBranch, History } from "lucide-react";
import { formatBytes, type Branch } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import type { Mark } from "../chart";
import { useDeployMarks } from "../deploys";
import { Still } from "../doing";
import { Timeline, useMoment } from "../moment";
import { PlaceTools } from "../named";
import { useOpenCard } from "../open";
import { useNumbers } from "../numbers";
import { AskAdmins } from "../people";
import { Button, Heard, Say } from "../states";
import { UsedBy } from "../used-by";
import { momentAt } from "../trace";
import { BranchMenu } from "./branch-menu";
import { branchPath, keptOf, mainOf, notBack, untilOf, useDb } from "./data";
import { useKeep } from "./keep";
import { useReach } from "./read";
import "./backups.css";

/** What says best when it was used. */
const busiest = [
  ["queries", "Queries"],
  ["connections_max", "Direct connections"],
  ["cu", "Compute", true],
] as const;

/** A branch as it was: open a moment beside it as a branch, or bring the branch itself back to it. */
export function Backups() {
  const { branch } = useDb();
  const reach = useReach(30_000);
  const { keep, no } = useKeep();
  return (
    <div className="pg-place">
      <PlaceTools of={<BranchMenu />}>{keep}</PlaceTools>
      {no}
      <Heard of={reach} what="its history">
        {({ start, end }) => (start && end && end - start > 60 ? <Back key={branch.id} start={Math.ceil(start)} end={end} /> : <Say title="Nothing to go back to yet">{`${branch.name}'s first backup isn't there yet. From then on you can go back to any second.`}</Say>)}
      </Heard>
    </div>
  );
}

function Back({ start, end }: { start: number; end: number }) {
  const { card, can } = useOpenCard();
  const { db, branch, doing, restore, restored, setDraft } = useDb();
  const { go } = usePageAddress();
  const now = Math.floor(Date.now() / 1000);
  // While its compute sleeps nothing is written: as it was then is as it is now.
  const moment = useMoment({ start, end: Math.floor(branch.endpoint?.state === "suspended" ? now : Math.max(end, now - 60)) });
  const { at } = moment;
  const numbers = useNumbers(branchPath(card.ref, branch.id), moment.window);

  const deploys = useDeployMarks();
  const kept = keptOf(db, branch);
  const marks: Mark[] = useMemo(() => [...(deploys ?? []), ...kept.map((k) => ({ at: k.at, label: `${branch.name} was brought back` }))], [deploys, kept, branch.name]);
  const busy = doing[branch.id];
  const last = restored?.branch === branch.id ? restored : null;
  const stuck = !busy?.says && notBack(db, branch);
  return (
    <div className="pg-back">
      <Timeline of={moment} path={branchPath(card.ref, branch.id)} by={busiest} numbers={numbers.value} marks={marks} before={start - branch.created_at < 120 ? "Not made yet" : undefined} />
      <div className="pg-ways">
        <section>
          <h2>Open it beside {branch.name}</h2>
          <p>A branch with everything as it was then. {branch.name} stays as it is.</p>
          {can.change && (
            <Button
              data-main
              disabled={!!busy?.says || moment.off}
              onClick={() => {
                setDraft({ from: branch, at });
                go({ place: "branches" });
              }}
            >
              <GitBranch />
              Branch from then
            </Button>
          )}
        </section>
        <section>
          <h2>Bring {branch.name} back</h2>
          <p>
            Takes back everything written in the last <b ref={moment.gone} />, whoever wrote it. What {branch.name} holds now is kept as a branch.
          </p>
          {can.change && (
            <Button disabled={!!busy?.says || moment.off} onClick={() => void restore(branch, at)}>
              <History />
              {busy?.says ? <Still {...busy} /> : `Restore ${branch.name}`}
            </Button>
          )}
          {(stuck || busy?.failed) && (
            <p role="alert" className="pg-notdone">
              {stuck ? `${branch.name} didn't start with what it held then. Nothing is lost: what it held before is below. Restore it to another moment.` : busy?.failed}
            </p>
          )}
        </section>
        {!can.change && (
          <small>
            Only admins can do either. <AskAdmins />
          </small>
        )}
      </div>
      {(kept.length > 0 || last) && (
        <section className="pg-kept">
          <header>
            <h2>{last ? `${branch.name} is back at ${momentAt(last.at)}` : `What ${branch.name} held before`}</h2>
            {/* They go on with what's older now. */}
            {last && branch.id === mainOf(db)?.id && <UsedBy />}
          </header>
          {kept
            .sort((a, b) => b.at - a.at)
            .map((k) => (
              <Kept key={k.branch.id} branch={k.branch} at={k.at} fresh={k.branch.id === last?.kept} back={k.at >= start && !busy?.says ? () => void restore(branch, k.at) : undefined} />
            ))}
        </section>
      )}
    </div>
  );
}

function Kept({ branch, at, fresh, back }: { branch: Branch; at: number; fresh: boolean; /** Makes it what it was a branch of again, while its history goes back that far. */ back?: () => void }) {
  const { can } = useOpenCard();
  const { db, doing, remove } = useDb();
  const { go } = usePageAddress();
  const now = doing[branch.id];
  return (
    <div>
      <button className="pg-hold" data-fresh={fresh || undefined} onClick={() => go({ branch: branch.name, place: can.contents ? "tables" : null, at: null, to: null })}>
        <History />
        <span>As it was until {untilOf(at, db.branches)}</span>
        <small>{now?.says ? <Still {...now} /> : now?.failed ?? (branch.storage_bytes === null ? "" : formatBytes(branch.storage_bytes))}</small>
        <b>
          Open
          <ArrowRight />
        </b>
      </button>
      {can.change && (
        <>
          {back && (
            <button className="rp-place" disabled={!!now?.says} onClick={back}>
              Put it back
            </button>
          )}
          <button className="rp-place" disabled={!!now?.says} onClick={() => void remove(branch)}>
            Delete
          </button>
        </>
      )}
    </div>
  );
}
