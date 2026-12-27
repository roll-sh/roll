import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { ChevronRight, GitBranch, History, Plus, RotateCcw, Search, Undo2 } from "lucide-react";
import { NAME_RE, type DeletedSearchCluster, type SearchCluster } from "@/lib/search-api";
import { usePageAddress } from "../address";
import { Beside } from "../beside";
import { sizeOf } from "../chart";
import { Again, Still } from "../doing";
import { Bar } from "../nosql/bar";
import { CopyButton } from "../copy";
import { GoneWith } from "../here";
import { inWords, theLast } from "../nosql/data";
import { into } from "../moment";
import { Moment } from "../nosql/moment";
import { Choice } from "../settings";
import { Button } from "../states";
import { dateAt, momentAt } from "../trace";
import { BranchMenu, Named } from "./branch-menu";
import { calledIn, inTree, isUndo, moment, reachOf, rightsOf, useMaker, useSearch, type Draft } from "./data";
import { useOpenCard } from "../open";
import "../nosql/tables.css";
import "../nosql/branches.css";
import "./branches.css";

const DRAWN = 300;
export const ends = (c: SearchCluster) => {
  const left = c.expires_at && c.expires_at - Date.now() / 1000;
  return left ? (left > 0 ? `Deleted in ${inWords(left, 1)}` : "About to be deleted") : "";
};

/** Every branch, from what and from when, and what can be done with the one that's open. */
export function Branches() {
  const { cluster: c, all, can, deleted, draft, setDraft } = useSearch();
  const { asked, go } = usePageAddress();
  const [term, find] = useState("");
  const rows = useMemo(() => inTree(all, term), [all, term]);
  const open = !draft && !!asked.item;
  return (
    <div className="ns-place">
      <Bar>
        {all.length > 8 ? (
          <label className="ns-findbranch">
            <Search />
            <input aria-label="Find a branch" placeholder="Find a branch" value={term} onChange={(e) => find(e.target.value)} onKeyDown={(e) => e.key === "Escape" && term && (e.preventDefault(), find(""))} />
          </label>
        ) : (
          <strong className="ns-one">Branches</strong>
        )}
        <div className="ns-end">
          {can.change && (
            <Button data-main disabled={!!draft} onClick={() => setDraft({ from: c })}>
              <Plus />
              New branch
            </Button>
          )}
        </div>
      </Bar>
      <div className="ns-split">
        <div className="ns-branches" data-narrow={open || !!draft || undefined}>
          {rows.slice(0, DRAWN).map(({ cluster: b, depth }) => (
            <Row
              key={b.id}
              cluster={b}
              depth={depth}
              open={open && b.id === c.id}
              onOpen={() => {
                setDraft(null);
                go({ branch: b.id === all[0].id ? null : b.name, item: open && b.id === c.id ? null : "open" }, open);
              }}
            />
          ))}
          {!rows.length && <p>No branch has that name</p>}
          {rows.length > DRAWN && <p>{`${rows.length - DRAWN} more. Type a part of a name to find them.`}</p>}
          {all.length === 1 && <p className="ns-why">A branch is this cluster once more, with its indexes as they are now or were at some minute. It&apos;s there at once, and what&apos;s written to it stays in it: for a preview, new fields you want to try, or a look at yesterday.</p>}
          {!term && can.change && deleted.length > 0 && (
            <section className="se-deleted" aria-label="Deleted">
              <h2>Deleted, and can still be brought back</h2>
              {deleted.map((d) => (
                <Deleted key={d.id} of={d} />
              ))}
            </section>
          )}
        </div>
        {draft ? <New key={draft.from.id + draft.at} draft={draft} /> : open && <One key={c.id} />}
      </div>
    </div>
  );
}

function Row({ cluster: c, depth, open, onOpen }: { cluster: SearchCluster; depth: number; open: boolean; onOpen: () => void }) {
  const { all, doing, fresh, parentOf } = useSearch();
  const by = useMaker()(c);
  const now = doing[c.id];
  const from = parentOf(c);
  const on = c.status.state === "loaded";
  const says = now?.says ? <Still {...now} /> : now?.failed ?? ends(c);
  return (
    <button aria-expanded={open} data-fresh={c.id === fresh?.id || undefined} style={{ paddingLeft: 12 + Math.min(depth, 6) * 20 }} onClick={onOpen}>
      <GitBranch />
      <span>
        <strong>
          <Named cluster={c} />
        </strong>
        {says && <small data-bad={!!now?.failed || undefined}>{says}</small>}
      </span>
      <small className="ns-from">{from ? `From ${calledIn(all, from)}, ${moment(c.parent_at ?? c.created_at)}${by && `, by ${by}`}` : c.parent_id ? `Made ${dateAt(c.created_at)}. What it was made from is deleted` : `Made ${dateAt(c.created_at)}`}</small>
      <small className="ns-state" data-on={on || undefined}>
        {c.spend_capped_at ? "Stopped" : on ? "Running" : "Asleep"}
      </small>
      <ChevronRight />
    </button>
  );
}

/** One that was deleted: back under its name, or under another when that isn't free any more. */
function Deleted({ of: d }: { of: DeletedSearchCluster }) {
  const { bringBack } = useSearch();
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const [name, call] = useState<string>();
  const taken = name !== undefined;
  const back = async () => {
    if (busy || (taken && !NAME_RE.test(name))) return;
    work(true);
    say("");
    const not = await bringBack(d.id, name);
    if (!not) return;
    work(false);
    const used = /is taken|isn't free/.test(not);
    if (used && !taken) call(`${d.name}-2`.slice(-63));
    say(!used ? not : taken ? `The name ${name} isn't free` : "");
  };
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        void back();
      }}
    >
      <span>
        {taken ? (
          <label>
            The name {d.name} isn&apos;t free any more. Bring it back as
            <input className="ls-text" autoFocus spellCheck={false} autoCapitalize="off" maxLength={63} value={name} onChange={(e) => call(e.target.value.toLowerCase().replace(/[^a-z0-9-]+/g, "-"))} />
          </label>
        ) : (
          <strong>{d.name}</strong>
        )}
        <small>{`Until ${moment(d.purge_at)}. ${sizeOf(d.stored_bytes).join(" ")}, charged until then`}</small>
        {wrong && (
          <small role="alert" data-bad="">
            {wrong}
          </small>
        )}
      </span>
      <Button type="submit" disabled={busy}>
        <RotateCcw />
        {busy ? "Bringing it back" : "Bring it back"}
      </Button>
    </form>
  );
}

/** The branch that's open: what it is, and what can be done with it. */
function One() {
  const { cluster: c, all, root, can, doing, fresh, forget, parentOf, wake, sleep, putBack, remove, setDraft, change } = useSearch();
  const { go } = usePageAddress();
  const [wrong, say] = useState("");
  const name = calledIn(all, c);
  const from = parentOf(c);
  const now = doing[c.id];
  const parentNow = from && doing[from.id];
  const by = useMaker()(c);
  const span = reachOf(c);
  const under = all.filter((b) => b.parent_id === c.id).length;
  const undo = c.id !== root.id && isUndo(c);
  const facts: (readonly [string, ReactNode])[] = [
    ["From", from ? calledIn(all, from) : c.parent_id ? "Deleted since" : ""],
    ["As it was", c.parent_at && c.created_at - c.parent_at > 60 && momentAt(c.parent_at)],
    ["Made", moment(c.created_at) + (by && ` by ${by}`)],
    [c.parent_id ? "Changed since" : "Stored", sizeOf(c.parent_id ? c.own_bytes : c.stored_bytes).join(" ")],
    ["Under it", under ? `${under} ${under === 1 ? "branch" : "branches"}` : ""],
    ["Deleted", c.expires_at && moment(c.expires_at)],
  ];
  return (
    <Beside title={<Named cluster={c} />} label={name} close={() => go({ item: null })}>
      {fresh?.id === c.id && fresh.password && (
        <div className="se-fresh">
          <GoneWith drop={() => forget(c.id)} />
          <p>{`${name} has a password of its own. Copy it now, roll can't show it again.`}</p>
          <CopyButton label="Copy password" secret={async () => fresh.password!} />
        </div>
      )}
      <div className="ns-doing">
        <Button onClick={() => go({ place: "indexes" })}>Open its indexes</Button>
        {!c.spend_capped_at &&
          (c.status.state === "asleep" ? (
            <Button disabled={!!now?.says} onClick={() => void wake(c)}>
              Wake
            </Button>
          ) : (
            can.change && (
              <Button disabled={!!now?.says} onClick={() => void sleep(c)}>
                Put to sleep
              </Button>
            )
          ))}
      </div>
      {now?.says && <p role="status"><Still {...now} /></p>}
      {now?.failed && (
        <p role="alert" data-bad={now.again && ""}>
          {now.failed} <Again of={now} />
        </p>
      )}
      <dl className="ns-facts">
        {facts.map(
          ([k, v]) =>
            v && (
              <div key={k}>
                <dt>{k}</dt>
                <dd>{v}</dd>
              </div>
            ),
        )}
      </dl>
      {c.expires_at && can.manage && (
        <Button disabled={!!now?.says} onClick={() => (say(""), void change(c, { expires_at: null }).catch((e: Error) => say(e.message)))}>
          Keep it
        </Button>
      )}
      {wrong && (
        <p role="alert" data-bad="">
          {wrong}
        </p>
      )}
      {undo && from && (
        <section>
          <h3>Put it back</h3>
          <p>
            It&apos;s what {calledIn(all, from)} held before it was taken back. {can.manage ? `Putting it back undoes that.` : "Admins can put it back."}
          </p>
          {can.manage && (
            <Button disabled={!!parentNow?.says} onClick={() => void putBack(c)}>
              <Undo2 />
              {parentNow?.says ? <Still {...parentNow} /> : `Put it back in ${calledIn(all, from)}`}
            </Button>
          )}
          {parentNow?.failed && (
            <p role="alert" data-bad="">
              {parentNow.failed}
            </p>
          )}
        </section>
      )}
      <section>
        <h3>Go back in time</h3>
        <p>{!span ? "It keeps no history." : span.end - span.start < 120 ? "It was just made, so there's nothing to go back to yet." : `To any second of the last ${theLast(span.end - span.start, 1)}, on a branch beside it or in place.`}</p>
        <Button onClick={() => go({ place: "backups" })}>
          <History />
          Backups
        </Button>
      </section>
      {(can.change || can.manage) && <section className="ns-last">
        {can.change && (
          <button className="rp-place" onClick={() => setDraft({ from: c })}>
            Branch from {undo ? "it" : name}
          </button>
        )}
        {c.id !== root.id && can.manage && (
          <button className="rp-place" data-bad="" disabled={!!now?.says} onClick={() => void remove(c)}>
            Delete
          </button>
        )}
      </section>}
    </Beside>
  );
}

/** Everything has an answer already but the name. */
function New({ draft }: { draft: Draft }) {
  const { all, create, setDraft } = useSearch();
  const may = useOpenCard().can;
  const { go } = usePageAddress();
  const [name, type] = useState("");
  const [from, choose] = useState(draft.from);
  const [then, set] = useState<"now" | "then">(draft.at ? "then" : "now");
  const span = reachOf(from);
  const history = span && span.end - span.start > 60 ? span : null;
  const [at, pick] = useState<number | null>(() => (history ? into(history, draft.at ?? Date.now() / 1000 - 900) : 0));
  const [making, make] = useState(false);
  const [wrong, say] = useState("");
  const field = useRef<HTMLInputElement>(null);
  useEffect(() => field.current?.focus(), []);
  const allowed = rightsOf(may, from).change;
  const noMoment = then === "then" && !!history && at === null;
  const submit = async () => {
    if (making || !allowed || noMoment) return;
    const not = all.some((c) => c.name === name) ? "There's a branch with that name." : !name ? "It needs a name." : !NAME_RE.test(name) ? "A name starts with a letter and doesn't end with a dash." : "";
    if (not) return field.current!.focus(), say(not);
    make(true);
    say("");
    const failed = await create(from, name, then === "then" && history ? at! : undefined);
    if (failed) return say(failed), make(false);
    go({ branch: name, item: "open" });
  };
  const parent = calledIn(all, from);
  return (
    <Beside title="New branch" close={() => setDraft(null)}>
      <div className="ns-new">
        <label>
          Name
          <input
            ref={field}
            className="ls-text"
            placeholder="try-new-fields"
            maxLength={63}
            spellCheck={false}
            autoCapitalize="off"
            value={name}
            aria-invalid={!!wrong}
            aria-describedby={wrong ? "se-new-wrong" : undefined}
            onKeyDown={(e) => {
              if (e.key === "Enter") void submit();
              else if (e.key === "Escape") setDraft(null);
              else return;
              e.preventDefault();
            }}
            onChange={(e) => (type(e.target.value.toLowerCase().replace(/[^a-z0-9-]+/g, "-")), say(""))}
          />
        </label>
        {wrong && (
          <p id="se-new-wrong" role="alert" data-bad="">
            {wrong}
          </p>
        )}
        <div>
          <span>From</span>
          <BranchMenu
            value={from}
            pick={(c) => {
              const next = reachOf(c);
              choose(c);
              if (next) pick((was) => into(next, was || Date.now() / 1000 - 900));
            }}
          />
        </div>
        <div>
          <span>As of</span>
          {history ? <Choice label="From when" value={then} onChange={set} options={[["now", "Now"], ["then", "Earlier"]]} /> : <em>{span ? "Now" : `Now. ${parent} keeps no history`}</em>}
        </div>
        {then === "then" && history && <Moment span={history} value={at} onChange={pick} label="As it was at" />}
        {allowed ? <p>{`It has the users and keys ${parent} has now. Alerts, schedules and what brings data in from elsewhere are off on it until you turn them on there.`}</p> : <p>{`${parent} is protected, so only admins can make a branch from it.`}</p>}
        <Button data-main disabled={making || !allowed || noMoment} onClick={() => void submit()}>
          {making ? "Making it" : "Make branch"}
        </Button>
      </div>
    </Beside>
  );
}
