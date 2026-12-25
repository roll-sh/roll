import { useState } from "react";
import { useKnown } from "@/lib/known";
import { showNotice } from "@/lib/notice";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { ago } from "../../resource/service/words";
import { endKeys, madeWhile, type Made, type MadeKey } from "./keys";
import { Unheard, useCards } from "./parts";
import { askPath, lent, type Ask } from "./role";
import { useOn } from "./runs";
import { whenOf } from "./when";

/** The keys somebody made while they had a role for a while, where it ends: they go on working, and each says what ends it. Nothing while there's none. */
export function KeysMade({ project, ask, who }: { project: WorkspaceProject; ask: Ask; /** Their name, or "You". */ who: string }) {
  const on = useOn(project);
  const has = lent(ask);
  const { value: made, again } = useKnown<Made>(`${askPath(ask.id)}?keys=${on.length}&${ask.ended_at ?? ""}`, { every: has ? 30_000 : undefined, read: () => madeWhile(ask, on) });
  const card = useCards(project);
  /** The one asked about, and whether it's being ended. */
  const [sure, setSure] = useState<string>();
  const [busy, setBusy] = useState(false);
  const [wrong, setWrong] = useState<string>();
  if (!made) return null;
  const end = async (k: MadeKey) => {
    setBusy(true);
    setWrong(undefined);
    const left = await endKeys([k]);
    if (left.length) setWrong(k.id);
    else {
      showNotice({ text: `${k.name} doesn't work any more` });
      await again();
    }
    setSure(undefined);
    setBusy(false);
  };
  const { keys, unnamed, unheard } = made;
  const undated = keys.length > 0 && keys.every((k) => k.made === undefined);
  return (
    <>
      {(keys.length > 0 || unnamed > 0) && (
        <section className="tw-then" aria-label="Keys made meanwhile">
          {keys.length > 0 && (
            <p>
              {who} made {keys.length === 1 ? "a key" : `${keys.length} keys`} {undated ? "here" : has ? "since then" : "in that time"}. {keys.length === 1 ? "It goes" : "They go"} on working {has ? "when the role ends." : `until ${keys.length === 1 ? "it's" : "they're"} ended.`}
            </p>
          )}
          <ul>
            {keys.map((k) => (
              <li key={k.id}>
                <span>
                  {k.name}
                  <small>
                    {sure === k.id ? "Whatever uses it stops working." : [card(k.card).name, k.kind, k.made ? `made ${whenOf(k.made)}` : "doesn't say when it was made", k.used === null ? "never used" : k.used && `used ${ago(k.used)}`].filter(Boolean).join(", ")}
                  </small>
                </span>
                {sure === k.id ? (
                  <>
                    <button type="button" className="tw-small" autoFocus disabled={busy} onClick={() => setSure(undefined)}>
                      Keep
                    </button>
                    <button type="button" className="tw-small tw-red" disabled={busy} onClick={() => void end(k)}>
                      {busy ? "Ending…" : "End it"}
                    </button>
                  </>
                ) : (
                  <button type="button" className="tw-small" disabled={busy} aria-label={`End ${k.name}`} onClick={() => (setSure(k.id), setWrong(undefined))}>
                    End
                  </button>
                )}
                {wrong === k.id && (
                  <p role="alert" className="tw-wrong">
                    Couldn&apos;t end {k.name}, so it goes on working. Try again.
                  </p>
                )}
              </li>
            ))}
          </ul>
          {unnamed > 0 && (
            <p>
              {unnamed === 1 ? "1 key doesn't say who made it, so it may be" : `${unnamed} keys don't say who made them, so they may be`} {who === "You" ? "yours" : "theirs"} too.
            </p>
          )}
        </section>
      )}
      <Unheard of={unheard.map((c) => card(c).name)} again={() => void again()} />
    </>
  );
}
