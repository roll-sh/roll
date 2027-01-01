import { useMemo, type ReactNode } from "react";
import { GitBranch } from "lucide-react";
import type { ServerlessDb } from "@/lib/serverless-api";
import { usePageAddress } from "../address";
import { ResourcePage } from "../head";
import { Outline } from "../outline";
import type { Action, KindPage, PageProps } from "../page";
import { Heard, Lost } from "../states";
import { Connect } from "./connect";
import { Deleted } from "./deleted";
import { databaseAhead, markOf, PageHere, restoringOf, useDatabase } from "./data";
import { Overview } from "./overview";
import { Past } from "./past-place";
import type { Product } from "./product";
import { Settings } from "./settings-place";
import { Sql, Tables } from "./sql";
import "../postgres/postgres.css";
import "../redis/redis.css";
import "../sql/sql.css";
import "./serverless.css";

/** The page of a roll sqlite or roll mysql database: `product` is what the two do differently. */
export function pageOf<Db extends ServerlessDb>(of: Product<Db>): KindPage {
  // What it's given is always one of its own.
  const product = of as unknown as Product;
  function Page({ card, can }: PageProps) {
    const { heard, page, lost } = useDatabase(product, card.ref, can);
    const { go } = usePageAddress();
    const actions: Action[] = useMemo(() => (page ? [{ id: "branch", name: "New branch", icon: GitBranch, letter: "b", needs: "change", run: () => (go({ place: "past" }), page.setDraft({})) }] : []), [page, go]);
    const deleted = heard.value && heard.value.deleted_ms !== null ? heard.value : undefined;
    const over = (place: ReactNode) => (
      <Heard of={heard} what="this database" waiting={<Outline />}>
        {() => (deleted ? <Deleted kind={product.kind} db={deleted} again={heard.again} /> : page ? place : <Outline />)}
      </Heard>
    );
    const says = page?.doing[page.db.id]?.says ?? (page && !deleted ? restoringOf(page.db) : "");
    const n = page ? page.all.length - 1 : 0;
    return (
      <PageHere value={deleted ? null : page}>
        <ResourcePage
          name={heard.value?.name}
          sub={page ? product.name + (n ? ` · ${n === 1 ? "1 branch" : `${n} branches`}` : "") : undefined}
          where={page && !deleted ? product.address(page.db) : undefined}
          // There's no on or off to show: it's there when somebody asks.
          state={page || deleted ? says : undefined}
          tone={says ? "busy" : undefined}
          environment={page ? markOf(page.db) : undefined}
          actions={deleted ? [] : actions}
          main={page && !deleted && <Connect />}
          notice={lost && page && <Lost clear={() => go({ branch: null }, true)}>{`This database has no such branch. This is ${page.root.name}.`}</Lost>}
          places={{ overview: over(<Overview />), tables: over(<Tables />), sql: over(<Sql />), past: over(<Past />), settings: over(<Settings />) }}
        />
      </PageHere>
    );
  }
  return { Page, before: (ref) => databaseAhead(product, ref) };
}
