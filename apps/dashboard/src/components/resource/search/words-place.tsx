import { useState, type ReactNode } from "react";
import { ChevronRight, Plus } from "lucide-react";
import { formatCount } from "@/lib/format-count";
import type { RulesetSummary, SynonymSetSummary } from "@/lib/search-relevance";
import type { SearchAnalytics } from "@/lib/search-analytics";
import { usePageAddress } from "../address";
import { PlaceTitle, PlaceTools } from "../named";
import { AskAdmins } from "../people";
import { Button, Say } from "../states";
import { Asleep } from "./asleep";
import { BranchMenu } from "./branch-menu";
import { engine, indexesPath, markOf, pathOf, useSearch } from "./data";
import { useOnce } from "./once";
import { listed, readersOf, readsOf, type FlatSettings, type Reads } from "./words";
import { RuleForm } from "./words-rule";
import { Ruleset } from "./words-rules";
import { Score } from "./words-score";
import { NewList, SynonymList } from "./words-set";
import { Tests } from "./words-tests";
import { Typing } from "./words-typing";
import "../nosql/tables.css";
import "../nosql/branches.css";
import "./ask.css";
import "./models.css";
import "./words.css";

type Everything = { lists: SynonymSetSummary[]; rules: RulesetSummary[]; /** Left out where it can't be read: which index reads what isn't said then. */ reads?: Reads[] };
const some = (n: number, one: string, many = `${one}s`) => `${formatCount(n)} ${n === 1 ? one : many}`;

/** Lists of words that mean the same, what's put first or left out, suggestions, and tests of a search. Its parts have an address each. */
export function Words({ word, used, tests, close }: { /** Something people search for that a rule is to be made for. */ word: string; /** It was, or isn't going to be. */ used: () => void; tests?: SearchAnalytics; close: () => void }) {
  const { cluster: c } = useSearch();
  const { asked, go } = usePageAddress();
  const [kind, ...rest] = (asked.item ?? "").split(":");
  const name = rest.join(":");
  const part = kind === "set" || kind === "rules" || kind === "typing" ? name : { score: "Score a search", tests: "A/B tests" }[kind];
  const hub = () => go({ item: null });
  const body =
    c.flavor === "opensearch" ? (
      <Say title="These are Elasticsearch's">OpenSearch keeps words that mean the same in the settings of each index, and has no rules that put a document first.</Say>
    ) : c.status.state !== "loaded" ? (
      <Asleep>Its synonyms and rules can be read while it&apos;s awake.</Asleep>
    ) : kind === "set" && name ? (
      <SynonymList key={c.id + name} name={name} gone={hub} />
    ) : kind === "rules" && name ? (
      <Ruleset key={c.id + name} name={name} gone={hub} />
    ) : kind === "typing" && name ? (
      <Typing key={c.id + name} index={name} />
    ) : kind === "score" ? (
      <Score />
    ) : kind === "tests" ? (
      <Tests key={c.id} all={tests?.experiments ?? []} />
    ) : (
      <Hub key={c.id} word={word} used={used} tests={tests?.experiments?.length ?? 0} />
    );
  return (
    <div className="ns-place">
      <PlaceTools of={<BranchMenu />} />
      <PlaceTitle back={close} through={part ? [{ name: "Synonyms and rules", run: hub }] : []}>
        {part || "Synonyms and rules"}
      </PlaceTitle>
      {body}
    </div>
  );
}

function Hub({ word, used, tests }: { word: string; used: () => void; tests: number }) {
  const { cluster: c, can } = useSearch();
  const { go } = usePageAddress();
  const [adding, add] = useState<"" | "list" | "rule">(word && can.change ? "rule" : "");
  const at = pathOf(c.id);
  const [all, , waiting] = useOnce<Everything>(c.id, async () => {
    const [lists, sets, settings] = await Promise.all([
      engine<{ results: SynonymSetSummary[] }>("GET", `${at}/synonyms?size=1000`),
      engine<{ results: RulesetSummary[] }>("GET", `${at}/query_rules?size=1000`),
      engine<FlatSettings>("GET", `${indexesPath(c.id)}/*/settings?flat_settings=true`).catch(() => undefined),
    ]);
    return { lists: lists.results, rules: sets.results, reads: settings && readsOf(settings) };
  });
  if (!all) return <div className="se-words-wait">{waiting}</div>;
  const keeps = all.reads?.filter((r) => r.keeps) ?? [];
  const open = (item: string) => go({ item });
  const names = all.rules.map((r) => r.ruleset_id);
  return (
    <div className="ns-rowsof">
      <div className="se-models se-words">
        <div>
          <Group
            title="Words that mean the same"
            says="Somebody who types one also finds the other: tee and t-shirt. Searches follow a change at once."
            add={
              can.change && (
                <Button aria-expanded={adding === "list"} onClick={() => add("list")}>
                  <Plus />
                  New list
                </Button>
              )
            }
            empty="No list yet. A search that found nothing can start one: open it in Searches and say what it means."
          >
            {all.lists.map((s) => {
              const by = readersOf(all.reads, s.synonyms_set);
              return <Row key={s.synonyms_set} name={s.synonyms_set} says={some(s.count, "line")} more={all.reads && (by.length ? `Read by ${by.length > 2 ? some(by.length, "index", "indexes") : listed(by)}` : "No index reads it yet")} open={() => open(`set:${s.synonyms_set}`)} />;
            })}
          </Group>
          <Group
            title="Put first, or leave out"
            says="For what somebody types, choose what comes first or never shows. Searches follow it once your app names the rules."
            add={
              can.change && (
                <Button aria-expanded={adding === "rule"} onClick={() => add("rule")}>
                  <Plus />
                  New rule
                </Button>
              )
            }
            empty="No rules yet."
          >
            {all.rules.map((r) => {
              const [first = 0, out = 0] = [r.rule_type_counts?.pinned, r.rule_type_counts?.exclude];
              return <Row key={r.ruleset_id} name={r.ruleset_id} says={some(r.rule_total_count, "rule")} more={[first && `${formatCount(first)} put something first`, out && `${formatCount(out)} ${out === 1 ? "leaves" : "leave"} something out`].filter(Boolean).join(", ")} open={() => open(`rules:${r.ruleset_id}`)} />;
            })}
          </Group>
          {all.reads && (
            <Group
              title="Suggestions while somebody types"
              says="Made from what people really search for, once a day. What only a few people typed is never suggested."
              empty="It needs an index that keeps what people search for, which is turned on where the index is."
            >
              {keeps.map((r) => (
                <Row key={r.index} name={r.index} says={r.suggests ? "On" : "Off"} more={r.suggests ? `Apps ask ${r.index}-suggestions` : ""} open={() => open(`typing:${r.index}`)} />
              ))}
            </Group>
          )}
          <Group title="Is a change better?" says="Before it goes out, with searches somebody rated, or with the people who use your app.">
            {can.contents && <Row name="Score a search" says="Out of 100" more="One way of searching, or a change against it" open={() => open("score")} />}
            <Row name="A/B tests" says={tests ? some(tests, "test") : "None yet"} more="What people click in each" open={() => open("tests")} />
          </Group>
          {!can.change && (
            <p>
              You can look at them. Changing them is for developers and admins. <AskAdmins environment={markOf(c)} />
            </p>
          )}
        </div>
      </div>
      {adding === "list" && <NewList taken={all.lists.map((s) => s.synonyms_set)} close={() => add("")} made={(name) => open(`set:${name}`)} />}
      {adding === "rule" && <RuleForm all={names} word={word} close={() => (used(), add(""))} saved={(name) => (used(), open(`rules:${name}`))} />}
    </div>
  );
}

function Group({ title, says, add, empty, children }: { title: string; says: string; add?: ReactNode; empty?: string; children: ReactNode }) {
  const none = Array.isArray(children) && !children.length;
  return (
    <section>
      <header>
        <div>
          <h2>{title}</h2>
          <p>{says}</p>
        </div>
        {add}
      </header>
      {none ? <p data-none="">{empty}</p> : <ul>{children}</ul>}
    </section>
  );
}

const Row = ({ name, says, more, open }: { name: string; says: string; more?: string; open: () => void }) => (
  <li>
    <button onClick={open}>
      <span>
        <strong>{name}</strong>
      </span>
      <span>{says}</span>
      <span>{more}</span>
      <ChevronRight />
    </button>
  </li>
);
