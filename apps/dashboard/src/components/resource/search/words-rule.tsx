import { useMemo, useState, type FormEvent } from "react";
import { ArrowDown, ArrowUp, Plus, Search as Find, Trash2, X } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { ApiError } from "@/lib/roll-api";
import { draftToRule, emptyDraft, ruleToDraft, splitList, type CriteriaType, type QueryRule, type RuleDraft, type Ruleset } from "@/lib/search-relevance";
import { Beside } from "../beside";
import { Choice, Pick } from "../settings";
import { Button } from "../states";
import { shown, type Hit } from "./compare";
import { engine, madePath, pathOf, useIndexes, useRecorded, useSearch, why } from "./data";
import { gathered, inOrder, theOne } from "./indexes";
import { bestOf } from "./searches";
import { HOW, HOW_MUCH, missing, nameProblem, TYPED, withRule } from "./words";

export const rulesPath = (id: string, name: string) => `${pathOf(id)}/query_rules/${encodeURIComponent(name)}`;
/** What's in it at this moment. None where there's no such set yet. */
export const readRules = (id: string, name: string) =>
  engine<Ruleset>("GET", rulesPath(id, name)).then(
    (r) => r.rules,
    (e) => {
      if (e instanceof ApiError && e.status === 404) return [];
      throw e;
    },
  );

const NEW = "\u0000";
/** What to search for documents in: the biggest first. */
export function useSearched() {
  const { cluster: c } = useSearch();
  const heard = useIndexes(c).value;
  return useMemo(() => {
    const names = inOrder(gathered(heard ?? []).filter((h) => !h.system && !h.closed && !/^roll-judgments-|-suggestions-\d{13}$/.test(h.name)), "size").map((h) => h.name);
    return { names, first: theOne(heard) ?? names[0] ?? "" };
  }, [heard]);
}

/** One rule: for what somebody types, what comes first or is left out. */
export function RuleForm({ into, all = [], rule, word = "", close, saved }: { /** The rules it's one of. */ into?: string; /** Of a new one, all it could be put in. */ all?: readonly string[]; rule?: QueryRule; word?: string; close: () => void; saved: (into: string, all?: QueryRule[]) => void }) {
  const { cluster: c, can } = useSearch();
  const { first } = useSearched();
  const [d, set] = useState<RuleDraft>(() => {
    if (rule) return ruleToDraft(rule);
    const fresh = emptyDraft(`roll-${Date.now().toString(36)}`);
    return { ...fresh, mode: "docs", docs: [], criteria: [{ type: "exact", metadata: TYPED, values: word }] };
  });
  const [to, choose] = useState(into ?? all[0] ?? NEW);
  const [name, call] = useState<string>();
  /** What the chosen ones are called, as they were found here. */
  const [called, know] = useState<Record<string, string>>({});
  const [busy, work] = useState("");
  const [wrong, say] = useState("");
  const change = (patch: Partial<RuleDraft>) => (set((d) => ({ ...d, ...patch })), say(""));
  const chosen = d.mode === "ids" ? splitList(d.ids).map((id) => ({ _index: "", _id: id })) : d.docs.filter((x) => x._id);
  // Called as the index of what was chosen, until somebody writes another name.
  const of = chosen[0]?._index || first;
  const is = name ?? (of && !nameProblem(of, all) ? of : "rules");
  const choice = (next: { _index: string; _id: string }[]) => change(d.mode === "ids" ? { ids: next.map((n) => n._id).join(", ") } : { docs: next });
  const add = (_index: string, _id: string, title?: string) => {
    if (chosen.some((x) => x._id === _id && (d.mode === "ids" || x._index === _index))) return;
    if (title) know((k) => ({ ...k, [_id]: title }));
    choice([...chosen, { _index, _id }]);
  };
  const move = (i: number, by: number) => {
    const next = [...chosen];
    [next[i], next[i + by]] = [next[i + by], next[i]];
    choice(next);
  };

  const send = async (e: FormEvent) => {
    e.preventDefault();
    if (busy) return;
    const target = to === NEW ? is : to;
    const no = (to === NEW ? nameProblem(is, all) : undefined) ?? missing(d);
    if (no) return say(no);
    work("save");
    try {
      const next = withRule(await readRules(c.id, target), draftToRule(d));
      await engine("PUT", rulesPath(c.id, target), { rules: next });
      saved(target, next);
    } catch (e) {
      say(why(e));
      work("");
    }
  };
  const remove = async () => {
    const now = await readRules(c.id, into!).catch(() => []);
    const last = now.length === 1 && now[0].rule_id === rule!.rule_id;
    if (!(await confirmAction(last ? `Delete this rule? It's the last one in ${into}, so ${into} is deleted with it, and searches that name it fail from then on. That can't be undone.` : "Delete this rule? Searches stop following it at once, and that can't be undone.", { action: "Delete", danger: true }))) return;
    work("delete");
    try {
      if (last) await engine("DELETE", rulesPath(c.id, into!));
      else await engine("PUT", rulesPath(c.id, into!), { rules: (await readRules(c.id, into!)).filter((r) => r.rule_id !== rule!.rule_id) });
      saved(last ? "" : into!, last ? undefined : now.filter((r) => r.rule_id !== rule!.rule_id));
    } catch (e) {
      say(why(e));
      work("");
    }
  };

  return (
    <Beside title={rule ? "Change the rule" : "New rule"} close={close}>
      <form className="se-apps se-model se-rule" onSubmit={send}>
        {d.criteria.map((cr, i) => (
          <When
            key={i}
            of={cr}
            autoFocus={!rule && !word && i === 0}
            change={(patch) => change({ criteria: d.criteria.map((o, j) => (j === i ? { ...o, ...patch } : o)) })}
            remove={d.criteria.length > 1 ? () => change({ criteria: d.criteria.filter((_, j) => j !== i) }) : undefined}
          />
        ))}
        <button type="button" className="ls-add" title="Another thing your app sends, such as a country" onClick={() => change({ criteria: [...d.criteria, { type: "exact", metadata: "", values: "" }] })}>
          <Plus />
          And only when
        </button>
        <section>
          <Choice
            label="What it does"
            value={d.type}
            options={[
              ["pinned", "These come first"],
              ["exclude", "Leave these out"],
            ]}
            onChange={(type) => change({ type })}
          />
          {chosen.length > 0 && (
            <ol>
              {chosen.map((x, i) => (
                <li key={`${x._index}/${x._id}`}>
                  <span title={x._index ? `${x._id} in ${x._index}` : x._id}>
                    <span>{called[x._id] ?? x._id}</span>
                    <small>{[called[x._id] && x._id, x._index].filter(Boolean).join(" in ")}</small>
                  </span>
                  {d.type === "pinned" && chosen.length > 1 && (
                    <>
                      <button type="button" className="ls-remove" aria-label="Move up" title="Move up" disabled={!i} onClick={() => move(i, -1)}>
                        <ArrowUp />
                      </button>
                      <button type="button" className="ls-remove" aria-label="Move down" title="Move down" disabled={i === chosen.length - 1} onClick={() => move(i, 1)}>
                        <ArrowDown />
                      </button>
                    </>
                  )}
                  <button type="button" className="ls-remove" aria-label="Remove" title="Remove" onClick={() => choice(chosen.filter((_, j) => j !== i))}>
                    <X />
                  </button>
                </li>
              ))}
            </ol>
          )}
          {can.contents ? <Finder add={add} has={(id) => chosen.some((x) => x._id === id)} /> : <ById add={add} />}
        </section>
        {!into && (
          <section>
            <h3>Kept in</h3>
            {all.length > 0 && <Pick label="Kept in" value={to} options={[...all.map((n) => [n, n] as const), [NEW, "New rules"] as const]} onChange={choose} />}
            {to === NEW && (
              <label>
                What your app names
                <input className="ls-text" autoComplete="off" autoCapitalize="none" spellCheck={false} value={is} onChange={(e) => (call(e.target.value), say(""))} />
              </label>
            )}
          </section>
        )}
        {wrong && <p role="alert">{wrong}</p>}
        <div>
          <Button type="submit" data-main disabled={!!busy}>
            {busy === "save" ? "Saving" : "Save"}
          </Button>
          {rule && (
            <Button type="button" disabled={!!busy} onClick={() => void remove()}>
              <Trash2 />
              {busy === "delete" ? "Deleting" : "Delete it"}
            </Button>
          )}
        </div>
      </form>
    </Beside>
  );
}

type Asks = RuleDraft["criteria"][number];
/** When it counts. What somebody types is asked in words, anything else by the name the app sends it under. */
function When({ of, autoFocus, change, remove }: { of: Asks; autoFocus?: boolean; change: (to: Partial<Asks>) => void; remove?: () => void }) {
  const typed = of.metadata === TYPED || of.type === "always";
  const options = (typed ? HOW : HOW_MUCH) as readonly (readonly [CriteriaType, string])[];
  const known = options.some(([t]) => t === of.type);
  return (
    <fieldset>
      <div>
        <span>{typed ? "Somebody searches for" : "Your app sends"}</span>
        {!typed && <input className="ls-text" aria-label="What your app calls it" placeholder="country" autoComplete="off" autoCapitalize="none" spellCheck={false} value={of.metadata} onChange={(e) => change({ metadata: e.target.value })} />}
        <Pick label="How" plain value={of.type} options={known ? options : [...options, [of.type, of.type] as const]} onChange={(type) => change({ type, ...(type === "always" ? { values: "" } : { metadata: of.metadata || (typed ? TYPED : "") }) })} />
        {remove && (
          <button type="button" className="ls-remove" aria-label="Remove" title="Remove" onClick={remove}>
            <X />
          </button>
        )}
      </div>
      {of.type !== "always" && <input className="ls-text" data-words="" autoFocus={autoFocus} aria-label={typed ? "What they type" : "What it has to be"} placeholder={typed ? "raincoat, rain jacket" : "SE, NO"} autoComplete="off" value={of.values} onChange={(e) => change({ values: e.target.value })} />}
      {of.type !== "always" && <small>With commas, any of them.</small>}
    </fieldset>
  );
}

/** Looks for a document by what's in it, so that nobody has to know its id. */
function Finder({ add, has }: { add: (index: string, id: string, title?: string) => void; has: (id: string) => boolean }) {
  const recorded = useRecorded();
  const { cluster: c } = useSearch();
  const { names, first } = useSearched();
  const [index, choose] = useState("");
  const [text, type] = useState("");
  const [asking, ask] = useState(false);
  const [wrong, say] = useState("");
  const [found, set] = useState<{ of: string; hits: Hit[] }>();
  const at = index || first;
  const look = async () => {
    if (asking || !at || !text.trim()) return;
    ask(true);
    say("");
    try {
      const r = await engine<{ hits: { hits: Hit[] } }>("POST", `${madePath(c.id, at)}/search`, bestOf(text, 8));
      set({ of: text.trim(), hits: r.hits.hits });
    } catch (e) {
      say(why(e));
    }
    ask(false);
  };
  return (
    <div className="se-finder">
      <div>
        <label className="se-words-find">
          <Find />
          <input
            aria-label={`Find a document in ${at}`}
            placeholder={at ? `Find one in ${at}` : "Nothing to find one in"}
            value={text}
            onChange={(e) => type(e.target.value)}
            onKeyDown={(e) => {
              if (e.key !== "Enter") return;
              e.preventDefault();
              void look();
            }}
          />
        </label>
        {names.length > 1 && <Pick plain label="Index" value={at} options={names.map((n) => [n, n] as const)} onChange={(n) => (choose(n), set(undefined))} />}
        <Button type="button" disabled={asking || !text.trim() || !at} onClick={() => void look()}>
          {asking ? "Looking" : "Find"}
        </Button>
      </div>
      {wrong && <p role="alert">{wrong}</p>}
      {found && (
        <ul aria-label="Found">
          {found.hits.map((h) => {
            const title = shown(h, []).title?.replace(/<\/?em>/g, "");
            return (
              <li key={h._id}>
                <button type="button" disabled={has(h._id)} onClick={() => add(h._index, h._id, title)}>
                  <span>{title ?? h._id}</span>
                  <small>{has(h._id) ? "Chosen" : title && h._id}</small>
                </button>
              </li>
            );
          })}
          {!found.hits.length && (
            <li>
              <button type="button" onClick={() => add(at, found.of)}>
                <span>Nothing has that in it</span>
                <small>{`Use ${found.of} as an id`}</small>
              </button>
            </li>
          )}
        </ul>
      )}
      {recorded && <small>{recorded}</small>}
    </div>
  );
}

/** For somebody who may not open documents: they know the id from elsewhere. */
function ById({ add }: { add: (index: string, id: string) => void }) {
  const { names, first } = useSearched();
  const [index, choose] = useState("");
  const [id, type] = useState("");
  const put = () => {
    if (!id.trim()) return;
    add(index || first, id.trim());
    type("");
  };
  return (
    <div className="se-finder">
      <div>
        <input
          className="ls-text"
          aria-label="A document's id"
          placeholder="Its id"
          autoComplete="off"
          spellCheck={false}
          value={id}
          onChange={(e) => type(e.target.value)}
          onKeyDown={(e) => {
            if (e.key !== "Enter") return;
            e.preventDefault();
            put();
          }}
        />
        {names.length > 1 && <Pick plain label="Index" value={index || first} options={names.map((n) => [n, n] as const)} onChange={choose} />}
        <Button type="button" disabled={!id.trim()} onClick={put}>
          Add
        </Button>
      </div>
    </div>
  );
}
