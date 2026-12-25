import { createContext, useContext, useEffect, useMemo, useRef } from "react";
import type { useProjectPeople } from "@/components/workspace/team";
import type { AuditEvent } from "@/lib/access-api";
import { useViewer } from "@/lib/viewer";
import { ahead, Looking, setKnown, useKnown, type Heard } from "@/lib/known";
import { NO_CURATION, reviewRows, type RecordedCall, type RecordingList, type ReviewRow, type Upstream, type UpstreamConnection, type UpstreamDetail } from "@/lib/mcp-gateway-api";
import { callQuiet } from "@/lib/roll-api";
import { workspaceApi, type WorkspaceEventPage } from "@/lib/workspace-api";
import { namesOf } from "@/lib/workspace-history";
import { withoutTheirs } from "./words";

const listPath = "/v1/mcp/upstreams";
const pathOf = (ref: string) => `${listPath}/${encodeURIComponent(ref)}`;
const every = () => callQuiet<Upstream[]>(listPath);

/** The list is roll's own: it never asks the outside server, wakes nothing and is written nowhere. */
export const serverAhead = () => ahead(listPath, every);

/** What roll knows of it. `null`: it's gone. */
export function useServer(ref: string): Heard<Upstream | null> {
  const all = useKnown<Upstream[]>(listPath, { every: 15_000, read: every });
  return { ...all, value: all.value && (all.value.find((u) => u.id === ref) ?? null) };
}
export const setServer = (ref: string, to: (u: Upstream) => Upstream) => setKnown<Upstream[]>(listPath, (all) => all.map((u) => (u.id === ref ? to(u) : u)));

/** The outside server's own words about a failure can be about anybody's call: they're asked for apart, and kept nowhere. */
export type Detail = UpstreamDetail;
function bare(d: UpstreamDetail): Detail {
  const last = d.stats?.last_error;
  return { ...d, error: d.error && withoutTheirs(d.error), ...(last && "upstream_text" in last && { stats: { ...d.stats!, last_error: { ...last, upstream_text: "" } } }) };
}
/**
 * What it lists now, against what was allowed. roll asks the outside server for this, so it's read
 * when the page is opened and when somebody asks for it, never on a timer.
 */
export function useDetail(ref: string): Heard<Detail> {
  const heard = useKnown<Detail>(pathOf(ref), { still: true, read: () => callQuiet<UpstreamDetail>(pathOf(ref)).then(bare) });
  const latest = useRef(heard);
  latest.current = heard;
  const look = useContext(Looking);
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout>;
    const ask = () => {
      clearTimeout(timer);
      // Once the page stands still.
      if (look.now) timer = setTimeout(() => Date.now() - latest.current.at > 60_000 && void latest.current.again(), 300);
    };
    ask();
    const off = look.subscribe(ask);
    return () => {
      clearTimeout(timer);
      off();
    };
  }, [ref, look]);
  return heard;
}
export const setDetail = (ref: string, to: (d: Detail) => Detail) => setKnown<Detail>(pathOf(ref), to);
export const heardDetail = (ref: string, d: UpstreamDetail) => setDetail(ref, () => bare(d));

/** Until it was asked: the names roll allowed, without what they say. */
const named = (u: Upstream): ReviewRow[] => [
  ...u.tools.map((t): ReviewRow => ({ kind: "tool", name: t.name, action: t.action, state: "offered", listedAs: t.listed_as, curation: { ...NO_CURATION, resource_arg: t.resource_arg ?? null } })),
  ...(["prompt", "resource"] as const).flatMap((kind) => (u[`${kind}s`] ?? []).map((t): ReviewRow => ({ kind, name: t.name, action: null, state: "offered", listedAs: t.listed_as, curation: NO_CURATION }))),
];
export const useRows = (u: Upstream | null | undefined, d: Detail | undefined): readonly ReviewRow[] => useMemo(() => (d ? reviewRows(d) : u ? named(u) : []), [u, d]);

/** A call as a list shows it: who, what and how it went, never what it sent or got. */
export type Call = {
  id: string;
  at: number;
  name: string;
  /** Whose it was; nothing for the operator's own token. */
  who?: string;
  /** Their agent, where that's known. */
  via?: string;
  how: "answered" | "failed" | "refused";
  /** `tool_error`, `upstream_rate_limited`, … as the server names it. */
  outcome: string;
  ms: number;
  /** It was recorded. */
  record?: RecordedCall;
};
export type Calls = { list: readonly Call[]; /** Only one's own. */ own: boolean; recorded: boolean };
/** Stopped by roll before the server had a say. */
const refused = ["upstream_rate_limited", "hook_denied", "hook_failed", "credential_unavailable", "not_connected", "reconnect", "no_person", "not_personal", "issuer_changed", "held", "hidden", "reviewed"];
const recorded = (r: RecordedCall): Call => ({
  id: r.id,
  at: r.at,
  name: r.name,
  who: r.caller.person ?? undefined,
  how: r.outcome === "answered" ? "answered" : refused.includes(r.outcome) ? "refused" : "failed",
  outcome: r.outcome,
  ms: r.duration_ms,
  record: r,
});
const audited = (e: AuditEvent): Call => ({
  id: e.id,
  at: e.at,
  // `mcpu_x/get_issue`
  name: e.resource?.split("/").slice(1).join("/") || (e.tool ?? "").split("__").slice(1).join("__"),
  who: e.user,
  via: e.client,
  how: e.decision === "deny" || e.status === 403 ? "refused" : e.status >= 400 ? "failed" : "answered",
  outcome: e.decision === "deny" || e.status === 403 ? "denied" : e.status >= 400 ? "failed" : "reached",
  ms: e.duration_ms,
});
/**
 * The last calls: everybody's where they're recorded and one may see them, one's own from the audit log where they aren't.
 * `kept`: those that were recorded, also while nothing more is.
 */
export function useCalls(u: Upstream | null | undefined, kept = false): Heard<Calls> {
  const on = kept || !!u?.recording;
  const viewer = useViewer();
  // The audit log answers a person with their own calls, and whoever runs roll with everybody's.
  const operator = viewer.status === "signed_in" && viewer.admin;
  const log = `/v1/access/audit?product=mcp&resource=${encodeURIComponent(u?.id ?? "")}&limit=100`;
  return useKnown<Calls>(u ? `${pathOf(u.id)}/recordings?${on ? "on" : operator ? "all" : "off"}` : null, {
    every: 20_000,
    read: async () => {
      if (on) {
        const r = await callQuiet<RecordingList>(`${pathOf(u!.id)}/recordings`);
        return { list: r.records.map(recorded), own: r.whose === "own", recorded: true };
      }
      const rows = await callQuiet<AuditEvent[]>(log);
      return { list: rows.filter((e) => /\/(call|get|read)$/.test(e.route)).map(audited), own: !operator, recorded: false };
    },
  });
}

/** Who is signed in at it. Only its admins may know. */
export const useConnections = (u: Upstream | null | undefined, manages: boolean) =>
  useKnown<UpstreamConnection[]>(u && u.auth === "oauth" && manages ? `${pathOf(u.id)}/connections` : null, { every: 60_000, read: () => callQuiet(`${pathOf(u!.id)}/connections`) });
export const dropPerson = (ref: string, user: string) => setKnown<UpstreamConnection[]>(`${pathOf(ref)}/connections`, (all) => all.filter((c) => c.user !== user));
/** The handles of those who left, from the project's own record. Asked only when somebody has no name otherwise. */
export function useLeft(project: string, asked: boolean) {
  const { value } = useKnown<WorkspaceEventPage>(asked && project ? `/v1/workspace/projects/${encodeURIComponent(project)}/events?kinds=member.removed` : null, { read: () => workspaceApi.events(project, { kinds: ["member.removed"], limit: 500 }) });
  return useMemo(() => namesOf([], value?.events ?? []), [value]);
}

export type Server = {
  up: Upstream;
  detail: Heard<Detail>;
  rows: readonly ReviewRow[];
  calls: Heard<Calls>;
  connections: Heard<UpstreamConnection[]>;
  /** Everybody in the project, however they got in. `sure`: all of them were heard of. */
  members: ReturnType<typeof useProjectPeople> & { sure: boolean };
  /** May decide what agents do here. */
  manages: boolean;
  /** Who that is, by a person's id: "You" for whoever looks. */
  nameOf: (user: string | undefined) => string;
  /** The handle their face is drawn from. */
  faceOf: (user: string | undefined) => string;
  /** Who set something, inside a sentence: a person, the operator, or a token. */
  byOf: (by: string) => string;
  signIn: { run: () => void; busy: boolean; wrong?: string; clear: () => void };
  /** What went wrong with a tool, by its key. */
  wrong: Readonly<Record<string, string>>;
  busy: string | null;
  /** Opens one next to the page. */
  open: (r: ReviewRow) => void;
  /** Lets agents call one, or stops them. */
  set: (r: ReviewRow, on: boolean) => void;
  /** Allows it as it is now, with what roll found in it if that was read. */
  allow: (r: ReviewRow, read?: boolean) => Promise<void>;
  /** Takes one off that isn't there any more. */
  forget: (r: ReviewRow) => Promise<void>;
  curate: (r: ReviewRow, change: Partial<NonNullable<ReviewRow["curation"]>>) => Promise<boolean>;
};
export const OpenServer = createContext<Server | null>(null);
export function useOpenServer() {
  const s = useContext(OpenServer);
  if (!s) throw new Error("useOpenServer is for the page of an MCP server");
  return s;
}
