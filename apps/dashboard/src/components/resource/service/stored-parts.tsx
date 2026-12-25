import { useMemo, useState, type ReactNode } from "react";
import { Copy, Download, Power } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import { appsApi, type QueryAsk } from "@/lib/apps-api";
import { copyOrSay, noticeFailed } from "@/lib/notice";
import { Beside } from "../beside";
import type { GridRow } from "../grid";
import { AskAdmins } from "../people";
import { Button, Say } from "../states";
import { goingOn } from "./backups-model";
import type { Desk } from "./desk";
import { save } from "./save-file";
import { laidOut } from "./stored";
import { envName } from "./words";

/** Why nothing can be read of it now, and what changes that. Nothing here wakes it by itself. */
export function NotUp({ desk, what }: { desk: Desk; /** As in "Its tables". */ what: string }) {
  const { app, act, rights, press } = desk;
  const env = app.env.value;
  if (!env) return null;
  const { state } = env;
  const ask = !rights.deploy && (
    <>
      {" "}
      Only admins do that. <AskAdmins environment={{ name: app.name }} />
    </>
  );
  if (!env.active) return <Say title={`Nothing runs in ${envName(app.name)} yet`}>{`${what} are here once it's deployed.`}</Say>;
  if (env.paused)
    return (
      <Say title="It's paused" action={rights.deploy && <Button data-main="" disabled={!!app.acting} onClick={() => press({ do: "resume" })}>Resume it</Button>}>
        {`${what} can be read while it runs.`}
        {ask}
      </Say>
    );
  if (goingOn(env.volume_work) === "restore") return <Say title="Its files are being restored">{`${what} can be read once that's done.`}</Say>;
  if (state === "stopped" || state === "suspended")
    return (
      <Say
        title="It's asleep"
        action={
          rights.deploy && (
            <Button data-main="" disabled={!!app.acting} onClick={() => void act.wake()}>
              <Power />
              Wake it
            </Button>
          )
        }
      >
        {`${what} can be read while it runs.`}
        {ask}
      </Say>
    );
  if (state === "crashed")
    return (
      <Say title="It isn't running" action={<Button onClick={() => desk.visit("logs")}>See its log</Button>}>
        {`It stopped by itself, so ${what.toLowerCase()} can't be read.`}
      </Say>
    );
  return (
    <Say title={state === "waking" ? "Waking it" : "It's starting"}>
      <span className="shimmer">{`${what} are here in a moment.`}</span>
    </Say>
  );
}
/** Something answers for it now, also while a new version is on its way. */
export const isUp = ({ app }: Desk) => { const e = app.env.value; return e?.state === "running" || (e?.state === "deploying" && e.instances.some((i) => i.state === "running")); };

/** All of it as a file, also what isn't on screen. */
export function GetFile({ desk, ask, name }: { desk: Desk; ask: () => QueryAsk; name: string }) {
  const [busy, set] = useState(false);
  const get = async (format: "csv" | "json") => {
    set(true);
    try {
      save(`${name.replace(/[^\w.-]+/g, "-") || "answer"}.${format}`, await appsApi.downloadQuery(desk.app.id, desk.app.name, ask(), format));
    } catch (e) {
      noticeFailed("Couldn't make the file", e);
    }
    set(false);
  };
  return (
    <Menu>
      <MenuTrigger className="rp-place" disabled={busy}>
        <Download />
        {busy ? "Making the file" : "Download"}
      </MenuTrigger>
      <MenuPopup align="end" side="top">
        <MenuItem onClick={() => void get("csv")}>As CSV</MenuItem>
        <MenuItem onClick={() => void get("json")}>As JSON</MenuItem>
      </MenuPopup>
    </Menu>
  );
}

/** One row, each value whole and on lines of its own. */
export function OneRow({ title, columns, row, close, follow, extra }: { title: string; columns: readonly { name: string; type?: string; to?: string }[]; row: GridRow; close: () => void; /** Goes where a value leads. */ follow?: (column: number) => void; extra?: (column: number) => ReactNode }) {
  const laid = useMemo(() => row.map((v) => (v === null ? null : laidOut(v))), [row]);
  return (
    <Beside title={title} close={close}>
      <dl className="ns-row sd-row">
        {columns.map((c, i) => {
          const v = row[i];
          return (
            <div key={c.name + i}>
              <dt>
                {c.name} {c.type && <small>{c.type.replaceAll("|", " or ")}</small>}
              </dt>
              <dd data-code={!!laid[i] || undefined}>
                {v === null || v === undefined ? <i>null</i> : v === "" ? <i>empty</i> : c.to && follow ? <button type="button" className="ns-follow" title={`Open in ${c.to}`} onClick={() => follow(i)}>{v}</button> : (laid[i] ?? v)}
              </dd>
              <span>
                {v !== null && v !== undefined && (
                  <button type="button" className="rp-place rp-more" title="Copy" aria-label={`Copy ${c.name}`} onClick={() => void copyOrSay(v)}>
                    <Copy />
                  </button>
                )}
                {extra?.(i)}
              </span>
            </div>
          );
        })}
      </dl>
    </Beside>
  );
}

/** Rows before they're here. */
export const Coming = ({ columns }: { columns: number }) => (
  <div className="ns-coming" aria-busy="true" style={{ gridTemplateColumns: `repeat(${Math.min(8, columns)}, 1fr)` }}>
    {Array.from({ length: Math.min(8, columns) * 9 }, (_, i) => (
      <i key={i} style={{ width: `${34 + ((i * 37) % 48)}%` }} />
    ))}
  </div>
);
