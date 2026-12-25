import { useContext, useMemo, type ReactNode } from "react";
import { GitBranch, Moon, Power } from "lucide-react";
import { UNCHECKED } from "@/lib/look";
import { DIALECT_LABEL } from "@/lib/nosql-databases";
import { asksFor, usePageAddress } from "../address";
import { ResourcePage } from "../head";
import { OpenCard } from "../open";
import { Outline } from "../outline";
import type { Action, KindPage, PageProps } from "../page";
import { useNumbers } from "../numbers";
import { Heard, Lost } from "../states";
import { Activity } from "./activity-place";
import { Backups } from "./backups-place";
import { Branches } from "./branches-place";
import { Closed } from "./closed";
import { Connect } from "./connect";
import { Cql } from "./cql-place";
import { calledIn, databaseAhead, NosqlHere, pathOf, rightsOf, useBranches, useDatabase } from "./data";
import { Imports } from "./imports-place";
import { lookOf } from "./look";
import { Overview } from "./overview";
import { Settings } from "./settings-place";
import { Tables } from "./tables-place";
import "./nosql.css";

function Page({ card }: PageProps) {
  const heard = useDatabase(card.ref);
  const { asked, go } = usePageAddress();
  const page = useBranches(heard.value, heard.again);
  const db = page?.db;
  const doing = db && page.doing[db.id]?.says;
  const opened = useContext(OpenCard);
  const here = useMemo(() => opened && { ...opened, can: rightsOf(opened.can, db) }, [opened, db?.protected]);
  const lately = useNumbers(db?.state === "running" ? pathOf(db.id) : null, { range: "1h" });
  const look = db?.state === "running" && lately.value ? lookOf(lately.value) : undefined;

  const actions: Action[] = useMemo(() => {
    if (!page) return [];
    const { db: d } = page;
    if (d.state === "closed") return [];
    return [
      { id: "branch", name: "New branch", icon: GitBranch, letter: "b", needs: "change", run: () => (page.setDraft({ from: d }), go({ place: "branches" })) },
      d.state === "idle"
        ? { id: "wake", name: `Wake ${calledIn(page.all, d)}`, icon: Power, run: () => void page.wake(d) }
        : { id: "sleep", name: `Put ${calledIn(page.all, d)} to sleep`, icon: Moon, needs: "change", run: () => void page.sleep(d) },
    ];
  }, [page, go]);

  const over = (place: ReactNode) => (
    <Heard of={heard} what="this database" waiting={<Outline />}>
      {() => page && place}
    </Heard>
  );
  const closed = db?.state === "closed";
  const open = (place: ReactNode) => over(closed ? <Closed /> : place);
  return (
    <OpenCard.Provider value={here}>
      <NosqlHere value={page}>
        <ResourcePage
          name={page?.root.name}
          sub={page ? `${DIALECT_LABEL[page.root.dialect]} · ${page.all.length === 1 ? "1 branch" : `${page.all.length} branches`}` : undefined}
          state={db ? (doing ?? look?.says ?? (closed ? "Closed" : db.state !== "running" ? "Asleep" : lately.error ? UNCHECKED : "Running")) : undefined}
          tone={db ? (doing ? "busy" : closed ? "bad" : (look?.tone ?? "quiet")) : undefined}
          actions={actions}
          main={page && !closed && <Connect />}
          notice={asked.branch && page && !asksFor(asked)(page.db) && asked.branch !== "main" && <Lost clear={() => go({ branch: null }, true)}>{`This database has no such branch. This is ${calledIn(page.all, page.root)}.`}</Lost>}
          places={{ overview: open(<Overview />), tables: open(<Tables />), cql: open(<Cql />), branches: over(<Branches />), backups: open(<Backups />), activity: open(<Activity />), imports: open(<Imports />), settings: over(<Settings />) }}
        />
      </NosqlHere>
    </OpenCard.Provider>
  );
}

export default { Page, before: databaseAhead } satisfies KindPage;
