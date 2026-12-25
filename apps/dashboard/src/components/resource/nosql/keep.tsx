import { useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { RETENTION_OPTIONS } from "@/lib/nosql-api";
import { useOpenCard } from "../open";
import { Pick } from "../settings";
import { calledIn, earliest, inWords, useNosql, why } from "./data";
import { when } from "./moment";

/** How long a branch's history is kept. Shorter says first what's gone with it. */
export function Keep({ named }: { /** What it is stands beside it already. */ named?: boolean }) {
  const { can } = useOpenCard();
  const { db, all, change } = useNosql();
  const [said, say] = useState("");
  const kept = db.history_retention;
  const words = (s: number) => (s ? inWords(s) : named ? "Off" : "not at all");
  if (!can.change) return <span className="ns-goes">{named ? words(kept) : `Goes back ${words(kept)}`}</span>;
  const lengths = [...new Set([...RETENTION_OPTIONS.map((o) => o.value), kept])].sort((a, b) => a - b);
  const keep = async (s: number) => {
    say("");
    const name = calledIn(all, db);
    const oldest = Date.now() / 1000 - s;
    if (s < kept && earliest(db) < oldest) {
      const lost = `What ${name} was from ${when(earliest(db))} to ${s ? when(oldest) : "now"} can't be gone back to any more, also when it's longer again.`;
      if (!(await confirmAction(`${s ? `Go back only ${inWords(s)}` : `Keep no history of ${name}`}? ${lost}`, { action: s ? "Make it shorter" : "Turn it off", danger: true }))) return;
    }
    try {
      await change(db, { history_retention: s });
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
      <Pick plain={!named} label="How far back it goes" value={kept} options={lengths.map((s) => [s, words(s)] as const)} onChange={(s) => void keep(s)} />
    </>
  );
}
