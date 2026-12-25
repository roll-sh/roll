import { useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { saving, setKnown } from "@/lib/known";
import { api, type BranchHistory, type Project } from "@/lib/roll-api";
import { refusal } from "../doing";
import { useOpenCard } from "../open";
import { Pick, Refused, type Refusal, type useKept } from "../settings";
import { dateAt } from "../trace";
import { why } from "../why";
import { branchPath, pathOf, useDb } from "./data";
import { useReach } from "./read";
import { span } from "./words";

const DAY = 86_400;
const lengths = [1, 3, 7, 14, 30, 90];
/**
 * How long the history of every branch is kept, and what to say when a change of it was refused. Shorter says
 * first what's gone with it. In Settings `kept` says what's saved, and what it is stands beside it already.
 */
export function useKeep(kept?: ReturnType<typeof useKept>) {
  const { card, can } = useOpenCard();
  const { db, branch } = useDb();
  const { value: reach, again } = useReach();
  const [no, refuse] = useState<Refusal>();
  const now = db.history_retention_s;
  if (!now) return {};
  if (!can.change) return { keep: <span className="pg-does">{kept ? span(now) : `Goes back ${span(now)}`}</span> };
  const show = (n: number) => {
    setKnown<Project>(pathOf(card.ref), (p) => ({ ...p, history_retention_s: n }));
    setKnown<BranchHistory>(`${branchPath(card.ref, branch.id)}/history`, (h) => ({ ...h, retention_s: n }));
  };
  const save = async (s: number) => {
    const send = async () => {
      show(s);
      await saving(pathOf(card.ref), () => api.keepHistory(card.ref, s));
      void again();
    };
    const back = () => show(now);
    if (kept) return kept.save(send, { say: `Every branch goes back ${span(s)}`, back });
    refuse(undefined);
    await send().catch((e) => (back(), refuse(refusal(e, `Not saved. ${why(e)}`, () => void save(s)))));
  };
  const ask = async (s: number) => {
    const oldest = Date.now() / 1000 - s;
    if (s < now && !(reach?.start && reach.start >= oldest && db.branches.length === 1)) {
      const lost = reach?.start && reach.start < oldest ? ` For ${branch.name} that's ${dateAt(reach.start)} to ${dateAt(oldest)}.` : "";
      if (!(await confirmAction(`Go back only ${span(s)}? No branch can go back further than that any more.${lost} What's gone doesn't come back when it's longer again.`, { action: "Make it shorter", danger: true }))) return;
    }
    await save(s);
  };
  const all = [...new Set([...lengths.map((d) => d * DAY), now])].sort((a, b) => a - b);
  return {
    keep: (
      <>
        {!kept && <span className="pg-does" data-spare>Goes back</span>}
        <Pick plain={!kept} label="How far back it goes" value={now} options={all.map((s) => [s, span(s)] as const)} onChange={(s) => void ask(s)} />
      </>
    ),
    no: no && <Refused {...no} />,
  };
}
