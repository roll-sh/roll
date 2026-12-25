import { usePageAddress } from "../address";
import type { Project } from "./data";
import { Raw } from "./raw";
import { cutFrom, type Stopped } from "./stopped";
import { many, upper, when } from "./words";

/** Why it was stopped, and what to do before it goes on: whoever had it still knows those values. */
export function WhyOff({ of, why, at, again }: { of: Project; why: Stopped; at: number; /** What goes on, in a sentence: "let it in again". */ again: string }) {
  const { go } = usePageAddress();
  if (why.is === "restored") return <p className="sk-stopped">{`Off since ${when(at)}, when a backup was brought back. ${upper(again)} if it should still get values.`}</p>;
  if (why.is !== "cut")
    return (
      <div className="sk-stopped">
        <p>Stopped {when(at)}.</p>
        {why.is === "other" && <Raw text={why.why} />}
      </div>
    );
  const { from, all, same, day } = cutFrom(why, at, of);
  if (of.half)
    return (
      <p className="sk-stopped">
        Cut off from {from}, {day}: {why.why}. What's there may still be the same, so whoever had it can use it. Change it first, then {again}.
      </p>
    );
  const one = why.key ? all[0] : undefined;
  const it = one || same.length === 1 ? "it" : "them";
  const those = one ? one.key : same.length === all.length ? `All ${many(all.length, "value")} there` : `${same.length} of ${many(all.length, "value")} there`;
  return (
    <div className="sk-stopped">
      <p>
        Cut off from {from}, {day}: {why.why}.
      </p>
      <p>
        {!all.length ? `It isn't set there any more. You can ${again}.` : !same.length ? `${one ? `${one.key} was` : "Everything there was"} changed since. You can ${again}.` : `${those} ${it === "it" ? "is" : "are"} still the same, so whoever had ${it} can use ${it}. Change ${it} first, then ${again}.`}
        {same.length > 0 && (
          <>
            {" "}
            <button className="sk-link" onClick={() => go(one ? { place: null, item: one.id, env: why.env } : { place: null, item: null })}>
              {one ? `Open ${one.key}` : "Show them"}
            </button>
          </>
        )}
      </p>
    </div>
  );
}
