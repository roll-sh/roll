import { useEffect, useState, type ReactNode } from "react";
import { Check, ChevronDown, KeyRound, Plus } from "lucide-react";
import { HorizonMark } from "@roll/brand";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "@/components/agents/ui/menu";
import { Link } from "@/components/link";
import { Portrait } from "@/components/repo/avatar";
import { settingsHref } from "@/components/workspace/settings/open";
import type { EnvironmentSummary } from "@/lib/apps-api";
import { instanceTone } from "@/lib/apps-services";
import type { Who } from "./data";
import type { Desk } from "./desk";
import { envName, whole } from "./words";

/** Who did it. Nothing where the server names somebody this person can't see, but for `or` where something has to stand. */
export function By({ who, or }: { who: Who; or?: string }) {
  if (!who.name) return or ? <span className="ap-by">{or}</span> : null;
  return (
    <span className="ap-by">
      {who.kind === "token" ? <KeyRound /> : who.kind === "roll" ? <HorizonMark size={14} state="idle" interactive={false} /> : <Portrait name={who.name} size={16} />}
      {who.me ? "You" : who.name}
    </span>
  );
}

/** A moment as `children` says it; pointed at, the whole of it with its zone. */
export function At({ ms, children }: { ms: number; children: ReactNode }) {
  return (
    <time dateTime={new Date(ms).toISOString()} title={whole(ms)}>
      {children}
    </time>
  );
}

/** The time, again and again while something is on its way. */
export function useNow(every: number | null) {
  const [now, set] = useState(Date.now);
  useEffect(() => {
    if (!every) return;
    set(Date.now());
    const id = setInterval(() => set(Date.now()), every);
    return () => clearInterval(id);
  }, [every]);
  return now;
}

function Dot({ e }: { e: EnvironmentSummary }) {
  return <i className="ap-dot" data-tone={e.attention?.length ? "failed" : instanceTone(e.state)} />;
}
/** Which environment every place of this page is about. */
export function Environments({ desk }: { desk: Desk }) {
  const { app, choose, another } = desk;
  const all = app.service.value?.environments ?? [];
  const lasting = all.filter((e) => !e.ephemeral);
  const previews = all.filter((e) => e.ephemeral);
  const row = (e: EnvironmentSummary) => (
    <MenuItem key={e.name} onClick={() => choose(e.name)}>
      <Dot e={e} />
      {envName(e.name)}
      {e.name === app.name && <Check className="ml-auto" />}
    </MenuItem>
  );
  if (all.length < 2 && !another) return <strong className="ap-env">{envName(app.name)}</strong>;
  return (
    <Menu>
      <MenuTrigger className="ap-env" aria-label="Environment">
        {envName(app.name)}
        <ChevronDown />
      </MenuTrigger>
      <MenuPopup align="start" className="min-w-52">
        {lasting.map(row)}
        {previews.length > 0 && <MenuSeparator />}
        {previews.map(row)}
        {another && (
          <>
            <MenuSeparator />
            <MenuItem onClick={another}>
              <Plus />
              New environment
            </MenuItem>
          </>
        )}
      </MenuPopup>
    </Menu>
  );
}

/** To the project's spending limit, which its admins can raise and everybody can look at. */
export const Limit = ({ desk: { project, rights } }: { desk: Desk }) => (
  <Link className="rp-button" href={settingsHref(project.id, "spending")}>
    {rights.manage ? "Raise it" : "Show it"}
  </Link>
);
