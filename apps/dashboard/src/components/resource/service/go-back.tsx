import { useEffect, useRef, useState, type ReactNode } from "react";
import { ChevronRight, RotateCcw } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { appsApi, type DataRollbackPlan } from "@/lib/apps-api";
import { useWorkspace } from "@/lib/workspace-store";
import { Button } from "../states";
import { CodeChanges } from "./code-changes";
import type { Deploy } from "./data";
import type { Hand } from "./desk";
import { listed, livesOf, sizeSaid, sizesOf, titleOf, under } from "./model";
import { At, By } from "./parts";
import { ago, envName, lived, sentence, sha, stamp } from "./words";

/** Asks once before an older deployment answers again, and says what goes back with it. */
export function GoBack({ desk, to, among, children, main, undo }: { desk: Hand; to: Deploy; /** All that are known, when that's more than the newest. */ among?: readonly Deploy[]; children?: ReactNode; main?: boolean; /** Forward again, to what somebody just went back from. */ undo?: boolean }) {
  const { app, act, who, rights } = desk;
  const [open, setOpen] = useState(false);
  const [keep, setKeep] = useState(false);
  const [plan, setPlan] = useState<DataRollbackPlan>();
  const [data, setData] = useState(false);
  const [code, show] = useState(false);
  /** Opened with Enter, it isn't answered by the same key. */
  const question = useRef<HTMLDivElement>(null);
  const id = undo ? "undo" : "back:" + to.id;
  const all = among ?? app.deploys.value ?? [];
  const { title } = titleOf(to, all);
  const life = livesOf(all).get(to.id);
  const live = all.find((d) => d.id === app.env.value?.active?.id);
  const sizes = live && !undo ? sizesOf(to, live, app.events.value ?? [], app.name, app.env.value?.run) : [];
  // A newer one on its way: this ends it in line, or follows it. Where deploys wait for somebody, it waits beside both.
  const waits = app.env.value?.approvals || app.env.value?.held || app.env.value?.frozen;
  const before = waits ? undefined : all.find((d) => under(d) && d.id !== to.id);
  // The databases are an admin's to take back. Where nothing can go back, nothing is offered.
  const stores = rights.manage && !undo && app.service.value?.links?.some((l) => l.kind === "postgres" || l.kind === "redis");
  // A key can be typed into a function's files.
  const source = app.service.value?.source;
  const seesCode = rights.values && source?.kind === "upload" && !!source.function && !!app.env.value?.active;
  useEffect(() => {
    if (!open || !stores) return;
    let gone = false;
    setData(false);
    appsApi.rollbackPlan(app.id, app.name, to.id).then(
      (p) => !gone && setPlan(p),
      () => {},
    );
    return () => void (gone = true);
  }, [open, stores, app.id, app.name, to.id]);
  return (
    <Popover open={open} onOpenChange={(to) => (setOpen(to), show(false))}>
      <PopoverTrigger render={<Button data-main={main ? "" : undefined} disabled={!!app.acting} />}>
        <RotateCcw />
        {app.acting === id ? "One moment…" : (children ?? "Roll back")}
      </PopoverTrigger>
      <PopoverPopup align="end" sideOffset={7} className={code ? "ap-ask fn-wide" : "ap-ask"} collisionAvoidance={code ? { side: "shift", align: "shift" } : undefined} ref={question} initialFocus={question}>
        <span>{undo ? "Goes live again" : "Goes live again, in " + envName(app.name)}</span>
        <strong>{title}</strong>
        <div className="ap-line">
          <By who={who(to.person ?? to.actor)} />
          {sha(to.revision) && <code>{sha(to.revision)}</code>}
          <At ms={to.created_at}>{ago(to.created_at)}</At>
        </div>
        {life && <p>{lived(life)}</p>}
        <p>
          No build, so it takes seconds. {keep ? "Its settings go back to what they were then, and it runs with today's variables." : "Its settings and variables go back to what they were then."}
        </p>
        {before && <p>{`"${titleOf(before, all).title}" ${before.status === "queued" ? "waits in line. It won't go live." : "is on its way. It goes live first, then this one takes its place."}`}</p>}
        {sizes.length > 0 && <p>{sentence(listed(sizes.map(({ field, was, is }) => `${field === "memory_mb" ? "memory" : field === "cpu" ? "CPU" : "the most that run at once"} from ${sizeSaid(field, is)} to ${sizeSaid(field, was)}`)))}.</p>}
        {seesCode && (
          <button type="button" className="fn-more" aria-expanded={code} onClick={() => show(!code)}>
            <ChevronRight />
            What changes in the code
          </button>
        )}
        {code && <CodeChanges desk={desk} to={to} among={all} />}
        <label className="ap-check">
          <input type="checkbox" checked={keep} onChange={(e) => setKeep(e.target.checked)} />
          Keep today's variables
        </label>
        {!!plan?.databases.length && (
          <>
            <label className="ap-check" data-off={!plan.ready || undefined}>
              <input type="checkbox" checked={data} disabled={!plan.ready} onChange={(e) => setData(e.target.checked)} />
              The data too
            </label>
            {(data || !plan.ready) && <Data plan={plan} />}
          </>
        )}
        <Button
          data-main=""
          onClick={() => {
            setOpen(false);
            void (data ? act.backWithData(to, keep) : act.back(id, to, keep));
          }}
        >
          {undo ? "Undo" : data ? "Roll back with the data" : "Roll back"}
        </Button>
      </PopoverPopup>
    </Popover>
  );
}

function Data({ plan }: { plan: DataRollbackPlan }) {
  const { inventory } = useWorkspace();
  const name = (d: { kind: string; ref: string }) => inventory.get(`${d.kind}:${d.ref}`)?.name ?? d.ref;
  if (!plan.ready) {
    const no = plan.databases.find((d) => d.unrewindable || !d.allowed);
    return <p>{no ? `${name(no)} can't go back: ${no.unrewindable ?? "you may not change it"}.` : "They can't go back that far."}</p>;
  }
  const since = Math.min(...plan.databases.map((d) => d.at)) * 1000;
  return (
    <ul className="ap-back">
      {plan.databases.map((d) => (
        <li key={d.kind + d.ref}>
          <b>{name(d)}</b> goes back to {stamp(d.at * 1000)}. What it holds now is kept as {d.kind === "postgres" ? "a branch" : "an archive"} of it.
        </li>
      ))}
      <li data-loses>What people did since {stamp(since)}, as orders or sign-ups, is gone from the app until you put it back. Nobody gets an answer until it's done.</li>
    </ul>
  );
}
