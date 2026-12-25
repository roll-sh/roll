import { useState } from "react";
import { Portrait } from "@/components/repo/avatar";
import { searchApi } from "@/lib/search-api";
import { auditActors, type AuditEntry, type AuditPage } from "@/lib/search-audit";
import { Line, Lines, Pick, Setting } from "../settings";
import { moment, usePeople, useSearch } from "./data";
import { GROUP_NAME, GROUPS, logged, type Group } from "./logged";
import { useOnce } from "./once";
import { useWait } from "./settings-parts";

const FEW = 8;
const MORE = 50;
/** What was done to it and what was refused. It's in storage, so reading it wakes nothing. A request's path can hold what somebody searched for: it stays in here. */
export function Log() {
  const { cluster: c, can } = useSearch();
  const [group, show] = useState<Group>("all");
  const [actor, by] = useState("");
  const [known, meet] = useState<ReadonlyMap<string, string>>(new Map());
  const read = async (size: number, to?: number) => {
    const page = await searchApi.audit(c.id, { event: GROUPS[c.flavor][group], actor, size, to });
    // A filter narrows what's shown, never its own choices.
    meet((was) => new Map([...was, ...auditActors(page.entries).map((a) => [a.id, a.label] as const)]));
    return page;
  };
  const of = `${c.id} ${group} ${actor}`;
  const [page, , waiting] = useOnce<AuditPage>(of, () => read(FEW));
  const [older, keep] = useState<{ of: string; entries: AuditEntry[]; more: boolean }>();
  const { busy, run, no } = useWait();
  const people = usePeople();
  const more = older?.of === of ? older : undefined;
  const entries = page && [...page.entries, ...(more?.entries ?? [])];
  const name = (id: string, label: string) => people(id) || (label === "roll (its own work)" ? "roll" : label === "operator" ? "The operator" : label);
  return (
    <Setting
      name="What happened to it"
      hint={`What people changed, and who was turned away. Kept ${page?.retention_days ?? 7} days, without passwords, keys or what was sent.`}
      control={
        <>
          <Pick label="What" value={group} options={GROUP_NAME} onChange={show} />
          {known.size > 1 && <Pick label="Who" value={actor} options={[["", "Anyone"], ...[...known].map(([id, label]) => [id, name(id, label)] as const)]} onChange={by} />}
        </>
      }
    >
      {entries ? (
        <Lines>
          {entries.map((e, i) => {
            const l = logged(e, can.contents);
            const who = l.actor ? name(l.actor, l.who) : l.who;
            return (
              <Line key={`${e.at_ms} ${i}`}>
                <Portrait name={who} size={22} />
                <b>{who}</b>
                <span data-wide title={l.words ?? l.what}>
                  {l.words ? `${l.did}: ${l.words}` : l.did} {l.what && <code>{l.what}</code>}
                </span>
                {l.end && <em className="se-ended">{l.end}</em>}
                <span className="ls-gap" />
                <span className="ls-less se-num">{l.from}</span>
                <span className="se-num">{moment(l.at)}</span>
              </Line>
            );
          })}
          {!entries.length && (
            <Line>
              <span>{group === "all" && !actor ? "Nothing yet" : "Nothing like that"}</span>
            </Line>
          )}
          {(more ?? page!).more && (
            <button
              type="button"
              className="ls-add"
              disabled={!!busy}
              onClick={() =>
                void run("older", async () => {
                  const next = await read(MORE, entries.at(-1)!.at_ms);
                  keep({ of, entries: [...(more?.entries ?? []), ...next.entries], more: next.more });
                })
              }
            >
              {busy ? "Reading…" : "Show older"}
            </button>
          )}
        </Lines>
      ) : (
        waiting
      )}
      {no}
    </Setting>
  );
}
