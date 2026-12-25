import { Activity, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ArrowUpRight, ChevronDown } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import type { BrowseFilter, TemplateTable, TemplateTables } from "@/lib/apps-api";
import { appsApi } from "@/lib/apps-api";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { useKnown } from "@/lib/known";
import { callQuiet } from "@/lib/roll-api";
import { useWorkspace } from "@/lib/workspace-store";
import { AskAdmins } from "../people";
import { Button, Heard, Lost, Say } from "../states";
import type { Desk } from "./desk";
import { Environments } from "./parts";
import { keyOf, WORDS } from "./stored";
import { StoredList } from "./stored-list";
import { isUp, NotUp } from "./stored-parts";
import { StoredQueries } from "./stored-queries";
import { StoredRows } from "./stored-rows";
import "../nosql/nosql.css";
import "../nosql/tables.css";
import "../nosql/cql.css";
import "./stored.css";

/** What a database made from a template holds: names and how much first, rows for whoever asks and may. */
export function Data({ desk }: { desk: Desk }) {
  return <Stored key={desk.app.at} desk={desk} />;
}

function Stored({ desk }: { desk: Desk }) {
  const { app, asked, go, rights } = desk;
  const template = app.service.value!.template!;
  const words = WORDS[template];
  const up = isUp(desk);
  const asleep = !!app.env.value?.active && !app.env.value.paused && (app.env.value.state === "stopped" || app.env.value.state === "suspended");
  // Reading them would wake it, so it's asked while it runs, and once: names don't change by the minute.
  const tables = useKnown<TemplateTables>(app.at && `${app.at}/template/tables`, { still: !up, read: () => callQuiet(`${app.at}/template/tables`) });
  const all = tables.value?.tables;
  /** Whose rows somebody asked for, and which of them. Never in the address, which would carry what they looked for. */
  const [looked, look] = useState<Readonly<Record<string, readonly BrowseFilter[]>>>({});
  const [handed, hand] = useState<{ text: string } | null>(null);
  const writes = rights.values && template !== "rabbitmq";
  const inQueries = writes && asked.view === "queries";
  const been = useRef(false);
  been.current ||= inQueries;

  const open = (t: TemplateTable, filters?: readonly BrowseFilter[]) => {
    look((was) => ({ ...was, [keyOf(t)]: filters ?? was[keyOf(t)] ?? [] }));
    go({ table: keyOf(t), sort: null, show: null });
  };
  const again = async () => {
    if (await confirmAction(`Deploy ${app.service.value!.name} again? It restarts, so what uses it waits a moment.`, { action: "Deploy it" })) desk.press({ do: "again" });
  };
  const which = (
    <>
      <Environments desk={desk} />
      {writes && (
        <div className="ns-two sd-two" role="group" aria-label="Show">
          <button type="button" aria-pressed={!inQueries} onClick={() => go({ view: null, query: null })}>
            {words.all}
          </button>
          <button type="button" aria-pressed={inQueries} onClick={() => go({ view: "queries", table: null, sort: null, show: null })}>
            Queries
          </button>
        </div>
      )}
    </>
  );
  const shell = (children: React.ReactNode) => (
    <>
      <div className="ns-bar">{which}</div>
      {children}
    </>
  );
  const list = () => {
    if (!all && !up) return shell(<NotUp desk={desk} what={`Its ${words.all.toLowerCase()}`} />);
    // Its account that only reads is made as it's deployed: one from before has none.
    if (!tables.value && /roll_read/.test(tables.error?.message ?? ""))
      return shell(
        <Say title="Deploy it once more" action={rights.deploy && <Button data-main="" disabled={!!app.acting} onClick={() => void again()}>Deploy it</Button>}>
          {`roll reads it with an account that can only read, and the next deploy makes that account.`}
        </Say>,
      );
    if (!tables.value) return shell(<Heard of={tables} what={`its ${words.all.toLowerCase()}`}>{() => null}</Heard>);
    const table = rights.values && template !== "rabbitmq" ? all!.find((t) => keyOf(t) === asked.table) : undefined;
    if (table)
      return (
        <StoredRows
          key={keyOf(table)}
          desk={desk}
          template={template}
          table={table}
          tables={all!}
          cut={tables.value.cut}
          looked={looked[keyOf(table)]}
          look={(filters) => look((was) => ({ ...was, [keyOf(table)]: filters }))}
          open={open}
          write={(text) => {
            hand({ text });
            go({ view: "queries", table: null, sort: null, show: null });
          }}
          before={<Environments desk={desk} />}
        />
      );
    return shell(
      <>
        {asked.table && <Lost clear={() => go({ table: null, sort: null, show: null }, true)}>{rights.values && writes ? `It has no such ${words.one}. These are the ones it has.` : <>You can&apos;t open one. <AskAdmins environment={{ name: app.name }} /></>}</Lost>}
        {all!.length ? (
          <>
            <StoredList template={template} tables={all!} pick={writes ? (t) => open(t) : undefined} />
            <footer className="sd-foot">
              {tables.value.cut && <p>{`These are the first ${formatCount(all!.length)}. A query reads the others too.`}</p>}
              {template === "rabbitmq" ? (
                <p>RabbitMQ takes a message out of its queue to show it, so none are shown here.</p>
              ) : (
                !rights.values && (
                  <p>
                    You can&apos;t open what&apos;s in them. <AskAdmins environment={{ name: app.name }} />
                  </p>
                )
              )}
            </footer>
          </>
        ) : (
          <Say title={`No ${words.all.toLowerCase()} yet`}>{template === "rabbitmq" ? "They show up here once an app that's linked to it makes one." : "They show up here once an app that's linked to it, or a migration, makes them."}</Say>
        )}
      </>,
    );
  };
  return (
    <>
      <Activity mode={inQueries ? "hidden" : "visible"}>
        <div className="ns-place">{list()}</div>
      </Activity>
      {been.current && (
        <Activity mode={inQueries ? "visible" : "hidden"}>
          <div className="ns-place">
            <StoredQueries desk={desk} dialect={template === "mongodb" ? "mongodb" : "mysql"} source={undefined} tables={all} wakes={!all && asleep && rights.deploy ? { says: `${app.service.value!.name} is asleep. Showing them wakes it.`, run: async () => void (await desk.act.wake()) } : undefined} handed={handed} before={which} />
          </div>
        </Activity>
      )}
    </>
  );
}

/** The databases of roll's own a service is linked to, each with the environment's own copy where it has one. */
export function linkedTo({ app }: Desk) {
  return (app.service.value?.links ?? []).filter((l) => l.kind === "postgres").map((l) => ({ ref: l.ref, branch: app.env.value?.data?.branches.find((b) => b.kind === "postgres" && b.ref === l.ref)?.name }));
}

/** Queries on the Postgres a service is linked to. Its tables have a page of their own. */
export function Queries({ desk }: { desk: Desk }) {
  const { asked } = desk;
  const all = linkedTo(desk);
  const one = all.find((l) => l.ref === asked.on) ?? all[0];
  return one ? <OnPostgres key={`${desk.app.at}/${one.ref}`} desk={desk} all={all} one={one} /> : null;
}
function OnPostgres({ desk, all, one }: { desk: Desk; all: ReturnType<typeof linkedTo>; one: ReturnType<typeof linkedTo>[number] }) {
  const { app, go, open, project } = desk;
  const { inventory } = useWorkspace();
  const source = `pg:${one.ref}` as const;
  const [tables, set] = useState<readonly TemplateTable[]>();
  const called = (ref: string) => inventory.get(`postgres:${ref}`)?.name ?? "Postgres";
  const read = useCallback(() => appsApi.templateTables(app.id, app.name, source).then((t) => set(t.tables)), [app.id, app.name, source]);
  // Only the branch it has by itself says whether it's awake. Asleep or not known, asking is for a press.
  const state = one.branch ? undefined : inventory.get(`postgres:${one.ref}`)?.state;
  const awake = state === "online";
  useEffect(() => {
    if (awake) read().catch(() => {});
  }, [awake, read]);
  const placed = useMemo(() => project.resources.some((r) => r.kind === "postgres" && r.ref === one.ref), [project.resources, one.ref]);
  return (
    <div className="ns-place">
      <StoredQueries
        desk={desk}
        dialect="postgres"
        source={source}
        tables={tables}
        // It's awake now, so asking for its names wakes nothing.
        ran={() => void (tables || read().catch(() => {}))}
        wakes={tables || awake ? undefined : { says: state === "idle" ? `${called(one.ref)} is asleep. Showing them wakes it.` : `If ${called(one.ref)} is asleep, showing them wakes it.`, run: read }}
        of={
          <>
            <Environments desk={desk} />
            {all.length > 1 ? (
              <Menu>
                <MenuTrigger className="rp-place">
                  <span>on {called(one.ref)}</span>
                  <ChevronDown />
                </MenuTrigger>
                <MenuPopup align="start">
                  {all.map((l) => (
                    <MenuItem key={l.ref} onClick={() => go({ on: l.ref, query: null })}>
                      {called(l.ref)}
                    </MenuItem>
                  ))}
                </MenuPopup>
              </Menu>
            ) : null}
            {placed && (
              <button type="button" className="rp-place" title={`Open ${called(one.ref)}`} aria-label={all.length > 1 ? `Open ${called(one.ref)}` : undefined} onClick={() => open(`postgres:${one.ref}`, { place: "tables" })}>
                {all.length === 1 && <span>{`on ${called(one.ref)}${one.branch ? `, ${one.branch}` : ""}`}</span>}
                <ArrowUpRight />
              </button>
            )}
          </>
        }
      />
    </div>
  );
}
