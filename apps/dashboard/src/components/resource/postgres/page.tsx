import { useMemo, type ReactNode } from "react";
import { GitBranch, Moon, Power } from "lucide-react";
import { asksFor, usePageAddress } from "../address";
import { ResourcePage } from "../head";
import { useOpenCard } from "../open";
import { Outline } from "../outline";
import type { Action, KindPage, PageProps } from "../page";
import { Heard, Lost } from "../states";
import { Advice } from "./advice-place";
import { Backups } from "./backups-place";
import { Branches } from "./branches-place";
import { Connect } from "./connect";
import { DatabaseHere, databaseAhead, notBack, useBranches, useDatabase } from "./data";
import { servicesOf } from "./holders";
import { Overview } from "./overview";
import { Queries } from "./queries-place";
import { Settings } from "./settings-place";
import { Sql } from "./sql-place";
import { Tables } from "./tables-place";
import "./postgres.css";
import "./tables.css";

const STATE = { running: "Running", suspended: "Asleep", starting: "Waking" } as const;
const TONE = { running: "good", suspended: "quiet", starting: "busy" } as const;

function Page({ card }: PageProps) {
  const heard = useDatabase(card.ref);
  const { asked, go } = usePageAddress();
  const { usedBy, project } = useOpenCard();
  const page = useBranches(card.ref, heard.value, heard.again, { usedBy, services: servicesOf(project) });
  const branch = page?.branch;
  const endpoint = branch?.endpoint;
  const does = branch && page.doing[branch.id]?.says;
  const stuck = branch && !does && notBack(page.db, branch);

  const actions: Action[] = useMemo(() => {
    if (!page) return [];
    const { branch: b } = page;
    // Where it's named: in either of the two that show them.
    const named = () => asked.place && asked.place !== "branches" && go({ place: "branches" });
    return [
      { id: "branch", name: "New branch", icon: GitBranch, letter: "b", needs: "change", run: () => (named(), page.setDraft({ from: b })) },
      ...(b.endpoint
        ? b.endpoint.state === "suspended"
          ? [{ id: "wake", name: `Wake ${b.name}`, icon: Power, needs: "change", run: () => void page.wake(b) } as const]
          : [{ id: "sleep", name: `Put ${b.name} to sleep`, icon: Moon, needs: "change", run: () => void page.sleep(b) } as const]
        : []),
    ];
  }, [page, asked.place, go]);

  const over = (place: ReactNode) => (
    <Heard of={heard} what="this database" waiting={<Outline />}>
      {() => page && place}
    </Heard>
  );
  return (
    <DatabaseHere value={page}>
      <ResourcePage
        name={page?.db.name}
        sub={page ? `Postgres ${page.db.pg_version} · ${page.db.branches.length === 1 ? "1 branch" : `${page.db.branches.length} branches`}` : undefined}
        state={does ?? (stuck ? "Didn't start" : endpoint ? STATE[endpoint.state] : undefined)}
        tone={does ? "busy" : stuck ? "bad" : endpoint ? TONE[endpoint.state] : undefined}
        onState={stuck ? () => go({ place: "backups" }) : undefined}
        actions={actions}
        main={page && <Connect />}
        notice={
          asked.branch &&
          page &&
          !asksFor(asked)(page.branch) && <Lost clear={() => go({ branch: null }, true)}>{`This database has no such branch. This is ${page.main.name}.`}</Lost>
        }
        places={{ overview: over(<Overview />), branches: over(<Branches />), queries: over(<Queries />), advice: over(<Advice />), tables: over(<Tables />), sql: over(<Sql />), backups: over(<Backups />), settings: over(<Settings />) }}
      />
    </DatabaseHere>
  );
}

export default { Page, before: databaseAhead } satisfies KindPage;
