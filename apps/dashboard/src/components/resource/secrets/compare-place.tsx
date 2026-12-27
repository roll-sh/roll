import { useDeferredValue, useId, useMemo, useState } from "react";
import { ArrowRight, ArrowRightLeft, ChevronRight, X } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { openEnvironment } from "@/components/workspace/environment-open";
import { diffLines, splitRows } from "@/lib/diff";
import { useKnown } from "@/lib/known";
import { noticeFailed } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { SecretsError, type Cell, type Environment, type PromotePlan, type PromoteRow } from "@/lib/secrets-api";
import { usePageAddress } from "../address";
import { AskAdmins } from "../people";
import { Pick as Choose } from "../settings";
import { Fact, Fold, Unread, useCovered } from "../values";
import { useCame, type Came } from "./came";
import { across, onlyAbout, onPurpose, parts, starts, two, type Pair } from "./compare";
import { fillsFrom, folderOf, idOf, pathOf, useApi, useDetails, useFolders, type Project } from "./data";
import { Empty } from "./empty";
import { Firsts } from "./line";
import type { Room } from "./several";
import { Find } from "./syncs-place";
import { Why } from "./takes";
import { readers, useHasApps, useServices } from "./used";
import { useWho } from "./who";
import { first, listed, many, when } from "./words";
import { useWrite } from "./write";

/** Two environments beside each other: what one lacks, what isn't the same, and what goes from one to the other. */
export function Compare(room: Room) {
  const { of, can } = room;
  const { asked, go } = usePageAddress();
  const apps = useHasApps(room.project);
  const pair = two(of.envs, asked.from, asked.into);
  if (!pair)
    return (
      <div className="sk-log sk-let sk-syncs">
        <Empty says="There's only one environment" more="With a second one you see here what's different between them.">
          {can.manage && (
            <button className="sk-button sk-outline" onClick={() => (apps ? openEnvironment() : go({ place: "settings", item: "environments" }))}>
              New environment
            </button>
          )}
        </Empty>
      </div>
    );
  if (of.half && !asked.only)
    return (
      <div className="sk-log sk-let sk-syncs">
        <Empty says="Not every folder was read" more="Pick the secrets you mean in the list, then compare those.">
          <button className="sk-button sk-outline" onClick={() => go({ place: null })}>
            Open the list
          </button>
        </Empty>
      </div>
    );
  return <Two room={room} from={pair[0]} to={pair[1]} />;
}

/** What the server would copy, folder by folder. It opens nothing for anybody and writes nothing, in Activity neither. */
function usePlans(project: string, of: Project, from: Environment, to: Environment, only: ReadonlySet<string> | undefined, may: boolean) {
  const api = useApi(project);
  const its = of.secrets.filter((s) => s.cells[from.slug] && (!only || only.has(s.id)));
  const folders = [...new Set(its.map((s) => s.path))];
  // Another version is another question.
  const at = its.map((s) => `${only ? s.id : ""}${s.cells[from.slug]!.version}.${s.cells[to.slug]?.version ?? 0}`).join();
  return useKnown<PromotePlan[]>(may ? `${pathOf(project)}#plan:${from.slug}>${to.slug}@${at}` : null, {
    read: async () => {
      const out: PromotePlan[] = [];
      // One after the other: many at once hold up everybody else's.
      for (const path of folders) out.push(await toDo(`Compare ${from.name} with ${to.name}`, () => api.promotePlan(to.slug, from.slug, { path })));
      return out;
    },
  });
}

function Two({ room, from, to }: { room: Room; from: Environment; to: Environment }) {
  const { of, project } = room;
  const { asked, go } = usePageAddress();
  const api = useApi(project.id);
  const came = useCame(project.id, of.secrets);
  const services = useServices(project).value ?? [];
  const { write, busy } = useWrite(project.id, of);
  const sees = of.opens(from.slug), may = of.may(to.slug);
  const copies = sees && may && !from.reveal_approval;
  const only = useMemo(() => (asked.only ? new Set(asked.only.split(",")) : undefined), [asked.only]);
  useFolders(of, only ? [...only].map((id) => id.slice(0, id.lastIndexOf("/")) || "/") : []);
  const plans = usePlans(project.id, of, from, to, only, copies);
  const plan = useMemo(() => new Map((plans.value ?? []).flatMap((p) => p.rows.filter((r) => r.type === "shared").map((r): [string, PromoteRow] => [idOf(p.path, r.key), r]))), [plans.value]);
  const [query, setQuery] = useState("");
  const typed = useDeferredValue(query).trim().toLowerCase();
  const [ticks, tick] = useState<Readonly<Record<string, boolean>>>({});
  const [why, setWhy] = useState("");
  const [thinking, think] = useState(false);
  // Another two start afresh; the pickers stay, with the focus on the one that was used.
  const two = `${from.slug}>${to.slug}`;
  const [were, setWere] = useState(two);
  if (were !== two) {
    setWere(two);
    setQuery("");
    tick({});
    setWhy("");
  }
  const all = useMemo(() => across(of.secrets, from.slug, to.slug, plan).filter((p) => !only || only.has(p.s.id)), [of.secrets, from.slug, to.slug, plan, only]);
  const list = all.filter((p) => !typed || p.s.id.toLowerCase().includes(typed));
  /** Those somebody still has to say yes to. */
  const waiting = useMemo(() => new Set((of.asks.value ?? []).flatMap((a) => (a.env === to.slug && a.change && ["open", "approved"].includes(a.change.state) ? a.change.items.map((i) => idOf(i.path, i.key)) : []))), [of.asks.value, to.slug]);
  const ticked = (p: Pair) => !!p.row && (ticks[p.s.id] ?? (!waiting.has(p.s.id) && starts(p, !!only)));
  const going = all.filter(ticked);
  const asks = !!plans.value?.some((p) => p.request);
  const what = going.length === 1 ? going[0].s.key : many(going.length, "secret");

  const copy = async () => {
    const over = going.filter((p) => p.b);
    const shared = going.filter((p) => p.a?.link && p.a.link.mode !== "managed");
    const who = readers(services, "/", [to.slug]).filter((u) => going.some((p) => readers([u], p.s.path, [to.slug]).length)).map((u) => u.name);
    const said = [
      over.length > 0 && (over.length > 6 ? `${over.length} of them have a value in ${to.name} already, and ${from.name}'s takes its place.` : `${listed(over.map((p) => p.s.key))} ${over.length === 1 ? "has a value" : "have values"} in ${to.name} already, and ${from.name}'s ${over.length === 1 ? "takes its" : "take their"} place.`),
      over.length > 0 && who.length > 0 && `${listed(who)} ${who.length === 1 ? "reads" : "read"} ${over.length === 1 ? "it" : "them"} there.`,
      from.protected && !to.protected && `${to.name} isn't protected: developers, checks and previews can read ${from.name}'s ${going.length === 1 ? "value" : "values"} there.`,
      ...shared.map((p) => `${p.s.key} is from ${came.name(p.a!.link!)}, so ${to.name} would use the same one as ${from.name}.`),
      ...going.filter((p) => p.b?.link && !p.a?.link).map((p) => `${p.s.key} comes from ${came.name(p.b!.link!)} in ${to.name} now, and won't any more.`),
    ].filter(Boolean);
    if (said.length && !(await confirmAction(`Copy ${what} to ${to.name}? ${said.join(" ")}`, { action: asks ? "Ask to copy" : "Copy", danger: false }))) return;
    think(true);
    const folders = [...new Set(going.map((p) => p.s.path))];
    const done = await write(
      folders.map((path) => {
        const rows = going.filter((p) => p.s.path === path).map((p) => p.row!);
        return { env: to.slug, path, ops: [], by: () => api.promote(to.slug, from.slug, { path, keys: rows.map((r) => r.key), message: why.trim() || `copied ${rows.length === 1 ? rows[0].key : many(rows.length, "secret")} from ${from.name}`, expect: Object.fromEntries(rows.map((r) => [r.key, r.source_stamp])) }) };
      }),
      { done: `Copied ${what} to ${to.name}`, failed: `Couldn't copy to ${to.name}` },
    );
    // What was read before it isn't so any more. Once it's copied, that's another question of its own.
    if (!done) await plans.again();
    think(false);
    if (!done) return;
    setWhy("");
    tick({});
  };

  /** Where the values can come from when they can't from here: the nearest one before it that has some. */
  const instead = from.reveal_approval ? fillsFrom(of, to) : undefined;
  const others = (but: Environment) => of.envs.filter((e) => e !== but).map((e) => [e.slug, e.name] as const);
  const row = (p: Pair) => <Line key={p.s.id} waits={waiting.has(p.s.id)} room={room} p={p} from={from} to={to} came={came} open={asked.item === p.s.id} toggle={() => go({ item: asked.item === p.s.id ? null : p.s.id }, true)} on={ticked(p)} tick={copies && p.row ? (on) => tick({ ...ticks, [p.s.id]: on }) : undefined} />;
  const group = (how: Pair["how"], title: string, says?: string) => {
    const those = list.filter((p) => p.how === how);
    if (!those.length) return null;
    const can = those.filter((p) => p.row);
    const on = can.filter(ticked).length;
    return (
      <section key={how}>
        <h2>
          {copies && can.length > 0 && <input type="checkbox" className="sk-tick" aria-label={`All of these: ${title}`} checked={on === can.length} ref={(el) => void (el && (el.indeterminate = on > 0 && on < can.length))} onChange={(e) => tick({ ...ticks, ...Object.fromEntries(can.map((p) => [p.s.id, e.target.checked])) })} />}
          {title} <small>{those.length}</small>
          {says && <small>{says}</small>}
        </h2>
        {those.map(row)}
      </section>
    );
  };
  const alike = list.filter((p) => p.how === "same");
  const apart = all.filter((p) => p.how !== "same").length;
  return (
    <div className="sk-log sk-let sk-across" data-ticks={copies || undefined}>
      <Firsts>
        <div className="sk-two">
          <Choose label="Compare" value={from.slug} options={others(to)} onChange={(slug) => go({ from: slug, into: to.slug, item: null }, true)} />
          <button className="sk-button sk-icon" aria-label="The other way round" title="The other way round" onClick={() => go({ from: to.slug, into: from.slug, item: null }, true)}>
            <ArrowRight />
            <ArrowRightLeft />
          </button>
          <Choose label="With" value={to.slug} options={others(from)} onChange={(slug) => go({ from: from.slug, into: slug, item: null }, true)} />
        </div>
        {all.length > 12 && <Find value={query} set={setQuery} label="Find a secret" />}
        {only && !of.half && (
          <button className="sk-button" onClick={() => go({ only: null }, true)}>
            Only the {only.size} you picked <X aria-label="Show all" />
          </button>
        )}
        {copies && plan.size > 0 && (
          <button className="sk-button sk-outline" disabled={!going.length || busy || thinking} title={going.length ? undefined : "Tick what to copy"} onClick={() => void copy()}>
            {asks ? "Ask to copy" : "Copy"} {going.length || ""} to {to.name}
          </button>
        )}
      </Firsts>
      {copies && asks && going.length > 0 && <Why envs={of.envs} into={[to.slug]} value={why} set={setWhy} />}
      {!sees ? (
        <p className="sk-note">
          You can't see {from.name}'s values, so you can't tell which are the same, or copy them. <AskAdmins environment={{ name: from.slug }} />
        </p>
      ) : !of.opens(to.slug) ? (
        <p className="sk-note">
          You can't see {to.name}'s values, so you can't tell which are the same. <AskAdmins environment={{ name: to.slug }} />
        </p>
      ) : !may ? (
        <p className="sk-note">
          You can't change {to.name}, so you can only look. <AskAdmins environment={{ name: to.slug }} />
        </p>
      ) : (
        from.reveal_approval && (
          <p className="sk-note">
            In {from.name} somebody has to say yes before a value is seen, so none is copied out of it here.{" "}
            {instead && (
              <button type="button" className="rp-ask" onClick={() => go({ from: instead.slug, into: to.slug, item: null }, true)}>
                Copy from {instead.name}
              </button>
            )}
          </p>
        )
      )}
      {plans.error && <Unread what="what can be copied" error={plans.error} again={plans.again} />}
      {all.length > 0 && !apart && !typed && <p className="sk-alike">{only ? "Those are" : all.length === 1 ? "The one secret there is, is" : `All ${all.length} secrets are`} the same in {from.name} and {to.name}</p>}
      {!all.length && <p className="sk-none">{only ? "What you picked is in neither of them" : "Neither of them has a secret yet"}</p>}
      {list.some((p) => p.how !== "same") && (
        <div className="sk-pair sk-heads" aria-hidden>
          <span>{from.name}</span>
          <span>{to.name}</span>
        </div>
      )}
      {group("missing", `Not in ${to.name}`)}
      {group("differs", "Not the same")}
      {group("unseen", "Can't tell")}
      {group("only", `Only in ${to.name}`, copies ? "Copying leaves these alone" : undefined)}
      {alike.length > 0 && (typed ? group("same", "The same in both") : apart > 0 || only ? <Fold title="The same in both" says={String(alike.length)}>{alike.map(row)}</Fold> : alike.map(row))}
      {typed && !list.length && <p className="sk-none">Nothing by that name</p>}
    </div>
  );
}

/** What one side has, without opening it: where it's from, or who set it when. */
function Side({ cell, env, came }: { cell: Cell | null | undefined; env: Environment; came: Came }) {
  const who = useWho();
  const says =
    cell === undefined ? (
      "You can't look here"
    ) : !cell ? (
      <em>Not set</em>
    ) : cell.link ? (
      <>
        {came.mark(cell.link)} {came.name(cell.link)}
      </>
    ) : cell.updated_at ? (
      [when(cell.updated_at), cell.updated_by && first(who(cell.updated_by)).replace(/^You$/, "you")].filter(Boolean).join(", ")
    ) : (
      "Set"
    );
  return (
    <span>
      <i>{env.name}</i>
      <b>{says}</b>
    </span>
  );
}

type Of = { room: Room; p: Pair; from: Environment; to: Environment; came: Came };
function Line({ open, toggle, on, tick, waits, ...its }: Of & { waits: boolean; open: boolean; toggle: () => void; on: boolean; tick?: (on: boolean) => void }) {
  const { p, from, to, came } = its;
  const details = useId();
  const about = onlyAbout(p);
  const says = waits ? `Waits for approval in ${to.name}` : (onPurpose(p, from.name, to.name) ?? (about.length ? `Same value, another ${listed(about)}` : p.a?.personal || p.b?.personal ? "You have your own" : undefined));
  return (
    <div
      className="sk-act sk-vs"
      data-open={open || undefined}
      onKeyDown={(e) => {
        if (e.key !== "Escape" || !open) return;
        e.preventDefault();
        e.stopPropagation();
        e.currentTarget.querySelector<HTMLElement>(".sk-more-of")?.focus();
        toggle();
      }}
    >
      {tick && <input type="checkbox" className="sk-tick" aria-label={`Copy ${p.s.key}`} checked={on} onChange={(e) => tick(e.target.checked)} />}
      <p>
        <code title={p.s.id.slice(1)}>{p.s.key}</code>
        {p.s.path !== "/" && <small>{folderOf(p.s)}</small>}
        {says && <small data-says>{says}</small>}
      </p>
      <div className="sk-pair">
        <Side cell={p.a} env={from} came={came} />
        <Side cell={p.b} env={to} came={came} />
      </div>
      <button className="sk-more-of" aria-expanded={open} aria-controls={open ? details : undefined} aria-label={p.s.key} onClick={toggle}>
        <ChevronRight />
      </button>
      {open && (
        <div className="sk-act-more" id={details}>
          {/* What was opened is of these two: with another one chosen it starts anew. */}
          <Opened key={`${from.slug} ${to.slug}`} {...its} />
        </div>
      )}
    </div>
  );
}

const never = "Never shown. Only services get it";
type Seen = { value?: string; says?: string };
/** Both values, and what's written about them where that differs. Nothing is opened until it's asked for. */
function Opened({ room: { of, project }, p, from, to, came }: Of) {
  const { s } = p;
  const api = useApi(project.id);
  const { go } = usePageAddress();
  const envs = [from, to];
  const about = useDetails(project.id, s, envs).value;
  const [seen, see] = useState<Seen[]>();
  const [asking, setAsking] = useState(false);
  useCovered(seen, () => see(undefined));
  const cells = [p.a, p.b];
  const hidden = (e: Environment) => !!about?.[e.slug]?.tags.includes("sensitive");
  // One that's from somewhere is named, not opened: some would make a new login just for looking.
  const opens = envs.filter((e, i) => cells[i] && !cells[i]!.link && of.opens(e.slug) && !hidden(e));
  const show = async () => {
    if (seen) return see(undefined);
    setAsking(true);
    const one = async (e: Environment): Promise<Seen> => {
      if (!opens.includes(e)) return {};
      try {
        return { value: (await api.value(e.slug, s.key, s.path, false)).value };
      } catch (err) {
        if (err instanceof SecretsError && err.code === "reveal_approval_required") return { says: "Somebody has to say yes first. Ask on the secret itself" };
        if (/ is sensitive/.test(String(err))) return { says: never };
        if (err instanceof SecretsError && err.code === "unresolved") return { says: err.message };
        throw err;
      }
    };
    try {
      see(await toDo(`Show ${s.key} in ${listed(opens.map((e) => e.name))}`, () => Promise.all(envs.map(one))));
    } catch (err) {
      noticeFailed(opens.length === 2 ? "Couldn't open them" : "Couldn't open it", err);
    }
    setAsking(false);
  };
  const [a, b] = envs.map((e) => about?.[e.slug]);
  const differs = [
    ["Note", a?.comment, b?.comment],
    ["Tags", a?.tags.join(", "), b?.tags.join(", ")],
    ["Works until", a?.expires_at && when(a.expires_at), b?.expires_at && when(b.expires_at)],
  ].filter(([, x, y]) => a && b && (x || "") !== (y || ""));
  const texts = seen?.map((x) => x.value);
  const both = texts && texts[0] !== undefined && texts[1] !== undefined ? ([texts[0], texts[1]] as const) : undefined;
  const lines = both?.some((v) => v.includes("\n"));
  const cut = both && !lines && both[0] !== both[1] ? parts(...both) : undefined;
  const side = (i: 0 | 1) => {
    const cell = cells[i], e = envs[i], v = seen?.[i];
    if (cell === undefined) return <span className="sk-quiet">You can't look here</span>;
    if (!cell) return <span className="sk-quiet">Not set</span>;
    if (cell.link)
      return (
        <span className="sk-from">
          {came.mark(cell.link)} {came.name(cell.link)}
        </span>
      );
    if (hidden(e)) return <span className="sk-quiet">{never}</span>;
    if (v?.says) return <span className="sk-quiet">{v.says}</span>;
    if (v?.value === undefined) return <span className="sk-dots" aria-label="Covered">••••••••••••</span>;
    if (cut) return <code>{cut[i][0]}<mark>{cut[i][1]}</mark>{cut[i][2]}</code>;
    return <code>{v.value || <i>Empty</i>}</code>;
  };
  return (
    <>
      <div className="sk-beside" data-lines={lines || undefined}>
        {envs.map((e, i) => (
          <div key={e.slug}>
            <h3>{e.name}</h3>
            {!lines && side(i as 0 | 1)}
          </div>
        ))}
        {lines && (
          <div className="sk-by-line">
            {splitRows(diffLines(...both!)).flatMap(([x, y], i) => [
              <code key={i + "a"} data-other={x?.kind === "del" || undefined}>{x?.text ?? ""}</code>,
              <code key={i + "b"} data-other={y?.kind === "add" || undefined}>{y?.text ?? ""}</code>,
            ])}
          </div>
        )}
        {seen?.some((x) => x.value !== undefined) && (
          <p>
            {both && both[0] === both[1] ? "The same value. " : ""}Recorded in Activity
            <i />
          </p>
        )}
      </div>
      {differs.length > 0 && (
        <div className="sk-facts">
          {differs.map(([name, x, y]) => (
            <Fact key={name as string} name={name as string}>
              <b>
                {from.name}: {x || "none"}
                <br />
                {to.name}: {y || "none"}
              </b>
            </Fact>
          ))}
        </div>
      )}
      <div className="sk-actions">
        {opens.length > 0 && (
          <button className="sk-button sk-outline" disabled={asking} onClick={() => void show()}>
            {seen ? "Hide" : opens.length === 2 ? "Show both" : `Show ${opens[0].name}'s`}
          </button>
        )}
        <button className="sk-button" onClick={() => go({ place: null, item: s.id, env: to.slug })}>
          Open it
        </button>
      </div>
    </>
  );
}
