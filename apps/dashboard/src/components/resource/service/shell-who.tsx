import { useState } from "react";
import type { AppEvent } from "@/lib/apps-api";
import { Button } from "../states";
import type { Desk } from "./desk";
import { openIn } from "./model";
import { At, By, useNow } from "./parts";
import { dayAt, span } from "./words";

const DID: Record<string, (d: AppEvent["data"]) => string> = {
  "audit.exec.opened": (d) => "Opened a shell" + howOf(d),
  "audit.console.opened": (d) => "Opened a shell in a copy" + howOf(d),
  "audit.files.read": () => "Took out",
  "audit.files.written": () => "Put files in",
};
/** What it was opened with. A server that doesn't say leaves it out. */
const HOW: Partial<Record<string, string>> = { ssh: " with ssh", token: " with a token", operator: " with roll's own key" };
const howOf = ({ via }: AppEvent["data"]) => HOW[via as string] ?? "";

/** Who was in it lately. What they typed is nowhere. */
export function Who({ desk: { app, who } }: { desk: Desk }) {
  const [all, setAll] = useState(false);
  const now = useNow(30_000);
  const here = (app.events.value ?? []).filter((e) => e.environment === app.name);
  const open = new Set(openIn(here, app.name));
  // Who's in it now comes first.
  const ins = here.filter((e) => DID[e.kind]).sort((a, b) => Number(open.has(b)) - Number(open.has(a)) || b.at - a.at);
  const ends = here.filter((e) => e.kind === "audit.exec.session");
  // Only where the server says which shell each one was.
  if (!ins.length || !here.some((e) => e.data.shell)) return null;
  const shown = all ? ins : ins.slice(0, 5);
  return (
    <section>
      <header className="ap-head">
        <h2>Who was in it</h2>
      </header>
      <ul className="ap-ins">
        {shown.map((e) => {
          const { actor, started_at, instance, path, shell } = e.data as { actor?: string; started_at?: number; instance?: string; path?: string; shell?: string };
          const end = started_at !== undefined && (ends.find((x) => (shell ? x.data.shell === shell : x.data.started_at === started_at && x.data.actor === actor))?.data.ended_at as number | undefined);
          return (
            <li key={e.seq}>
              <By who={who(actor ?? null)} or="Somebody" />
              <span>
                {DID[e.kind](e.data)} {path && <code>{path}</code>}
              </span>
              <small>{instance}</small>
              <span>
                <At ms={e.at}>{dayAt(e.at)}</At>
                {open.has(e) ? `, open for ${span(Math.max(0, now - e.at))}` : end ? `, for ${span(end - started_at)}` : ""}
              </span>
            </li>
          );
        })}
      </ul>
      {ins.length > shown.length && <Button onClick={() => setAll(true)}>{ins.length - shown.length} before these</Button>}
    </section>
  );
}
