import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { Check, ChevronRight, Copy, GitBranch, History, Plus, Search } from "lucide-react";
import { copyOrSay } from "@/lib/notice";
import { nosqlApi, validName, type NosqlDb, type NosqlDiff } from "@/lib/nosql-api";
import { diffKind } from "@/lib/nosql-cql";
import { usePageAddress } from "../address";
import { Beside } from "../beside";
import { sizeOf } from "../chart";
import { Again, Still } from "../doing";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { Choice, Pick } from "../settings";
import { Button } from "../states";
import { dateAt, momentAt } from "../trace";
import { Bar } from "./bar";
import { BranchMenu, Named } from "./branch-menu";
import { Reopen } from "./closed";
import { below, calledIn, inTree, inWords, resettable, theLast, useNosql, why, whyClosed, type Draft } from "./data";
import { Moment, reach, when, within } from "./moment";
import "./tables.css";
import "./branches.css";

const DRAWN = 300;
const tags = (d: NosqlDb) => {
  const left = d.expires_at && d.expires_at - Date.now() / 1000;
  return [d.read_only && "Read only", d.schema_only && "Made without rows", left && (left > 0 ? `Deleted in ${inWords(left, 1)}` : "About to be deleted")].filter(Boolean).join(" · ");
};

/** Every branch, from what and from when, and what can be done with the one that's open. */
export function Branches() {
  const { db, all, draft, setDraft } = useNosql();
  const { asked, go } = usePageAddress();
  const { can } = useOpenCard();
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
            <Button data-main disabled={!!draft || db.state === "closed"} title="New branch (B)" onClick={() => setDraft({ from: db })}>
              <Plus />
              New branch
            </Button>
          )}
        </div>
      </Bar>
      <div className="ns-split">
        <div className="ns-branches" data-narrow={open || !!draft || undefined}>
          {rows.slice(0, DRAWN).map(({ db: d, depth }) => (
            <Row
              key={d.id}
              db={d}
              depth={depth}
              open={open && d.id === db.id}
              onOpen={() => {
                setDraft(null);
                go({ branch: d.id === all[0].id ? null : d.name, item: open && d.id === db.id ? null : "open" }, open);
              }}
            />
          ))}
          {!rows.length && <p>No branch has that name</p>}
          {rows.length > DRAWN && <p>{`${rows.length - DRAWN} more. Type a part of a name to find them.`}</p>}
          {all.length === 1 && <p className="ns-why">A branch is this database once more, with its tables and rows as they are now or were at some minute. It's there at once, and what's written on it stays on it: for a preview, a migration you want to try, or a look at yesterday.</p>}
        </div>
        {draft ? <New key={draft.from.id + draft.at} draft={draft} /> : open && <One key={db.id} />}
      </div>
    </div>
  );
}

function Row({ db: d, depth, open, onOpen }: { db: NosqlDb; depth: number; open: boolean; onOpen: () => void }) {
  const { all, doing, fresh, parentOf } = useNosql();
  const now = doing[d.id];
  const from = parentOf(d);
  const says = now?.says ? <Still {...now} /> : now?.failed ?? (d.state === "closed" ? whyClosed(d) : tags(d));
  return (
    <button aria-expanded={open} data-fresh={d.id === fresh || undefined} style={{ paddingLeft: 12 + Math.min(depth, 6) * 20 }} onClick={onOpen}>
      <GitBranch />
      <span>
        <strong>
          <Named db={d} />
        </strong>
        {says && <small data-bad={!!now?.failed || (d.state === "closed" && !now?.says) || undefined}>{says}</small>}
      </span>
      <small className="ns-from">{from ? `From ${calledIn(all, from)}, ${when(d.parent_at ?? d.created_at)}` : d.parent_id ? `Made ${dateAt(d.created_at)}. What it was made from is deleted` : `Made ${dateAt(d.created_at)}`}</small>
      <small className="ns-state" data-on={d.state === "running" || undefined} data-bad={d.state === "closed" || undefined}>
        {{ running: "Running", idle: "Asleep", closed: "Closed" }[d.state]}
      </small>
      <ChevronRight />
    </button>
  );
}

/** The branch that's open: what it is, and what can be done with it. */
function One() {
  const { db: d, all, root, doing, parentOf, wake, sleep, remove, part, setDraft, change } = useNosql();
  const { can } = useOpenCard();
  const { go } = usePageAddress();
  const name = calledIn(all, d);
  const from = parentOf(d);
  const now = doing[d.id];
  const closed = d.state === "closed";
  const under = below(all, d).length;
  const age = Date.now() / 1000 - d.created_at;
  const facts: (readonly [string, ReactNode])[] = [
    ["From", from ? calledIn(all, from) : d.parent_id ? "Deleted since" : ""],
    ["As it was", d.parent_at && d.created_at - d.parent_at > 60 && momentAt(d.parent_at)],
    ["Made", when(d.created_at)],
    // While it runs, the last of it is in memory: nothing written out yet isn't nothing changed.
    [d.parent_id ? "Changed since" : "Stored", d.storage_bytes !== null && (d.storage_bytes > 0 || d.state === "idle") && sizeOf(d.storage_bytes).join(" ")],
    ["Rows", d.schema_only && "Made without them"],
    ["Writes", d.read_only && "Nobody, it's read only"],
    ["Password", from && (d.own_logins_at ? "Its own" : `Shared with ${calledIn(all, from)}`)],
    ["Under it", under ? `${under} ${under === 1 ? "branch" : "branches"}` : ""],
    ["Deleted", d.expires_at && when(d.expires_at)],
  ];
  return (
    <Beside title={<Named db={d} />} label={name} close={() => go({ item: null })}>
      {closed ? (
        <>
          <p data-bad="">{whyClosed(d)}</p>
          <Reopen db={d} />
        </>
      ) : (
        <>
          <div className="ns-doing">
            <Button onClick={() => go({ place: "tables" })}>Open its tables</Button>
            {d.state === "idle" ? (
              <Button disabled={!!now?.says} onClick={() => void wake(d)}>
                Wake
              </Button>
            ) : (
              can.change && (
                <Button disabled={!!now?.says} onClick={() => void sleep(d)}>
                  Put to sleep
                </Button>
              )
            )}
          </div>
          {now?.says && <p role="status"><Still {...now} /></p>}
          {now?.failed && (
            <p role="alert" data-bad="">
              {now.failed} <Again of={now} />
            </p>
          )}
        </>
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
      {d.expires_at && can.change && (
        <Button disabled={!!now?.says} onClick={() => void change(d, { expires_at: null }).catch(() => {})}>
          Keep it
        </Button>
      )}
      {!closed && from && d.own_logins_at === null && can.manage && can.contents && (
        <section>
          <h3>Password</h3>
          <p>
            Whoever can sign in to {calledIn(all, from)} can sign in to {name} the same way, and the other way round.
          </p>
          <Button disabled={!!now?.says} onClick={() => void part(d)}>
            Give it its own password
          </Button>
        </section>
      )}
      {/* Once it starts over, what was compared is of what it was. */}
      {!closed && from && <Differs key={d.id + d.parent_at} db={d} from={from} />}
      {!closed && (
        <section>
          <h3>Go back in time</h3>
          <p>{!d.history_retention ? "It keeps no history." : age < 120 ? "It was just made, so there's nothing to go back to yet." : `To any second of the last ${theLast(Math.min(d.history_retention, age), 1)}, on a branch beside it or in place.`}</p>
          <Button onClick={() => go({ place: "backups" })}>
            <History />
            Backups
          </Button>
        </section>
      )}
      {from && resettable(d) && <Reset db={d} from={from} />}
      {!closed && (can.change || can.manage) && <section className="ns-last">
        {can.change && (
          <button className="rp-place" onClick={() => setDraft({ from: d })}>
            Branch from {name}
          </button>
        )}
        {d.id !== root.id && can.manage && (
          <button className="rp-place" data-bad="" disabled={!!now?.says} onClick={() => void remove(d)}>
            Delete {d.name}
          </button>
        )}
      </section>}
    </Beside>
  );
}

const SIGNS = { create: ["+", "Adds"], drop: ["−", "Drops"], alter: ["~", "Changes"], other: ["·", ""] } as const;
/** What its tables have that the other's don't, as the CQL that would make them the same. Asked for on a press: it wakes both. */
function Differs({ db: d, from }: { db: NosqlDb; from: NosqlDb }) {
  const { all, write, again } = useNosql();
  const { can } = useOpenCard();
  const [found, set] = useState<NosqlDiff | string>();
  const [asking, ask] = useState(false);
  const [parent, name] = [calledIn(all, from), calledIn(all, d)];
  const asleep = [d, from].filter((b) => b.state === "idle").map((b) => calledIn(all, b));
  const compare = async () => {
    ask(true);
    try {
      set(await nosqlApi.diff(d.id));
      void again();
    } catch (e) {
      set(why(e));
    }
    ask(false);
  };
  const cql = typeof found === "object" ? found.statements.join("\n\n") : "";
  return (
    <section>
      <h3>What differs from {parent}</h3>
      {typeof found !== "object" ? (
        <p>Compares tables, columns and types, never rows.{asleep.length > 0 && ` It wakes ${asleep.join(" and ")}.`}</p>
      ) : cql ? (
        <>
          <p>Run on {parent}, this makes its tables like {name}&apos;s.</p>
          <ol className="ns-differs">
            {found.statements.map((s, i) => (
              <li key={i} data-kind={diffKind(s)}>
                <i title={SIGNS[diffKind(s)][1]}>{SIGNS[diffKind(s)][0]}</i>
                <pre>{s}</pre>
              </li>
            ))}
          </ol>
        </>
      ) : (
        <p>
          <Check /> Nothing. Its tables are made the same as {parent}&apos;s. Rows aren&apos;t compared.
        </p>
      )}
      {typeof found === "string" && (
        <p role="alert" data-bad="">
          {found}
        </p>
      )}
      <div className="ns-doing">
        <Button disabled={asking} onClick={() => void compare()}>
          {asking ? "Comparing" : found ? "Compare again" : "Compare"}
        </Button>
        {cql && (
          <Button onClick={() => void copyOrSay(cql)}>
            <Copy />
            Copy
          </Button>
        )}
        {cql && can.contents && can.change && (
          <Button title="It's only written there. You run it" onClick={() => write(cql, undefined, from)}>
            Write it on {parent}
          </Button>
        )}
      </div>
    </section>
  );
}

function Reset({ db: d, from }: { db: NosqlDb; from: NosqlDb }) {
  const { all, reset, doing } = useNosql();
  const { can } = useOpenCard();
  const [earlier, set] = useState<"now" | "then">("now");
  const [at, choose] = useState<number | null>(() => within(from, Date.now() / 1000 - 900));
  const parent = calledIn(all, from);
  const { start, end } = reach(from);
  return (
    <section>
      <h3>Start over from {parent}</h3>
      <p>
        Makes {d.name} what {parent} is. What was written on {d.name} is gone; its address and password stay.
      </p>
      {can.manage ? (
        <>
          {from.history_retention > 0 && end - start > 60 && <Choice label="From when" value={earlier} onChange={set} options={[["now", "As it is now"], ["then", "As it was"]]} />}
          {earlier === "then" && <Moment span={reach(from)} value={at} onChange={choose} label="As it was at" />}
          <Button disabled={!!doing[d.id]?.says || (earlier === "then" && at === null)} onClick={() => void reset(d, earlier === "then" ? at! : undefined)}>
            Reset {d.name}
          </Button>
        </>
      ) : (
        <p>
          Only admins can. <AskAdmins />
        </p>
      )}
    </section>
  );
}

const DAY = 86_400;
const GOES = [[0, "Never"], [DAY, "In a day"], [3 * DAY, "In 3 days"], [7 * DAY, "In 7 days"], [30 * DAY, "In 30 days"]] as const;
/** Everything has an answer already but the name. */
function New({ draft }: { draft: Draft }) {
  const { all, create, setDraft } = useNosql();
  const { go } = usePageAddress();
  const [name, type] = useState("");
  const [from, choose] = useState(draft.from);
  const [then, set] = useState<"now" | "then">(draft.at ? "then" : "now");
  const [at, pick] = useState<number | null>(() => within(draft.from, draft.at ?? Date.now() / 1000 - 900));
  const [rows, withRows] = useState<"all" | "none">("all");
  const [access, allow] = useState<"write" | "read">("write");
  const [goes, end] = useState<number>(0);
  const [own, part] = useState(false);
  const [making, make] = useState(false);
  const [wrong, say] = useState("");
  const field = useRef<HTMLInputElement>(null);
  useEffect(() => field.current?.focus(), []);
  const { start, end: latest } = reach(from);
  const history = from.history_retention > 0 && latest - start > 60;
  const taken = all.some((d) => d.name === name);
  const earlier = then === "then" && history;
  const parent = calledIn(all, from);
  // From before the one it's made from had its own, it gets its own whatever is asked for.
  const before = earlier && at !== null && !!from.own_logins_at && at <= from.own_logins_at;
  const offered = from.own_logins_at !== undefined;
  const parted = before || (own && offered);
  const submit = async () => {
    if (making || (earlier && at === null)) return;
    if (!validName(name) || taken) return field.current!.focus(), say(taken ? "There's a branch with that name." : "It needs a name.");
    make(true);
    say("");
    const not = await create(from, {
      name,
      ...(earlier && { at: at! }),
      ...(rows === "none" && { schema_only: true }),
      ...(access === "read" && { read_only: true }),
      ...(goes && { expires_at: Math.floor(Date.now() / 1000 + goes) }),
      ...(parted && { own_logins: true }),
    });
    if (not) return say(not), make(false);
    go({ branch: name, item: "open" });
  };
  return (
    <Beside title="New branch" close={() => setDraft(null)}>
      <div className="ns-new">
        <label>
          Name
          <input
            ref={field}
            className="ls-text"
            placeholder="try-new-prices"
            maxLength={40}
            spellCheck={false}
            autoCapitalize="off"
            value={name}
            aria-invalid={!!wrong}
            aria-describedby={wrong ? "ns-new-wrong" : undefined}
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
          <p id="ns-new-wrong" role="alert" data-bad="">
            {wrong}
          </p>
        )}
        <div>
          <span>From</span>
          <BranchMenu value={from} pick={(d) => (choose(d), pick((was) => within(d, was ?? Date.now() / 1000 - 900)))} />
        </div>
        <div>
          <span>As of</span>
          {history ? <Choice label="From when" value={then} onChange={set} options={[["now", "Now"], ["then", "Earlier"]]} /> : <em>{from.history_retention ? "Now" : `Now. ${calledIn(all, from)} keeps no history`}</em>}
        </div>
        {earlier && <Moment span={reach(from)} value={at} onChange={pick} label="As it was at" />}
        <div>
          <span>With</span>
          <Choice label="What's in it" value={rows} onChange={withRows} options={[["all", "Everything"], ["none", "Tables only"]]} />
        </div>
        <div>
          <span>For</span>
          <Choice label="Who can write" value={access} onChange={allow} options={[["write", "Reading and writing"], ["read", "Reading"]]} />
        </div>
        <div>
          <span>Deleted</span>
          <Pick label="When it's deleted" value={goes} onChange={end} options={GOES} />
        </div>
        <div>
          <span>Password</span>
          {offered && !before ? <Button onClick={() => part(!own)}>{own ? `Share ${parent}'s instead` : "Give it its own password"}</Button> : <em>{before ? "Its own" : `The same as ${parent}`}</em>}
        </div>
        <p role="status">{parted ? `It gets its own password. Other users of ${parent} can't sign in to it until somebody gives them a password there.` : `It opens with ${parent}'s password. Whoever gets it for this branch can open ${parent} too.${earlier ? " Passwords of roles you made are what they were at that time." : ""}`}</p>
        {Object.keys(from.masking).length > 0 && <p>Columns that are hidden in {calledIn(all, from)} are hidden in it too.</p>}
        <Button data-main disabled={making || (earlier && at === null)} onClick={() => void submit()}>
          {making ? "Making it" : "Make branch"}
        </Button>
      </div>
    </Beside>
  );
}
