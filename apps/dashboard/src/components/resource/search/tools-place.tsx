import { lazy, Suspense, type ComponentType } from "react";
import { ChevronRight } from "lucide-react";
import type { SearchCluster } from "@/lib/search-api";
import { PlaceTitle, PlaceTools } from "../named";
import { usePageAddress } from "../address";
import { AskAdmins } from "../people";
import { Lost, Say } from "../states";
import { Asleep } from "./asleep";
import { BranchMenu } from "./branch-menu";
import { markOf, useSearch } from "./data";
import { Which } from "./which";
import "../nosql/tables.css";
import "./indexes.css";
import "./tools.css";

type OfIndex = { index?: string; visit: (index: string) => void; /** Where models are set up, for whoever may. */ models?: () => void };
type Tool = {
  id: string;
  name: string;
  says: string;
  /** Only this engine has it. */
  only?: SearchCluster["flavor"];
  Own: ComponentType<OfIndex>;
  /** Not only for admins. */
  all?: true;
  /** Also for who may change the cluster. */
  developers?: true;
  /** The keys of the address that name one of what it's about. */
  parts?: readonly string[];
};

/** Each is loaded when it's opened. */
const TOOLS: readonly (readonly [string, readonly Tool[]])[] = [
  [
    "Filling it",
    [
      { id: "connectors", name: "Connectors", says: "Fill an index from a database, a stream, a website or a bucket, and keep it up to date", only: "elasticsearch", developers: true, parts: ["connector"], Own: lazy(() => import("./connectors-place")) },
      { id: "pipelines", name: "Pipelines", says: "Change documents on their way in, like taking a log line apart or leaving a field out", parts: ["pipeline"], Own: lazy(() => import("./pipelines-place")) },
      { id: "models", name: "Models", says: "Add an AI model, so searches also find what means the same, and questions get answered", only: "elasticsearch", Own: lazy(() => import("./models-place")) },
    ],
  ],
  [
    "Trying it",
    [
      { id: "compare", name: "Compare", says: "Search in two ways side by side, to see which one finds the better results", all: true, Own: lazy(() => import("./compare-place").then((m) => ({ default: m.Compare }))) },
      { id: "chat", name: "Ask it", says: "Ask questions in your own words, and get answers from the documents in an index", only: "elasticsearch", Own: lazy(() => import("./ask-place")) },
    ],
  ],
  [
    "Looking after it",
    [
      { id: "watches", name: "Watcher", says: "Get a message when something happens, such as too many errors or no new documents", only: "elasticsearch", parts: ["watch"], Own: lazy(() => import("./watches-place")) },
      { id: "snapshots", name: "Snapshots", says: "Keep copies of indexes in a bucket of your own, by hand or on a schedule, and bring them back", parts: ["snapshot", "schedule", "bucket"], Own: lazy(() => import("./snapshots-place")) },
    ],
  ],
];

/** What the engine has besides. Most go through its own requests, which only admins may send. All wake it. */
export function Tools() {
  const { cluster: c, can } = useSearch();
  const { asked, go } = usePageAddress();
  const groups = TOOLS.map(([name, all]) => [name, all.filter((t) => (!t.only || t.only === c.flavor) && (t.all || (t.developers && can.change) || can.manage))] as const).filter(([, all]) => all.length);
  const one = groups.flatMap(([, all]) => all).find((t) => t.id === asked.item);
  // A link to one that isn't for them, or not of this engine.
  const kept = !one && TOOLS.flatMap(([, all]) => all).find((t) => t.id === asked.item);
  const may = can.contents;
  const keys = one?.parts ?? [];
  const part = keys.length > 0 && (keys.map((k) => asked[k]).find(Boolean) ?? (asked.make && "New"));
  const none = { index: null, make: null, ...Object.fromEntries(keys.map((k) => [k, null])) };
  return (
    <div className="ns-place">
      <PlaceTools
        of={
          <>
            <BranchMenu />
            {one && may && asked.index && <Which one view={asked.index} visit={(index) => go({ index })} />}
          </>
        }
      />
      {one && may && (
        <PlaceTitle back={() => go({ item: null, ...none })} through={part ? [{ name: one.name, run: () => go(none) }] : []}>
          {part ? (asked.snapshot === part ? part.slice(part.indexOf("/") + 1) : part) : one.name}
        </PlaceTitle>
      )}
      {may && kept && (
        <Lost clear={() => go({ item: null, ...none, pipeline: null }, true)}>
          {kept.only && kept.only !== c.flavor ? (
            `${kept.name} is only in Elasticsearch, and this one is OpenSearch.`
          ) : (
            <>
              You can&apos;t open {kept.name}. <AskAdmins environment={markOf(c)} />
            </>
          )}
        </Lost>
      )}
      {!may ? (
        <Say title="These show what's stored">
          They&apos;re for people who may open documents. <AskAdmins environment={markOf(c)} />
        </Say>
      ) : !one ? (
        <div className="se-tools">
          {groups.map(([name, all]) => (
            <section key={name}>
              <h2>{name}</h2>
              {all.map((t) => (
                <button key={t.id} onClick={() => go({ item: t.id })}>
                  <strong>{t.name}</strong>
                  <span>{t.says}</span>
                  <ChevronRight />
                </button>
              ))}
            </section>
          ))}
        </div>
      ) : c.status.state !== "loaded" ? (
        <Asleep>{`${one.name} can be used while it's awake.`}</Asleep>
      ) : (
        <Suspense fallback={null}>
          <one.Own key={`${one.id}:${c.id}`} index={asked.index} visit={(index) => go({ index })} models={can.manage ? () => go({ item: "models", index: null }) : undefined} />
        </Suspense>
      )}
    </div>
  );
}
