import { useMemo, type ReactNode } from "react";
import { GitBranch, Moon, Power } from "lucide-react";
import { asksFor, usePageAddress } from "../address";
import { ResourcePage } from "../head";
import { Outline } from "../outline";
import type { Action, KindPage, PageProps } from "../page";
import { money } from "../spend";
import { Heard, Lost } from "../states";
import { Backups } from "./backups-place";
import { Branches } from "./branches-place";
import { Connect } from "./connect";
import { Console } from "./console-place";
import { calledIn, clusterAhead, markOf, SearchHere, useBranches, useCluster } from "./data";
import { Discover } from "./discover-place";
import { Indexes } from "./indexes-place";
import { Overview } from "./overview";
import { Searches } from "./searches-place";
import { Settings } from "./settings-place";
import { SlowSearches } from "./slow-place";
import { Tools } from "./tools-place";
import { searchLook, stoppedDelete } from "@/lib/search-clusters";
import "../nosql/nosql.css";
import "./search.css";

export const ENGINE = { elasticsearch: "Elasticsearch", opensearch: "OpenSearch" } as const;

function Page({ card, can }: PageProps) {
  const heard = useCluster(card.ref);
  const { asked, go } = usePageAddress();
  const page = useBranches(heard.value, heard.again, can);
  const c = page?.cluster;
  const doing = c && page.doing[c.id]?.says;
  const stopped = c && stoppedDelete(c);

  const actions: Action[] = useMemo(() => {
    if (!page) return [];
    const { cluster: c, all } = page;
    return [
      { id: "branch", name: "New branch", icon: GitBranch, letter: "b", needs: "change", run: () => (page.setDraft({ from: c }), go({ place: "branches" })) },
      ...(c.spend_capped_at ? [] : [c.status.state === "asleep"
        ? { id: "wake", name: `Wake ${calledIn(all, c)}`, icon: Power, run: () => void page.wake(c) }
        : { id: "sleep", name: `Put ${calledIn(all, c)} to sleep`, icon: Moon, needs: "change", run: () => void page.sleep(c) } as const]),
    ];
  }, [page, go]);

  const over = (place: ReactNode) => (
    <Heard of={heard} what="this cluster" waiting={<Outline />}>
      {() => page && place}
    </Heard>
  );
  return (
    <SearchHere value={page}>
      <ResourcePage
        name={page?.root.name}
        sub={page ? `${ENGINE[page.root.flavor]} · ${page.all.length === 1 ? "1 branch" : `${page.all.length} branches`}` : undefined}
        state={c && (doing && !c.spend_capped_at ? doing : searchLook(c).says)}
        tone={c && (doing && !c.spend_capped_at ? "busy" : searchLook(c).tone)}
        environment={c && markOf(c)}
        actions={actions}
        main={page && <Connect />}
        notice={
          asked.branch && page && !asksFor(asked)(page.cluster) && asked.branch !== "main" ? (
            <Lost clear={() => go({ branch: null }, true)}>{`This cluster has no such branch. This is ${calledIn(page.all, page.root)}.`}</Lost>
          ) : (
            c?.spend_capped_at ? (
              <p className="rp-note se-capped" role="status">
                {`It reached its limit of ${money(c.spend_cap_usd ?? 0)} a month, so it answers nothing until next month or until the limit is raised.`}
                {page?.can.manage && asked.place !== "settings" && (
                  <button type="button"onClick={() => go({ place: "settings", item: "limits" })}>
                    Raise it
                  </button>
                )}
              </p>
            ) : (
              stopped && (
                <p className="rp-note se-back" role="status">
                  {`Its ${stopped}`}
                  {page?.can.manage && asked.place !== "settings" && (
                    <button type="button" onClick={() => go({ place: "settings", item: "delete" })}>
                      Delete it
                    </button>
                  )}
                </p>
              )
            )
          )
        }
        places={{ overview: over(<Overview />), indexes: over(<Indexes />), console: over(<Console />), branches: over(<Branches />), discover: over(<Discover />), searches: over(<Searches />), slow: over(<SlowSearches />), tools: over(<Tools />), backups: over(<Backups />), settings: over(<Settings />) }}
      />
    </SearchHere>
  );
}

export default { Page, before: clusterAhead } satisfies KindPage;
