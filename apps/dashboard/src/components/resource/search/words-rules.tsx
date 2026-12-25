import { useMemo, useState, type FormEvent } from "react";
import { ArrowDown, ArrowUp, Ellipsis, Pin, Plus, Search as Find, SquareTerminal, Trash2 } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { criteriaKeys, isPinned, matchCriteria, matchedActions, moveRule, type QueryRule } from "@/lib/search-relevance";
import { CopyButton } from "../copy";
import { PlaceTools } from "../named";
import { Folded, Pick } from "../settings";
import { Button } from "../states";
import { shown, type Hit } from "./compare";
import { engine, madePath, useRecorded, useSearch, why } from "./data";
import { useOnce } from "./once";
import { byRules } from "./searches";
import { doesOf, followsRules, TYPED, whenOf } from "./words";
import { readRules, RuleForm, rulesPath, useSearched } from "./words-rule";

/** One set of rules, in the order they count. */
export function Ruleset({ name, gone }: { name: string; gone: () => void }) {
  const { cluster: c, can } = useSearch();
  const at = rulesPath(c.id, name);
  const [all, set, waiting] = useOnce(at, () => readRules(c.id, name));
  const [open, show] = useState<string>();
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  if (!all) return <div className="se-words-wait">{waiting}</div>;
  const run = async (act: () => Promise<void>) => {
    work(true);
    say("");
    try {
      await act();
    } catch (e) {
      say(why(e));
    }
    work(false);
  };
  const move = (id: string, by: number) =>
    run(async () => {
      const now = await readRules(c.id, name);
      const i = now.findIndex((r) => r.rule_id === id);
      if (i < 0) return set(now);
      const next = moveRule(now, i, i + by);
      await engine("PUT", at, { rules: next });
      set(next);
    });
  const remove = () =>
    run(async () => {
      if (!(await confirmAction(`Delete ${name}? Its ${all.length === 1 ? "rule goes" : `${formatCount(all.length)} rules go`} with it, and searches that name ${name} fail from then on. That can't be undone.`, { action: "Delete", danger: true }))) return;
      await engine("DELETE", at);
      gone();
    });
  const one = all.find((r) => r.rule_id === open);
  return (
    <>
      <PlaceTools>
        {can.change && (
          <>
            <button className="rp-place ns-eye" onClick={() => show("")}>
              <Plus />
              New rule
            </button>
            <Menu>
              <MenuTrigger className="rp-place rp-more" aria-label="More" title="More">
                <Ellipsis />
              </MenuTrigger>
              <MenuPopup align="end">
                <MenuItem variant="destructive" disabled={busy || !all.length} onClick={() => void remove()}>
                  <Trash2 />
                  Delete these rules
                </MenuItem>
              </MenuPopup>
            </Menu>
          </>
        )}
      </PlaceTools>
      <div className="ns-rowsof">
        <div className="se-models se-words">
          <div>
            {wrong && <p role="alert">{wrong}</p>}
            <section>
              <ol className="se-ruled">
                {all.map((r, i) => (
                  <li key={r.rule_id}>
                    <button aria-expanded={r.rule_id === open} disabled={!can.change} onClick={() => show(r.rule_id === open ? undefined : r.rule_id)}>
                      <strong>{whenOf(r)}</strong>
                      <span>{doesOf(r)}</span>
                    </button>
                    {can.change && all.length > 1 && (
                      <>
                        <button className="ls-remove" aria-label={`Move ${whenOf(r)} up`} title="Move up" disabled={busy || !i} onClick={() => void move(r.rule_id, -1)}>
                          <ArrowUp />
                        </button>
                        <button className="ls-remove" aria-label={`Move ${whenOf(r)} down`} title="Move down" disabled={busy || i === all.length - 1} onClick={() => void move(r.rule_id, 1)}>
                          <ArrowDown />
                        </button>
                      </>
                    )}
                  </li>
                ))}
              </ol>
              <p data-none="">{all.length > 1 ? "All that fit a search count, in this order. What one of them leaves out never comes first." : all.length ? "" : `There are no rules called ${name} any more.`}</p>
            </section>
            {all.length > 0 && can.contents && <Try name={name} rules={all} />}
            {all.length > 0 && <Uses name={name} rules={all} />}
          </div>
        </div>
        {open !== undefined && (open === "" || one) && (
          <RuleForm
            key={open}
            into={name}
            rule={one}
            close={() => show(undefined)}
            saved={(into, next) => {
              if (!into) return gone();
              set(next!);
              show(undefined);
            }}
          />
        )}
      </div>
    </>
  );
}

/** The search an app makes with them. */
function Uses({ name, rules }: { name: string; rules: readonly QueryRule[] }) {
  const { can, write } = useSearch();
  const { first } = useSearched();
  const text = followsRules(first || "products", name, criteriaKeys([...rules]).filter((k) => k !== TYPED));
  return (
    <Folded title="What your app sends to follow them">
      <div className="ns-code">
        <pre tabIndex={0}>{text}</pre>
        <div>
          <CopyButton text={text} plain className="rp-place" />
          {can.contents && (
            <button className="rp-place" title="It's only written there. You run it" onClick={() => write(text)}>
              <SquareTerminal />
              Write it in Console
            </button>
          )}
        </div>
      </div>
    </Folded>
  );
}

type Tried = { hits: Hit[]; total: number; matched: string[]; pinned: { index?: string; id: string }[]; hidden: { index?: string; id: string }[] };
/** What somebody would find with the rules as they're saved. */
function Try({ name, rules }: { name: string; rules: QueryRule[] }) {
  const recorded = useRecorded();
  const { cluster: c } = useSearch();
  const { names, first } = useSearched();
  const [index, choose] = useState("");
  const [text, type] = useState("");
  const [also, put] = useState<Record<string, string>>({});
  const [asking, ask] = useState(false);
  const [wrong, say] = useState("");
  const [has, set] = useState<Tried>();
  const more = useMemo(() => criteriaKeys(rules).filter((k) => k !== TYPED), [rules]);
  // One a rule names comes before the biggest.
  const at = index || rules.flatMap((r) => r.actions.docs ?? []).map((d) => d._index).find((n) => names.includes(n)) || first;
  const run = async (e: FormEvent) => {
    e.preventDefault();
    if (asking || !at) return;
    ask(true);
    say("");
    const criteria = matchCriteria([TYPED, ...more].map((key) => ({ key, value: key === TYPED ? text.trim() : (also[key] ?? "") })).filter((k) => k.value));
    try {
      const [found, fits] = await Promise.all([
        engine<{ hits: { total?: { value: number }; hits: Hit[] } }>("POST", `${madePath(c.id, at)}/search`, byRules(name, criteria, text, 10)),
        engine<{ matched_rules: { rule_id: string }[] }>("POST", `${rulesPath(c.id, name)}/test`, { match_criteria: criteria }),
      ]);
      const matched = fits.matched_rules.map((m) => m.rule_id);
      set({ hits: found.hits.hits, total: found.hits.total?.value ?? found.hits.hits.length, matched, ...matchedActions(rules, matched) });
    } catch (e) {
      set(undefined);
      say(why(e));
    }
    ask(false);
  };
  return (
    <section>
      <header>
        <div>
          <h2>Try them</h2>
          <p>What somebody finds in {names.length > 1 ? "an index" : at || "an index"} with these rules.</p>
        </div>
      </header>
      <form className="se-words-try" onSubmit={run}>
        <label className="se-words-find">
          <Find />
          <input aria-label="Search for" placeholder="Type what somebody would search for" value={text} onChange={(e) => type(e.target.value)} />
        </label>
        {names.length > 1 && <Pick plain label="Index" value={at} options={names.map((n) => [n, n] as const)} onChange={(n) => (choose(n), set(undefined))} />}
        {more.map((k) => (
          <input key={k} className="ls-text" aria-label={k} placeholder={k} autoComplete="off" spellCheck={false} value={also[k] ?? ""} onChange={(e) => put((all) => ({ ...all, [k]: e.target.value }))} />
        ))}
        <Button type="submit" disabled={asking || !at || !text.trim()}>
          {asking ? "Searching" : "Search"}
        </Button>
      </form>
      {wrong && <p role="alert">{wrong}</p>}
      {has && (
        <div className="se-words-found" data-asking={asking || undefined}>
          <p role="status">
            {has.matched.length ? `${has.matched.length === 1 ? "One rule fits" : `${has.matched.length} rules fit`}.${has.hidden.length ? ` Left out: ${has.hidden.map((h) => h.id).join(", ")}.` : ""}` : "No rule fits this, so it's found as without them."} {has.hits.length ? "" : "Nothing is found."}
          </p>
          <ol>
            {has.hits.map((h, i) => {
              const pin = isPinned(h, has.pinned);
              return (
                <li key={`${h._index}/${h._id}`}>
                  <i>{i + 1}</i>
                  <span>{shown(h, []).title?.replace(/<\/?em>/g, "") ?? h._id}</span>
                  <small>
                    {pin && <Pin aria-hidden />}
                    {pin ? "Put here" : h._id}
                  </small>
                </li>
              );
            })}
          </ol>
          {recorded && <p>{recorded}</p>}
        </div>
      )}
    </section>
  );
}
