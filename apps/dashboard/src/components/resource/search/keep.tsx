import { useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { historyChoices } from "@/lib/search-history";
import { inWords } from "../nosql/data";
import { Pick } from "../settings";
import { calledIn, moment, reachOf, useInfo, useSearch, why } from "./data";

/** As roll sets it for everybody. */
const USUAL = -1;
/** How long a branch's history is kept. Shorter says first what's gone with it. */
export function Keep({ named }: { /** What it is stands beside it already. */ named?: boolean }) {
  const { cluster: c, all, can, change } = useSearch();
  const info = useInfo();
  const [said, say] = useState("");
  const words = (s: number) => (s ? inWords(s) : named ? "Off" : "not at all");
  if (!can.manage || !info) return <span className="ns-goes">{named ? words(c.history_window_s) : `Goes back ${words(c.history_window_s)}`}</span>;
  const usual = info.history_retention_s;
  const lengths = historyChoices(info.history_max_s, c.history_s).filter((s) => s !== usual || c.history_s === usual);
  const options = [[USUAL, `${words(usual)}, as usual`] as const, ...lengths.map((s) => [s, words(s)] as const)].sort(([a], [b]) => (a === USUAL ? usual : a) - (b === USUAL ? usual : b));
  const keep = async (picked: number) => {
    say("");
    const s = picked === USUAL ? usual : picked;
    const name = calledIn(all, c);
    const from = reachOf(c)?.start;
    const oldest = Date.now() / 1000 - s;
    if (from && s < c.history_window_s && from < oldest) {
      const lost = `What ${name} was from ${moment(from)} to ${s ? moment(oldest) : "now"} can't be gone back to any more, also when it's longer again.`;
      if (!(await confirmAction(`${s ? `Go back only ${inWords(s)}` : `Keep no history of ${name}`}? ${lost}`, { action: s ? "Make it shorter" : "Turn it off", danger: true }))) return;
    }
    try {
      await change(c, { history_s: picked === USUAL ? null : picked });
    } catch (e) {
      say(why(e));
    }
  };
  return (
    <>
      {said && (
        <span className="ns-goes" role="alert">
          {said}
        </span>
      )}
      {!named && <span className="ns-goes">Goes back</span>}
      <Pick plain={!named} label="How far back it goes" value={c.history_s ?? USUAL} options={options} onChange={(s) => void keep(s)} />
    </>
  );
}
