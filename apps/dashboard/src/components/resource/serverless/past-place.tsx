import { ArrowRight, GitBranch, History, Trash2 } from "lucide-react";
import { noticeFailed } from "@/lib/notice";
import type { ServerlessDb } from "@/lib/serverless-api";
import { openHref, usePageAddress } from "../address";
import { useDeployMarks } from "../deploys";
import { Still } from "../doing";
import { Timeline, useMoment } from "../moment";
import { PlaceTools } from "../named";
import { none } from "../numbers";
import { AskAdmins } from "../people";
import { Button, Say } from "../states";
import { clockAt, dateAt, momentAt } from "../trace";
import { BranchMenu, Naming } from "./branch-menu";
import { markOf, usePage } from "./data";
import { days } from "./sql";
import "../postgres/backups.css";

const when = (s: number) => `${dateAt(s)}, ${clockAt(s)}`;

const full = "this account's databases store all that its plan gives with their history.";

/** The database as it was: opened as a branch beside it, or brought back to it. And its branches. */
export function Past() {
  const { db, draft, setDraft, all, can } = usePage();
  const { go } = usePageAddress();
  const now = Date.now() / 1000;
  const reads = db.restorable_from_ms === undefined;
  // What it still goes back to in a minute: somebody has to read the question first.
  const start = Math.ceil(Math.max(db.created_ms / 1000, (db.restorable_from_ms ?? 0) / 1000, now + 60 - (db.history_ms ?? db.history_days * 86_400_000) / 1000));
  return (
    <div className="rd-place">
      <PlaceTools of={<BranchMenu />}>
        <button className="rp-place" onClick={() => go({ place: "settings", item: "history" })}>
          {!db.history_days ? "No history kept" : db.history_ms == null ? `Goes back ${days(db.history_days)}` : db.history_ms ? `Goes back to ${when(start)}` : "No history for now"}
        </button>
      </PlaceTools>
      <div className="rd-past pg-back">
        {db.shorter && (
          <p className="rd-quiet sv-shorter">{`From ${when(db.shorter.from_ms / 1000)} it goes back only ${days(db.shorter.history_ms / 86_400_000)}: ${full} Make room or change the plan before then, and nothing is lost.`}</p>
        )}
        {!!db.history_ms && <p className="rd-quiet sv-shorter">{`Less than the ${days(db.history_days)} it is set to: ${full} It goes back further again when there is room.`}</p>}
        {!db.history_days ? (
          <Say title="Its history isn't kept">{`${db.name} can't go back to an earlier moment. Settings has how long its history is kept.`}</Say>
        ) : db.history_ms === 0 ? (
          <Say title="Its history isn't kept just now">{`${full[0].toUpperCase()}${full.slice(1)} New history is kept again when there is room.`}</Say>
        ) : reads ? null : db.restorable_from_ms === null ? (
          <Say title="Its history can't be read just now">This page tries again by itself.</Say>
        ) : now - start < 60 ? (
          <Say title="Nothing to go back to yet">{`${db.name} was made a moment ago. From now on you can go back to any second.`}</Say>
        ) : (
          <Back key={db.id} start={start} />
        )}
        {draft && !draft.at && (
          <section className="rd-making">
            <h2>New branch</h2>
            <Naming says={`Everything ${db.name} holds now. What's written to one isn't seen in the other.`} done={() => setDraft(null)} />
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
          {all.length > 1 ? all.slice(1).map((d) => <Branch key={d.id} of={d} />) : <p className="rd-quiet">A branch is a copy with everything in it, made in a moment. It costs only what&apos;s written to it.</p>}
        </section>
      </div>
    </div>
  );
}

function Back({ start }: { start: number }) {
  const { product, db, can, doing, restore, restored, draft, setDraft } = usePage();
  const { leave } = usePageAddress();
  const moment = useMoment({ start, end: Math.floor(Date.now() / 1000) });
  const { at } = moment;
  const deploys = useDeployMarks();
  const busy = doing[db.id];
  const last = restored?.id === db.id ? restored : null;
  return (
    <>
      <Timeline of={moment} numbers={none} by={[]} marks={deploys ?? []} />
      {draft?.at ? (
        <section className="rd-making">
          <h2>New branch</h2>
          <Naming says={`What ${db.name} held at ${momentAt(draft.at)}.`} done={() => setDraft(null)} />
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
              Takes back everything written in the last <b ref={moment.gone} />, whoever wrote it. What it holds now can still be brought back for some days.
            </p>
            {can.manage ? (
              <Button disabled={!!busy?.says || moment.off} onClick={() => void restore(at)}>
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
      {last && (
        <section className="pg-kept">
          <header>
            <h2>{`${db.name} is back at ${momentAt(last.at)}`}</h2>
          </header>
          <div>
            <button
              className="pg-hold"
              onClick={() =>
                void product.api.undelete(last.before).then(
                  () => leave(openHref(`${product.kind}:${last.before}`)),
                  (e) => noticeFailed(`Couldn't bring ${db.name}-before-restore back`, e),
                )
              }
            >
              <History />
              <span>What it held before that</span>
              <small>{`${db.name}-before-restore, deleted for now`}</small>
              <b>
                Bring it back beside {db.name}
                <ArrowRight />
              </b>
            </button>
          </div>
        </section>
      )}
    </>
  );
}

function Branch({ of: d }: { of: ServerlessDb }) {
  const { pick, db, all, can, doing, remove } = usePage();
  const now = doing[d.id];
  const from = all.find((p) => p.id === d.parent_id);
  return (
    <div>
      <button className="pg-hold" aria-current={d.id === db.id || undefined} onClick={() => pick(d)}>
        <GitBranch />
        <span>{d.name}</span>
        <small>{now?.says ? <Still {...now} /> : now?.failed ?? [from && `from ${from.name}`, d.parent_at_ms && when(d.parent_at_ms / 1000)].filter(Boolean).join(", ")}</small>
        {d.id !== db.id && (
          <b>
            Open
            <ArrowRight />
          </b>
        )}
      </button>
      {can.manage && (
        <button className="rp-place" aria-label={"Delete " + d.name} title="Delete" disabled={!!now?.says} onClick={() => void remove(d)}>
          <Trash2 />
        </button>
      )}
    </div>
  );
}
