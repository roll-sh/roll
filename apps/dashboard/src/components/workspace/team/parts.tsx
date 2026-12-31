import { useEffect, useMemo, useState } from "react";
import { Check, KeyRound, Link2, UserRound, X } from "lucide-react";
import { HorizonMark } from "@roll/brand";
import { Portrait } from "@/components/repo/avatar";
import { copyPlain } from "@/lib/clipboard";
import { showNotice } from "@/lib/notice";
import type { ResourceKind, WorkspaceProject } from "@/lib/workspace-api";
import { KIND_LABEL } from "@/lib/workspace-resources";
import { useWorkspace } from "@/lib/workspace-store";
import { searchOf } from "../../resource/address";
import type { Who } from "../../resource/service/data";
import { dayOf, envName, stamp, whole } from "../../resource/service/words";
import { keyOf, linkTo } from "./address";
import type { Did } from "./did";
import type { Open } from "./open";
import { restOf, said } from "./said";
import { takerOf, whoOf } from "./who";

/** Whoever did it. roll's own mark is roll's alone: an admin who can't be named is somebody, not roll. */
export function Of({ who, size = 16, person }: { who: Who; size?: number; person?: boolean }) {
  if (who.kind === "token") return <KeyRound size={14} strokeWidth={1.5} />;
  if (who.kind === "roll" && person) return <UserRound size={size - 4} strokeWidth={1.5} className="tw-somebody" />;
  return who.kind === "roll" ? <HorizonMark size={size} state="idle" interactive={false} /> : <Portrait name={who.name} size={size} />;
}
export const At = ({ ms }: { ms: number }) => (
  <time dateTime={new Date(ms).toISOString()} title={whole(ms)}>
    {stamp(ms)}
  </time>
);

/** Where what was done shows: a deployment, a service's log, a problem, or the card. */
export const hrefOf = (project: string, d: Did) =>
  `/dashboard/projects/${encodeURIComponent(project)}${searchOf("alert" in d ? { team: keyOf({ what: "problem", card: d.card!, alert: d.alert.id }) } : { card: d.card, ...("deploy" in d ? { place: "deployments", item: d.id, env: d.env === "production" ? undefined : d.env } : "audit" in d ? { ...(typeof d.audit.data.instance === "string" ? { place: "logs", instance: d.audit.data.instance } : { place: "deployments" }), env: d.env === "production" ? undefined : d.env } : {}) })}`;

export function useCards(project: WorkspaceProject) {
  const { inventory } = useWorkspace();
  const here = new Set(project.resources.map((r) => `${r.kind}:${r.ref}`));
  return (key: string) => {
    const kind = key.split(":")[0] as ResourceKind;
    // One that couldn't be read is still there, by its kind.
    return { kind, name: inventory.get(key)?.name ?? (here.has(key) ? KIND_LABEL[kind] : `${kind === "service" ? "An" : "A"} ${KIND_LABEL[kind] ?? "card"} that's gone`), here: here.has(key) };
  };
}

export function Line({ d, names, by = true, card }: { d: Did; names: Map<string, string>; by?: boolean; card?: string }) {
  const { line, whole: named, bad } = said(d, names, useWorkspace().inventory);
  const who = whoOf(d.who, names);
  const alert = "alert" in d ? d.alert : undefined;
  const where = d.env && (alert || d.env !== "production") ? envName(d.env) : "";
  return (
    <span className="tw-said">
      <span className={bad ? "tw-bad" : undefined}>{line}</span>
      {by && (
        <small>
          {alert && !alert.acked ? (
            <i>{alert.closed_at ? "Nobody took it" : "Nobody is on it"}</i>
          ) : (
            !named && (
              <>
                <Of who={who} person={!!alert} /> <i>{alert ? `${takerOf(alert.acked!.by, names, undefined).name} took it` : who.name}</i>
              </>
            )
          )}
          {[card, where, alert?.escalated_at && "passed on", alert?.closed_at && `over ${dayOf(alert.closed_at) === dayOf(alert.opened_at) ? stamp(alert.closed_at).split(", ").at(-1) : stamp(alert.closed_at)}`].filter((w): w is string => !!w).map((w) => (
            <i key={w}>{w}</i>
          ))}
        </small>
      )}
    </span>
  );
}

/** What the line above leaves out, in place: the names it only counts, and what a setting was and became. `find`: open while that's in it. */
export function More({ d, find = "" }: { d: Did; find?: string }) {
  const { more, rest } = useMemo(() => restOf(d), [d]);
  const [open, setOpen] = useState(false);
  if (!rest.length) return null;
  const word = find.trim().toLowerCase();
  const on = open || (!!word && rest.some((r) => r.name.toLowerCase().includes(word)));
  return (
    <>
      {on && (
        <ul className="tw-rest">
          {rest.map((r) => (
            <li key={r.name}>
              {r.name}
              {r.from !== undefined && (
                <small>
                  {r.from} <span aria-label="to">→</span> {r.to}
                </small>
              )}
            </li>
          ))}
        </ul>
      )}
      <button type="button" className="tw-link" aria-expanded={on} onClick={() => setOpen(!open)}>
        {on ? "Less" : more ? `${more} more` : "Before and after"}
      </button>
    </>
  );
}

export const Shut = ({ close }: { close: () => void }) => (
  <button type="button" className="tw-shut" aria-label="Close" onClick={close}>
    <X size={15} strokeWidth={1.5} />
  </button>
);

/** Copies the link to what's open, for somebody else to look at the same. */
export function Share({ project, open }: { project: string; open: Open }) {
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const id = setTimeout(() => setCopied(false), 1600);
    return () => clearTimeout(id);
  }, [copied]);
  const word = copied ? "Copied" : "Copy link";
  return (
    <button type="button" className="tw-share" aria-label={word} title={word} data-copied={copied || undefined} onClick={() => void copyPlain(linkTo(project, open)).then(() => setCopied(true), () => showNotice({ text: "Couldn't copy the link", error: true }))}>
      {copied ? <Check size={15} strokeWidth={1.5} /> : <Link2 size={15} strokeWidth={1.5} />}
    </button>
  );
}

const list = new Intl.ListFormat("en-US");
export const Unheard = ({ of, again }: { of: string[]; again: () => void }) =>
  of.length ? (
    <p className="tw-unseen" role="status">
      Couldn&apos;t read {list.format(of)}, so something may be missing.{" "}
      <button type="button" className="tw-link" onClick={again}>
        Try again
      </button>
    </p>
  ) : null;
