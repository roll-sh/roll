import { useMemo, useState, type ReactNode } from "react";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { JsonText } from "@/components/search/json-view";
import { formatCount } from "@/lib/format-count";
import { call, formatBytes } from "@/lib/roll-api";
import { ANALYTICS_SETTING, type SearchAnalytics } from "@/lib/search-analytics";
import { searchApi } from "@/lib/search-api";
import { formatJson } from "@/lib/search-docs";
import { CopyButton } from "../copy";
import { AskAdmins } from "../people";
import { Folded } from "../settings";
import { dateAt } from "../trace";
import { engine, madePath, markOf, typedPath, useMade, useSearch, why } from "./data";
import { documents } from "./index-list";
import { indexInWords, inWords } from "./field-words";
import { Long } from "./long";
import type { Held } from "./indexes";
import type { Made } from "./made";
import { listsOf, lostWith, suggestionsOf } from "./searches-kept";
import { StreamKeeps } from "./stream-keeps";

/** Fields drawn at once. The rest are found by typing. */
const DRAWN = 400;
type Fact = [name: string, value: ReactNode, title?: string];
const line = ([name, value, title]: Fact) =>
  value !== undefined &&
  value !== "" && (
    <div key={name} title={title}>
      <dt>{name}</dt>
      <dd>{value}</dd>
    </div>
  );

/** What an index is made of and what it takes: fields, sizes, how it's kept. None of its documents. */
export function IndexMade({ of: h, made, text, again, tries }: { of: Held; made: Made; text: string; /** Reads the list of indexes anew. */ again: () => Promise<void>; /** Tries a text in a field, where that can be done. */ tries?: (field: string) => (() => void) | undefined }) {
  const { cluster: c, can } = useSearch();
  const mine = useMade(c, h.name);
  const [busy, work] = useState("");
  const [wrong, say] = useState<{ at: string; why: string }>();
  const [keeps, show] = useState<boolean>();
  const sum = (key: "deleted_docs" | "primaries") => h.parts.reduce((n, p) => n + (p[key] ?? 0), 0);
  const set = async (at: string, settings: Record<string, unknown>) => {
    work(at);
    say(undefined);
    try {
      await engine("PUT", `${madePath(c.id, h.name)}/settings`, settings);
      await Promise.all([mine.again(), again()]);
    } catch (e) {
      say({ at, why: why(e) });
    }
    work("");
  };
  /** The server deletes the searches and all that was made from them as soon as it's switched off. */
  const stops = async () => {
    work("keeps");
    const known = <T,>(p: Promise<T>) => p.catch(() => undefined);
    const [typed, lists, indexes] = await Promise.all([
      // A search in a data stream counts in each of its indexes, so theirs can't be added up.
      h.stream ? undefined : known(call<SearchAnalytics>("GET", typedPath(c.id, "30d", h.name))),
      known(searchApi.judgmentLists(c.id)),
      known(searchApi.indices(c.id)),
    ]);
    work("");
    const lost = lostWith({ searches: typed?.totals.searches, suggestions: indexes && suggestionsOf(indexes, made.names), lists: lists && listsOf(lists.lists, made.names) });
    return confirmAction(`Stop keeping what people search for in ${h.name}? ${lost}`, { action: "Stop and delete", danger: true });
  };
  const facts: Fact[] = [
    ["Stored", formatBytes(h.bytes)],
    ["Documents", formatCount(h.docs)],
    ["Deleted, still stored", sum("deleted_docs") ? formatCount(sum("deleted_docs")) : undefined, "Their room is freed as its files are joined, which happens by itself"],
    ["Also called", made.aliases.join(", "), "Its aliases: an app that asks for one of these gets this index"],
    ["Made", !h.stream && made.created ? dateAt(made.created) : undefined],
  ];
  const deep: Fact[] = [
    ["Health", h.health.replace(/^./, (l) => l.toUpperCase())],
    ["Parts", sum("primaries") || undefined, "Primary shards"],
    ["Copies of each", formatCount(made.copies), "Replicas"],
    ["Found after a write", made.refresh === "-1" ? "Only once refreshed" : made.refresh ?? "1s", "index.refresh_interval"],
    ["Policy", made.policy],
    ["Written to now", h.stream ? made.names.at(-1) : undefined],
    ["Id", made.uuid],
  ];
  const kept = keeps ?? made.keeps;
  return (
    <div className="ns-made se-made">
      <div>
        <Health of={h} fix={can.change && !h.stream && made.copies > 0 ? () => void set("health", { "index.number_of_replicas": 0 }) : undefined} busy={busy === "health"} wrong={wrong?.at === "health" ? wrong.why : undefined} />
        <Fields of={made} tries={tries} />
      </div>
      <aside>
        <dl>{facts.map(line)}</dl>
        {!h.system && (
          <div className="se-keeps">
            <label>
              <span>
                Keep what people search for
                <small>Shows what they look for and don&apos;t find</small>
              </span>
              <Switch
                size="sm"
                checked={kept}
                disabled={!can.change || busy === "keeps"}
                onCheckedChange={async (to) => {
                  if (!to && !(await stops())) return;
                  show(to);
                  await set("keeps", { [ANALYTICS_SETTING]: to || null });
                  show(undefined);
                }}
              />
            </label>
            {wrong?.at === "keeps" && <p role="alert">{wrong.why}</p>}
          </div>
        )}
        {h.stream && can.manage && can.contents && (
          <Folded title="How long it's kept">
            <StreamKeeps name={h.name} />
          </Folded>
        )}
        <Folded title="How it's stored">
          <dl>{deep.map(line)}</dl>
        </Folded>
        {h.stream && (
          <Folded title="Its indexes" says={formatCount(h.parts.length)}>
            <dl>
              {[...h.parts].reverse().slice(0, 100).map((p) => (
                <div key={p.index} title={`${p.index}\n${documents(p.docs ?? 0)}`}>
                  <dt>{p.index.replace(`.ds-${h.name}-`, "")}</dt>
                  <dd>{formatBytes(p.size_bytes ?? 0)}</dd>
                </div>
              ))}
            </dl>
          </Folded>
        )}
        <Folded title="As JSON">
          <Json text={text} />
        </Folded>
        {!can.contents && (
          <p className="ns-why">
            Its documents are for people who may open what&apos;s stored. <AskAdmins environment={markOf(c)} />
          </p>
        )}
      </aside>
    </div>
  );
}

export function Json({ text }: { text: string }) {
  const pretty = useMemo(() => formatJson(text), [text]);
  return (
    <div className="ns-code">
      <pre>
        <Long text={pretty}>{(shown) => <JsonText text={shown} />}</Long>
      </pre>
      <div>
        <CopyButton text={pretty} label="Copy" />
      </div>
    </div>
  );
}

/** Why it isn't green, and what helps. Nothing when it is. */
function Health({ of: h, fix, busy, wrong }: { of: Held; fix?: () => void; busy: boolean; wrong?: string }) {
  if (h.closed)
    return (
      <p className="se-health">
        <strong>It&apos;s closed.</strong> Nothing in it is found and nothing can be written until somebody opens it again with a client.
      </p>
    );
  if (h.health === "green") return null;
  if (h.health === "red")
    return (
      <p className="se-health" data-bad="">
        <strong>It&apos;s red.</strong> A part of it can&apos;t be read right now, so searches leave out what&apos;s in that part.
      </p>
    );
  return (
    <div className="se-health">
      <p>
        <strong>It&apos;s yellow, and nothing is at risk.</strong> It asks for a second copy on another machine, and a cluster on roll runs on one. What&apos;s in it is stored safely without that copy.
        {h.stream && " Its template asks for the copy."}
      </p>
      {fix && (
        <button className="rp-button" disabled={busy} onClick={fix}>
          {busy ? "Changing it" : "Stop asking for a copy"}
        </button>
      )}
      {wrong && <p role="alert">{wrong}</p>}
    </div>
  );
}

function Says({ of: r, tries }: { of: Made["rows"][number]; tries?: () => void }) {
  const says = [r.runtime && "worked out while searching", r.multi && r.type === "keyword" && "the same, for exact matches and order", ...r.notes.map(inWords)].filter(Boolean).join(", ");
  if (!tries) return <span title={r.notes.join(", ")}>{says}</span>;
  return (
    <button className="se-tries" title={r.notes.join(", ")} aria-label={`Try a text in ${r.name}`} onClick={tries}>
      <span>{says}</span>
      <span>Try a text</span>
    </button>
  );
}

function Fields({ of: made, tries }: { of: Made; tries?: (field: string) => (() => void) | undefined }) {
  const [term, find] = useState("");
  const has = term.trim().toLowerCase();
  const found = has ? made.rows.filter((r) => r.name.toLowerCase().includes(has) || r.type.includes(has)) : made.rows;
  if (!made.rows.length) return <p className="ns-comment">No fields yet. The first document makes them.</p>;
  return (
    <>
      {made.rows.length > 12 && (
        <input className="ls-text se-which-field" data-words="" aria-label="Find a field" placeholder={`Find one of ${formatCount(made.rows.length)} fields`} value={term} onChange={(e) => find(e.target.value)} />
      )}
      <table>
        <thead>
          <tr>
            <th scope="col">Field</th>
            <th scope="col">Type</th>
            <th scope="col">
              <span className="sr-only">Details</span>
            </th>
          </tr>
        </thead>
        <tbody>
          {found.slice(0, DRAWN).map((r) => (
            <tr key={(r.runtime ? "runtime " : "") + r.name} data-other={r.multi || undefined}>
              <td title={r.name} style={has ? undefined : { paddingLeft: r.depth * 16 }}>
                {has || !r.depth ? r.name : r.name.slice(r.name.lastIndexOf(".") + 1)}
              </td>
              <td>
                <code>{r.type}</code>
              </td>
              <td>
                <Says of={r} tries={r.runtime ? undefined : tries?.(r.name)} />
              </td>
            </tr>
          ))}
        </tbody>
      </table>
      {found.length > DRAWN && <p className="ns-comment">{`${formatCount(found.length - DRAWN)} more. Type a part of a name to find them.`}</p>}
      {!found.length && <p className="ns-comment">No field has that name</p>}
      {made.notes.length > 0 && !has && <p className="ns-comment">{made.notes.map((n) => <span key={n} title={n}>{indexInWords(n)}. </span>)}</p>}
    </>
  );
}
