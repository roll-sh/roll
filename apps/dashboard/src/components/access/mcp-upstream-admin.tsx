import { ChevronRight, RefreshCw } from "lucide-react";
import { useCallback, useEffect, useId, useState } from "react";
import {
  blockedRows,
  constraintsField,
  constraintsText,
  curationChange,
  definitionText,
  diffLines,
  gatewayApi,
  hookUrlProblem,
  lastErrorText,
  limitField,
  limitsChange,
  needsAcknowledgement,
  newUpstream,
  NO_CURATION,
  recordedCaller,
  recordedText,
  RETENTION_DEFAULT,
  retentionProblem,
  SENSITIVE_KINDS,
  sensitiveCounts,
  NO_LIMITS,
  offeredKeys,
  refusedRow,
  reviewBody,
  reviewChanges,
  reviewRows,
  rowKey,
  seen,
  stricterThan,
  type CuratedItem,
  type CuratedTool,
  type FindingKind,
  type Limits,
  type ProjectService,
  type ReviewKind,
  type ReviewRow,
  type ToolAction,
  type Upstream,
  type UpstreamAuth,
  type UpstreamConnection,
  type UpstreamDetail,
  type UpstreamHook,
  type UpstreamRecording,
  type UpstreamStats,
  type RecordedContent,
  type RecordingList,
  type SensitiveKind,
} from "@/lib/mcp-gateway-api";
import { KNOWN_SERVERS, knownServer } from "@/lib/mcp-catalogue";
import { accountsApi, type SsoConnection } from "@/lib/accounts-api";
import { ApiError } from "@/lib/roll-api";
import { Select } from "../agents/ui/select";
import { confirmAction } from "../confirm-dialog";
import { askOlderCalls } from "./asks";
import { btn, Confirm, Connecting, ErrorNote, input, primary } from "../ui";
import { relative } from "./shell";
import { useShownOnce } from "../resource/here";

const ACTION_TONE: Record<ToolAction, string> = { read: "text-muted", write: "text-fg", delete: "text-danger" };

/** A tool's action as the gate decides it: read, write or delete. */
export function ActionChip({ action }: { action: ToolAction }) {
  return <span className={`shrink-0 rounded border border-line px-1.5 font-mono text-[12px] ${ACTION_TONE[action]}`}>{action}</span>;
}

const said = (e: unknown) => (e instanceof Error ? e.message : String(e));

function Field({ label, hint, hintId, named, children }: { label: string; hint?: React.ReactNode; hintId?: string; /** The control has its own name (a `Select`). */ named?: boolean; children: React.ReactNode }) {
  const Box = named ? "div" : "label";
  return (
    <Box className="block min-w-0 space-y-1">
      <span className="block text-[12px] text-subtle">{label}</span>
      {children}
      {hint && <span id={hintId} className="block text-[12px] text-subtle">{hint}</span>}
    </Box>
  );
}

/** Where an upstream is registered: a workspace project (`prj_…`), or the whole deployment (`null`). */
export interface UpstreamHome {
  id: string | null;
  name: string;
}

const DEPLOYMENT: UpstreamHome = { id: null, name: "The whole deployment" };

/** What a new upstream's form starts with: a server roll knows (`lib/mcp-catalogue.ts`), or a name and an address. */
export type UpstreamStart = { known?: string; name?: string; url?: string };

/**
 * Registering an upstream (the operator's, or a project admin's in their project): its name, its
 * URL, where it's at home, and whose credential a call carries. A shared credential's value is
 * write-only: it's sent once, kept sealed, and never answered again, so the form forgets it as
 * soon as it's sent. `homes` are where the caller may register one, the first picked to start.
 * "Start from" fills the fields in from a server roll knows (`lib/mcp-catalogue.ts`); each stays
 * editable, nothing is sent before Add, and it's reviewed like any other. In a project, the server
 * may instead be one of its roll apps services, reached privately (no URL; shared alone).
 */
export function RegisterUpstream({ homes = [DEPLOYMENT], start, popup = false, onMade, onCancel }: { homes?: UpstreamHome[]; /** What it's filled in with: a server roll knows, or a name and an address. */ start?: UpstreamStart; /** In the canvas's popup, which has its own header and close. */ popup?: boolean; onMade: (u: Upstream) => Promise<void>; onCancel: () => void }) {
  const [home, setHome] = useState<string | null>(homes[0]?.id ?? null);
  const began = knownServer(start?.known ?? "");
  const [name, setName] = useState(began?.id ?? start?.name ?? "");
  const [url, setUrl] = useState(began?.url ?? start?.url ?? "");
  const [auth, setAuth] = useState<UpstreamAuth>(began?.auth ?? "shared");
  const [header, setHeader] = useState("Authorization");
  const [scheme, setScheme] = useState("Bearer");
  const [custom, setCustom] = useState(false);
  const [value, setValue] = useState("");
  const [issuer, setIssuer] = useState("");
  const [clientId, setClientId] = useState("");
  const [clientSecret, setClientSecret] = useState("");
  const [scopes, setScopes] = useState("");
  const [own, setOwn] = useState(began?.client === "operator");
  // Where it is: a URL, or one of the project's roll apps services (reached privately).
  const [source, setSource] = useState<"url" | "service">("url");
  const [service, setService] = useState("");
  const [path, setPath] = useState("/mcp");
  const [services, setServices] = useState<ProjectService[] | null>(null);
  const [servicesError, setServicesError] = useState<string | null>(null);
  const onService = source === "service" && !!home;
  useEffect(() => {
    if (!onService || !home) return;
    let live = true;
    setServices(null);
    setServicesError(null);
    // The project's web services, as the gateway lists them for its admin.
    gatewayApi.services(home).then(
      (web) => {
        if (!live) return;
        setServices(web);
        setService((now) => (web.some((s) => s.id === now) ? now : (web[0]?.id ?? "")));
      },
      (e: unknown) => {
        if (!live) return;
        setServices([]);
        setServicesError(said(e));
      },
    );
    return () => {
      live = false;
    };
  }, [onService, home]);
  const [from, setFrom] = useState(began?.id ?? "");
  const known = knownServer(from);
  const startFrom = (id: string) => {
    setFrom(id);
    const k = knownServer(id);
    if (!k) return;
    setName(k.id);
    setUrl(k.url);
    setAuth(k.auth);
    setOwn(k.client === "operator");
  };
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const nameOk = /^[a-z0-9-]{1,32}$/.test(name.trim());
  const submit = async () => {
    setBusy(true);
    setError(null);
    try {
      const where = onService ? { service, path } : {};
      const made = await gatewayApi.register({ ...newUpstream({ name, url, auth: onService ? "shared" : auth, header, scheme, value, issuer, clientId, clientSecret, scopes, ...where }), ...(home ? { project: home } : {}) });
      setValue("");
      setClientSecret("");
      await onMade(made);
    } catch (e) {
      setError(said(e));
    } finally {
      setBusy(false);
    }
  };
  const mono = `${popup ? popupInput : input} w-full font-mono text-[12.5px]`;
  const pick = "h-9";
  const ready = nameOk && (onService ? !!service : !!url.trim());
  return (
    <form
      className={popup ? "flex min-h-0 flex-1 flex-col" : "rise border-b border-line bg-panel-2 px-5 py-4"}
      onKeyDown={(e) => !popup && e.key === "Escape" && !busy && onCancel()}
      onSubmit={(e) => {
        e.preventDefault();
        if (ready && !busy) void submit();
      }}
    >
      <div className={popup ? "min-h-0 flex-1 space-y-4 overflow-y-auto px-4 pt-2 pb-4 [scrollbar-width:none]" : "max-w-xl space-y-4"}>
        {!popup && (homes.length > 1 || home) && (
          <Field named label="Project" hint="Its members reach it as their roles there allow, and its admins review it.">
            {homes.length > 1 ? (
              <Select label="Project" value={home ?? OWN} onChange={(id) => setHome(id === OWN ? null : id)} options={homes.map((h) => ({ value: h.id ?? OWN, label: h.name }))} className={pick} />
            ) : (
              <span className="block text-[13px] text-fg">{homes[0]!.name}</span>
            )}
          </Field>
        )}
        {home && (
          <Choice
            label="Where it is"
            name="upstream-source"
            value={source}
            onChange={setSource}
            options={[
              ["url", "A URL", null],
              ["service", "A service in this project", "Reached privately: it needs no public address."],
            ]}
          />
        )}
        {!onService && (
          <Field
            named
            label="Start from"
            hint={
              known && (
                <>
                  {known.about}{" "}
                  <a href={known.docs} target="_blank" rel="noreferrer" className="text-accent hover:underline">
                    {known.name}&apos;s MCP docs
                  </a>
                </>
              )
            }
          >
            <Select label="Start from" value={from || OWN} onChange={(id) => startFrom(id === OWN ? "" : id)} options={[{ value: OWN, label: "My own server" }, ...KNOWN_SERVERS.map((k) => ({ value: k.id, label: k.name }))]} className={pick} />
          </Field>
        )}
        {onService ? (
          <div className="flex gap-3">
            <div className="min-w-0 flex-1">
              <Field
                named
                label="Service"
                hint={
                  servicesError ? (
                    <span className="text-danger">The project&apos;s services didn&apos;t load: {servicesError}</span>
                  ) : (
                    services?.length === 0 && "This project has no web service yet: deploy the server on roll apps first."
                  )
                }
              >
                <Select label="Service" value={service || null} onChange={setService} disabled={!services?.length} placeholder={services ? "None" : "Loading…"} options={(services ?? []).map((s) => ({ value: s.id, label: s.name }))} className={pick} />
              </Field>
            </div>
            <div className="w-32 shrink-0">
              <Field label="Path">
                <input value={path} onChange={(e) => setPath(e.target.value)} placeholder="/mcp" className={mono} spellCheck={false} autoComplete="off" />
              </Field>
            </div>
          </div>
        ) : (
          <Field label="URL">
            <input value={url} onChange={(e) => setUrl(e.target.value)} placeholder="https://mcp.example.com/mcp" className={mono} spellCheck={false} autoComplete="off" inputMode="url" autoFocus={popup} />
          </Field>
        )}
        <Field label="Name" hint={name.trim() && !nameOk ? <span className="text-danger">Lowercase letters, digits and -, up to 32.</span> : <>Agents see its tools as <span className="font-mono">{name.trim() || "github"}__search</span></>}>
          <input value={name} onChange={(e) => setName(e.target.value)} placeholder="github" className={mono} spellCheck={false} autoComplete="off" autoFocus={!popup} />
        </Field>
        {!onService && (
          <Choice
            label="Signs in with"
            name="upstream-auth"
            value={auth}
            onChange={setAuth}
            options={[
              ["shared", "One shared credential", home ? "The same for every member who reaches it." : "The same for every caller. Its tools are for the operator's tokens."],
              ["oauth", "Each person's own sign-in", "Everyone connects their own account there. roll holds no credential."],
            ]}
          />
        )}
        {auth === "shared" || onService ? (
          <>
            <Field label="Value" hint={!custom && <>Kept sealed, never shown again. Empty if it takes none.</>}>
              <input type="password" value={value} onChange={(e) => setValue(e.target.value)} placeholder="API key or token" className={mono} spellCheck={false} autoComplete="new-password" />
            </Field>
            <Fold open={custom} onToggle={() => setCustom((o) => !o)}>
              Sent as <span className="font-mono">{`${header || "Authorization"}: ${scheme ? `${scheme} ` : ""}…`}</span>
            </Fold>
            {custom && (
              <div className="grid grid-cols-2 gap-3">
                <Field label="Header">
                  <input value={header} onChange={(e) => setHeader(e.target.value)} className={mono} spellCheck={false} autoComplete="off" />
                </Field>
                <Field label="Scheme" hint="Empty sends the value alone.">
                  <input value={scheme} onChange={(e) => setScheme(e.target.value)} className={mono} spellCheck={false} autoComplete="off" />
                </Field>
              </div>
            )}
          </>
        ) : (
          <>
            <Fold open={own} onToggle={() => setOwn((o) => !o)}>
              Use an app I registered there
            </Fold>
            {own && (
              <>
                <p className="text-[12px] leading-relaxed text-pretty text-muted">
                  {known?.client === "operator" ? `${known.name} doesn't let roll register itself: register an app for roll at ${known.name}, then enter its client ID and secret.` : "Only when its sign-in needs a client registered by hand. Otherwise roll registers itself."}
                </p>
                <div className="grid grid-cols-2 gap-3">
                  <Field label="Client ID">
                    <input value={clientId} onChange={(e) => setClientId(e.target.value)} className={mono} spellCheck={false} autoComplete="off" />
                  </Field>
                  <Field label="Client secret" hint="Kept sealed, never shown again.">
                    <input type="password" value={clientSecret} onChange={(e) => setClientSecret(e.target.value)} className={mono} spellCheck={false} autoComplete="new-password" />
                  </Field>
                  <Field label="Issuer" hint="Holds it to this sign-in server.">
                    <input value={issuer} onChange={(e) => setIssuer(e.target.value)} placeholder="https://auth.example.com" className={mono} spellCheck={false} autoComplete="off" />
                  </Field>
                  <Field label="Scopes" hint="Separated by single spaces.">
                    <input value={scopes} onChange={(e) => setScopes(e.target.value)} className={mono} spellCheck={false} autoComplete="off" />
                  </Field>
                </div>
              </>
            )}
          </>
        )}
        <ErrorNote error={error} />
      </div>
      <div className={popup ? "flex shrink-0 items-center gap-3 border-t border-line py-2.5 pr-3 pl-4" : "mt-4 flex items-center gap-2"}>
        {popup && <span className="mr-auto min-w-0 text-[12px] leading-snug text-muted">Next, you pick the tools agents get.</span>}
        <button type="submit" disabled={busy || !ready} className={popup ? "flex h-8 shrink-0 items-center rounded-lg bg-fg px-3 text-[12.5px] font-medium text-bg transition-opacity duration-150 hover:opacity-90 disabled:opacity-50" : primary}>
          {busy ? <span className="shimmer">Adding…</span> : "Add server"}
        </button>
        {!popup && (
          <>
            <button type="button" onClick={onCancel} className={btn}>
              Cancel
            </button>
            <span className="text-[12px] text-subtle">Next, you pick the tools agents get.</span>
          </>
        )}
      </div>
    </form>
  );
}

/** A select's row that stands for no value (an empty one shows as its placeholder). */
const OWN = "-";

/** The canvas's popups' field, as a repository's and a new resource's are. */
const popupInput = "h-9 rounded-lg border border-line-2 bg-canvas px-2.5 outline-none placeholder:text-subtle focus:border-accent/60";

/** One of two, side by side, and a line about the one that's picked. */
function Choice<T extends string>({ label, name, value, onChange, options }: { label: string; name: string; value: T; onChange: (v: T) => void; options: [value: T, label: string, what: string | null][] }) {
  const what = options.find(([id]) => id === value)?.[2];
  return (
    <fieldset className="min-w-0">
      <legend className="mb-1 text-[12px] text-subtle">{label}</legend>
      <div className="flex rounded-lg border border-line-2 bg-canvas p-0.5">
        {options.map(([id, text]) => (
          <label
            key={id}
            className={`relative flex min-h-7 flex-1 cursor-pointer items-center justify-center rounded-md px-2 py-1 text-center text-[12px] leading-tight transition-colors duration-150 has-focus-visible:outline-2 has-focus-visible:outline-accent ${value === id ? "bg-raised text-fg inset-shadow-highlight" : "text-muted hover:text-fg"}`}
          >
            <input type="radio" name={name} checked={value === id} onChange={() => onChange(id)} className="absolute inset-0 cursor-pointer opacity-0" />
            {text}
          </label>
        ))}
      </div>
      {what && <p className="mt-1 text-[12px] text-subtle">{what}</p>}
    </fieldset>
  );
}

/** What most never need, one click away. */
function Fold({ open, onToggle, children }: { open: boolean; onToggle: () => void; children: React.ReactNode }) {
  return (
    <button type="button" onClick={onToggle} aria-expanded={open} className="-mt-1 flex items-center gap-1 text-[12px] text-muted transition-colors duration-150 hover:text-fg">
      <ChevronRight className={`size-3.5 transition-transform duration-150 motion-reduce:transition-none ${open ? "rotate-90" : ""}`} strokeWidth={1.5} />
      <span>{children}</span>
    </button>
  );
}

const STATE_LABEL: Record<ReviewRow["state"], string> = {
  offered: "offered",
  changed: "held: changed since its review",
  gone: "held: no longer listed",
  unreachable: "held: the server can't be read",
  new: "new: not pinned",
  skipped: "can't be pinned",
};

const KINDS: [kind: ReviewKind, heading: string, one: string, many: string][] = [
  ["tool", "Tools", "tool", "tools"],
  ["prompt", "Prompts", "prompt", "prompts"],
  ["resource", "Resources", "resource", "resources"],
];

/** What a pin pins, in words: "3 tools", or "2 tools, 1 prompt and 1 resource" once it lists more than tools. */
function pinning(rows: ReviewRow[], picked: ReadonlySet<string>): string {
  const counts = KINDS.map(([kind, , one, many]) => {
    const n = rows.filter((r) => r.kind === kind && r.hash && picked.has(rowKey(r))).length;
    return { kind, text: `${n} ${n === 1 ? one : many}`, n };
  });
  const said = counts.filter((c) => c.n > 0 || (c.kind === "tool" && rows.every((r) => r.kind === "tool"))).map((c) => c.text);
  if (said.length === 0) return "nothing";
  return said.length === 1 ? said[0] : `${said.slice(0, -1).join(", ")} and ${said[said.length - 1]}`;
}

/**
 * One upstream's review (the operator's, or its project's admins'): what it lists now against what was pinned. What's
 * ticked is what agents are offered once it's pinned, each with the hash it was read with here,
 * so a tool that changes while it's being read is refused (409) and read again.
 */
export function UpstreamReview({ upstream, refresh, onGone }: { upstream: Upstream; refresh: () => Promise<void>; onGone: () => void }) {
  const [detail, setDetail] = useState<UpstreamDetail | null>(null);
  const [picked, setPicked] = useState<ReadonlySet<string>>(new Set());
  // Tools whose findings the reviewer acknowledged, by `rowKey`: for what was read, so a new read clears them.
  const [acknowledged, setAcknowledged] = useState<ReadonlySet<string>>(new Set());
  const [shown, setShown] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const [removing, setRemoving] = useState(false);
  // Review is its tools; Settings its limits, hook and masking; Recordings its recorded calls.
  const [tab, setTab] = useState<"review" | "recordings" | "settings">("review");

  const take = (d: UpstreamDetail) => {
    setDetail(d);
    setPicked(new Set(offeredKeys(reviewRows(d))));
    setAcknowledged(new Set());
  };
  const read = useCallback(async () => {
    setBusy(true);
    setError(null);
    try {
      take(await gatewayApi.upstream(upstream.id));
    } catch (e) {
      setError(said(e));
    } finally {
      setBusy(false);
    }
  }, [upstream.id]);
  useEffect(() => {
    void read();
  }, [read]);

  if (!detail) {
    return (
      <div className="border-t border-line bg-panel-2 px-5 py-3">
        {error ? <ErrorNote error={error} /> : <Connecting shape="lines" rows={3} label={`Reading what ${upstream.name} lists`} />}
      </div>
    );
  }
  const rows = reviewRows(detail);
  // "Tick all" leaves out what can't be pinned as it stands: findings not yet acknowledged, or hidden characters.
  const pinnable = rows.filter((r) => r.hash && !refusedRow(r) && (!needsAcknowledgement(r) || acknowledged.has(rowKey(r))));
  const withFindings = rows.filter((r) => r.hash && (refusedRow(r) || needsAcknowledgement(r)) && !pinnable.includes(r));
  const blocked = blockedRows(rows, picked, acknowledged);
  const flip = (set: (f: (p: ReadonlySet<string>) => ReadonlySet<string>) => void, key: string) =>
    set((p) => {
      const next = new Set(p);
      if (!next.delete(key)) next.add(key);
      return next;
    });
  const toggle = (key: string) => flip(setPicked, key);
  const pin = async () => {
    setBusy(true);
    setError(null);
    setNote(null);
    try {
      take(await gatewayApi.review(upstream.id, reviewBody(rows, picked, acknowledged)));
      setNote("Pinned. Agents are offered exactly what's ticked.");
      await refresh();
    } catch (e) {
      if (e instanceof ApiError && e.status === 409 && e.code === "moved") {
        // It changed between reading and pinning: nothing was pinned. Read it again, and start
        // from what's offered (nothing that moved stays ticked unread).
        await read();
        setNote(`${upstream.name} changed what it lists while you were reading, so nothing was pinned. This is what it lists now: read it again.`);
      } else if (e instanceof ApiError && e.status === 409 && (e.code === "unacknowledged" || e.code === "hidden_characters")) {
        // A tool's findings aren't the ones read here (what it shadows moved too): read them again.
        await read();
        setNote(`A tool's findings changed while you were reading, so nothing was pinned. These are its findings now: read them again.`);
      } else {
        setError(said(e));
      }
    } finally {
      setBusy(false);
    }
  };
  // A curation changes how one pin is offered, and nothing else that was read here.
  const curated = (c: CuratedTool | CuratedItem) => {
    setDetail((d) => {
      if (!d) return d;
      if (!("kind" in c)) return { ...d, tools: d.tools.map((x) => (x.name === c.name ? { ...x, listed_as: c.listed_as, action: c.action, curation: c.curation } : x)) };
      const field = c.kind === "prompt" ? "prompts" : "resources";
      return { ...d, [field]: (d[field] ?? []).map((x) => (x.name === c.name ? { ...x, listed_as: c.listed_as, curation: c.curation } : x)) };
    });
    void refresh();
  };
  const count = pinnable.filter((r) => picked.has(rowKey(r))).length;
  const onlyTools = rows.every((r) => r.kind === "tool");
  return (
    <div className="space-y-4 border-t border-line bg-panel-2 px-5 py-4 text-[12px]">
      <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-subtle">
        <span>{detail.auth === "oauth" ? "each person's own sign-in" : detail.credential ? `shared credential in ${detail.credential.header}${detail.credential.scheme ? ` (${detail.credential.scheme})` : ""}` : "no credential"}</span>
        {detail.oauth?.issuer && <span className="min-w-0 truncate font-mono">{detail.oauth.issuer}</span>}
        {detail.protocol && <span className="font-mono">MCP {detail.protocol}</span>}
        <span>
          {detail.reviewed_at ? (
            <>
              reviewed {relative(detail.reviewed_at)} by <span className="font-mono">{detail.reviewed_by ?? "someone"}</span>
            </>
          ) : (
            "never reviewed"
          )}
        </span>
        <button
          onClick={() => {
            // What the last pin said is about what was read then.
            setNote(null);
            void read();
          }}
          disabled={busy}
          className={`${btn} ml-auto`}
        >
          <RefreshCw className="size-3.5" strokeWidth={1.5} /> Read again
        </button>
      </div>
      <div role="tablist" aria-label={`${upstream.name}'s admin`} className="flex gap-1 border-b border-line">
        {(["review", "recordings", "settings"] as const).map((t) => (
          <button
            key={t}
            role="tab"
            aria-selected={tab === t}
            onClick={() => setTab(t)}
            className={`-mb-px border-b px-2 py-1 text-[12px] ${tab === t ? "border-accent text-fg" : "border-transparent text-subtle hover:text-muted"}`}
          >
            {t === "review" ? "Review" : t === "recordings" ? "Recordings" : "Settings"}
          </button>
        ))}
      </div>
      {tab === "recordings" ? (
        <Recordings upstream={upstream} recording={detail.recording ?? null} onChanged={(recording) => setDetail((d) => d && { ...d, recording })} />
      ) : tab === "settings" ? (
        <>
          <Health upstream={upstream} limits={detail.limits ?? NO_LIMITS} stats={detail.stats} onLimited={(limits) => setDetail((d) => d && { ...d, limits })} />
          <Hook upstream={upstream} hook={detail.hook ?? null} stats={detail.stats} onChanged={(hook) => setDetail((d) => d && { ...d, hook })} />
          <Mask upstream={upstream} mask={detail.mask ?? []} onChanged={(mask) => setDetail((d) => d && { ...d, mask })} />
        </>
      ) : (
        <>
      {!detail.reachable && (
        <p className="rounded-lg border border-line bg-panel px-3 py-2 text-muted">
          {upstream.name} couldn&apos;t be read just now, so nothing of it is offered: {detail.error ?? "it didn't answer"}
        </p>
      )}
      {note && (
        <p role="status" className="rise text-muted">
          {note}
        </p>
      )}
      {rows.length === 0 ? (
        detail.reachable && <p className="text-subtle">It lists no tools, prompts or resources.</p>
      ) : (
        <div className="overflow-hidden rounded-lg border border-line bg-panel">
          <p className="border-b border-line px-3 py-2 text-muted">
            What&apos;s ticked is what agents are offered after you pin. Read a definition before you tick it: a model reads it as written, and it&apos;s
            text from outside roll.
          </p>
          {KINDS.map(([kind, heading]) => {
            const of = rows.filter((r) => r.kind === kind);
            if (of.length === 0) return null;
            return (
              <section key={kind} aria-label={onlyTools ? undefined : heading} className="border-line not-first-of-type:border-t">
                {!onlyTools && <h4 className="border-b border-line px-3 py-1.5 text-[12px] text-subtle">{heading}</h4>}
                <ul className="divide-y divide-line">
                  {of.map((r) => (
                    <ToolRow
                      key={rowKey(r)}
                      upstream={upstream}
                      r={r}
                      picked={picked.has(rowKey(r))}
                      onPick={() => toggle(rowKey(r))}
                      open={shown === rowKey(r)}
                      onOpen={() => setShown((s) => (s === rowKey(r) ? null : rowKey(r)))}
                      onCurated={curated}
                      acknowledged={acknowledged.has(rowKey(r))}
                      onAcknowledge={() => flip(setAcknowledged, rowKey(r))}
                    />
                  ))}
                </ul>
              </section>
            );
          })}
        </div>
      )}
      {blocked.length > 0 && (
        <p className="text-muted">
          Not pinned until you untick or acknowledge: <span className="font-mono">{blocked.map((r) => r.name).join(", ")}</span>. Each one&apos;s findings are under it.
        </p>
      )}
      {withFindings.length > 0 && blocked.length === 0 && (
        <p className="text-subtle">
          Tick all leaves out {withFindings.length === 1 ? "a tool" : `${withFindings.length} tools`} with findings: <span className="font-mono">{withFindings.map((r) => r.name).join(", ")}</span>.
        </p>
      )}
      <div className="flex flex-wrap items-center gap-2">
        <button onClick={() => void pin()} disabled={busy || !detail.reachable || blocked.length > 0 || !reviewChanges(rows, picked)} className={primary}>
          {busy ? <span className="shimmer">Working…</span> : `Pin ${pinning(rows, picked)}`}
        </button>
        {pinnable.length > 1 && (
          <button onClick={() => setPicked(new Set(count === pinnable.length ? [] : pinnable.map(rowKey)))} disabled={busy} className={btn}>
            {count === pinnable.length ? "Untick all" : "Tick all"}
          </button>
        )}
        {!removing && (
          <button onClick={() => setRemoving(true)} className={`${btn} ml-auto`}>
            Remove server
          </button>
        )}
      </div>
      <ErrorNote error={error} />
      {detail.auth === "oauth" && (
        <EnterpriseSignIn
          upstream={upstream}
          ema={detail.oauth?.ema ?? null}
          refusals={detail.stats?.ema_refusals ?? 0}
          lastRefusal={detail.stats?.last_ema_refusal ?? null}
          onSet={(u) => setDetail((d) => d && { ...d, oauth: u.oauth })}
        />
      )}
      {detail.auth === "oauth" && <Connected upstream={upstream} />}
      {removing && (
        <Confirm
          word={upstream.name}
          action="Remove server"
          busy={busy}
          onCancel={() => setRemoving(false)}
          onConfirm={() => {
            setBusy(true);
            setError(null);
            gatewayApi
              .remove(upstream.id)
              .then(async () => {
                onGone();
                await refresh();
              })
              .catch((e) => {
                setError(said(e));
                setBusy(false);
              });
          }}
        >
          Removes <span className="font-mono text-fg">{upstream.name}</span>, what was pinned of it and everyone&apos;s sign-in to it. Agents stop being offered
          its tools, prompts and resources at once.
        </Confirm>
      )}
        </>
      )}
    </div>
  );
}

const count = (n: number) => n.toLocaleString("en-US");
const took = (ms: number | null) => (ms === null ? "–" : ms < 1000 ? `${ms} ms` : `${(ms / 1000).toFixed(1)} s`);

const bytes = (n: number) => (n < 1024 ? `${n} B` : n < 1 << 20 ? `${(n / 1024).toFixed(1)} KiB` : `${(n / (1 << 20)).toFixed(1)} MiB`);

/**
 * One upstream's recorded calls (docs/mcp.md, "Recording an upstream's calls"): turning it on or
 * off with how long records are kept (the operator's, or the project admins'), the list (who
 * called what and how it went), and one record read: a reveal, audited, its text the upstream's
 * own words, shown escaped and never as HTML.
 */
function Recordings({ upstream, recording, onChanged }: { upstream: Upstream; recording: UpstreamRecording | null; onChanged: (r: UpstreamRecording | null) => void }) {
  const [list, setList] = useState<RecordingList | null>(null);
  const [open, setOpen] = useState<RecordedContent | null>(null);
  const [days, setDays] = useState(String(recording?.retention_days ?? RETENTION_DEFAULT));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const load = useCallback(async () => {
    try {
      setList(await gatewayApi.recordings(upstream.id));
    } catch (e) {
      setError(said(e));
    }
  }, [upstream.id]);
  useEffect(() => {
    void load();
  }, [load]);
  const run = async (f: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await f();
    } catch (e) {
      setError(said(e));
    } finally {
      setBusy(false);
    }
  };
  const problem = retentionProblem(days);
  const on = () =>
    run(async () => {
      const n = Number(days.trim());
      // The number counts for what's kept already too, also when recording was off in between.
      if (!(recording && n >= recording.retention_days) && !(await askOlderCalls(upstream.id, n))) return setDays(String(recording?.retention_days ?? RETENTION_DEFAULT));
      const up = await gatewayApi.setRecording(upstream.id, n);
      onChanged(up.recording ?? null);
      await load();
    });
  const off = () =>
    run(async () => {
      await gatewayApi.stopRecording(upstream.id);
      onChanged(null);
      await load();
    });
  const read = (rec: string) =>
    run(async () => {
      setOpen(await gatewayApi.recording(upstream.id, rec));
    });
  const records = list?.records ?? [];
  return (
    <section aria-label={`${upstream.name}'s recordings`} className="space-y-3">
      <p className="text-muted">
        {recording ? (
          <>
            Its calls are recorded, each kept {recording.retention_days} days (since {relative(recording.set_at)}, by {recording.set_by}).
          </>
        ) : (
          "Its calls aren't recorded."
        )}{" "}
        A record keeps what a call sent, with credentials taken out, and what it answered, sealed; reading one is a reveal, and it&apos;s in the audit log.
      </p>
      <form
        className="flex flex-wrap items-end gap-3"
        onSubmit={(e) => {
          e.preventDefault();
          void on();
        }}
      >
        <Field label="Kept (days)">
          <input value={days} onChange={(e) => setDays(e.target.value)} inputMode="numeric" aria-label={`Days ${upstream.name}'s records are kept`} className={`${input} w-24 font-mono text-[12px] tabular-nums`} />
        </Field>
        <button type="submit" disabled={busy || problem !== null} className={btn}>
          {busy ? <span className="shimmer">Saving…</span> : recording ? "Save" : "Record its calls"}
        </button>
        {recording && (
          <button type="button" onClick={() => void off()} disabled={busy} className={btn}>
            Stop recording
          </button>
        )}
        {problem && <span className="text-subtle">{problem}</span>}
      </form>
      <ErrorNote error={error} />
      {list?.whose === "own" && <p className="text-subtle">Your own calls only.</p>}
      {list && records.length === 0 ? (
        <p className="text-subtle">No records.</p>
      ) : (
        <ul className="divide-y divide-line overflow-hidden rounded-lg border border-line bg-panel">
          {records.map((r) => (
            <li key={r.id} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2">
              <span className="text-subtle">{relative(r.at)}</span>
              <span className="font-mono text-fg">
                {r.kind} {r.name}
              </span>
              <span className="font-mono text-muted">{recordedCaller(r.caller)}</span>
              <span className={r.outcome === "answered" ? "text-muted" : "text-danger"}>{r.outcome}</span>
              <span className="font-mono text-subtle tabular-nums">{took(r.duration_ms)}</span>
              <span className="font-mono text-subtle tabular-nums">
                {bytes(r.bytes)}
                {r.cut_bytes > 0 && `, ${bytes(r.cut_bytes)} cut`}
              </span>
              {sensitiveCounts(r.sensitive) && (
                <span title="Sensitive data found in what it sent and answered, by kind: never a value" className="font-mono text-muted tabular-nums">
                  {sensitiveCounts(r.sensitive)}
                </span>
              )}
              <button onClick={() => void read(r.id)} disabled={busy} className={`${btn} ml-auto`} aria-label={`Read record ${r.id}`}>
                Read
              </button>
            </li>
          ))}
        </ul>
      )}
      {open && (
        <div aria-label={`Record ${open.id}`} className="rise space-y-2 rounded-lg border border-line bg-panel px-3 py-2">
          <p className="text-muted">
            <span className="font-mono text-fg">{open.id}</span>: {open.method} {open.outcome} (HTTP {open.status}) in {took(open.duration_ms)}, by {recordedCaller(open.caller)}
            {open.audit && (
              <>
                ; audit row <span className="font-mono">{open.audit}</span>
              </>
            )}
            {open.cut_bytes > 0 && `; ${bytes(open.cut_bytes)} cut past what a record keeps`}
            {sensitiveCounts(open.sensitive) && `; it carried ${sensitiveCounts(open.sensitive)}`}
          </p>
          <h5 className="text-[12px] text-subtle">What it sent (credentials taken out)</h5>
          <pre className="max-h-64 overflow-auto font-mono text-[12px] break-all whitespace-pre-wrap text-fg">{recordedText(open.content.arguments)}</pre>
          <h5 className="text-[12px] text-subtle">What it answered (the server&apos;s words, from outside roll)</h5>
          <pre className="max-h-96 overflow-auto font-mono text-[12px] break-all whitespace-pre-wrap text-fg">{recordedText(open.content.answer)}</pre>
        </div>
      )}
    </section>
  );
}

const FAILED: Record<NonNullable<UpstreamStats["last_error"]>["kind"], string> = {
  tool_error: "the server's own error",
  unreachable: "it couldn't be reached",
  limited: "held back by a limit",
};

/**
 * One upstream's limits and how its calls went lately (the operator's, or its project's admins'). The limits are how many
 * calls roll lets through a minute, in all and for each caller; the counts are the node's that
 * answered, since each node keeps its own. A last error may be the server's own words: text.
 */
function Health({ upstream, limits, stats, onLimited }: { upstream: Upstream; limits: Limits; stats?: UpstreamStats; onLimited: (l: Limits) => void }) {
  const [all, setAll] = useState(limits.calls_per_minute?.toString() ?? "");
  const [each, setEach] = useState(limits.per_caller_per_minute?.toString() ?? "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const change = limitsChange(limits, { all, each });
  const off = limitField(all) === undefined || limitField(each) === undefined;
  const save = async () => {
    if (!change) return;
    setBusy(true);
    setError(null);
    try {
      onLimited((await gatewayApi.limit(upstream.id, change)).limits ?? NO_LIMITS);
    } catch (e) {
      setError(said(e));
    } finally {
      setBusy(false);
    }
  };
  const tiles: [label: string, value: string][] = stats
    ? [
        ["Calls", count(stats.calls)],
        ["Tool errors", count(stats.tool_errors)],
        ["Unreachable", count(stats.unreachable)],
        ["Limited", count(stats.limited)],
        ["p50", took(stats.p50_ms)],
        ["p95", took(stats.p95_ms)],
      ]
    : [];
  const number = `${input} w-24 font-mono text-[12px] tabular-nums`;
  return (
    <section aria-label={`${upstream.name}'s limits and health`} className="space-y-3">
      {stats && (
        <div className="space-y-1.5">
          <dl className="grid grid-cols-3 gap-px overflow-hidden rounded-lg border border-line bg-line sm:grid-cols-6">
            {tiles.map(([label, value]) => (
              <div key={label} className="min-w-0 bg-panel px-3 py-2">
                <dt title={label} className="truncate text-[12px] text-subtle">{label}</dt>
                <dd title={value} className="mt-0.5 truncate font-mono text-[13px] text-fg tabular-nums">{value}</dd>
              </div>
            ))}
          </dl>
          <p className="text-subtle">
            The last {stats.window_minutes} minutes, on the node that answered: each node counts its own.
            {stats.last_error && stats.last_error_at !== null && (
              <>
                {" "}
                Last failed {relative(stats.last_error_at)} ({FAILED[stats.last_error.kind]}): <span className="break-words text-muted">{lastErrorText(stats.last_error)}</span>
              </>
            )}
          </p>
        </div>
      )}
      <form
        className="flex flex-wrap items-end gap-3"
        onSubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        <Field label="Calls a minute, in all">
          <input value={all} onChange={(e) => setAll(e.target.value)} placeholder="no limit" inputMode="numeric" aria-label={`Calls a minute to ${upstream.name}, in all`} className={number} autoComplete="off" />
        </Field>
        <Field label="Calls a minute, for each caller">
          <input value={each} onChange={(e) => setEach(e.target.value)} placeholder="no limit" inputMode="numeric" aria-label={`Calls a minute to ${upstream.name}, for each caller`} className={number} autoComplete="off" />
        </Field>
        <button type="submit" disabled={busy || !change} className={btn}>
          {busy ? <span className="shimmer">Saving…</span> : "Save limits"}
        </button>
        <span className="min-w-0 basis-full text-subtle sm:basis-auto">
          {off ? "A limit is a whole number from 1 to 100,000, or empty for none." : "Past a limit a call is told when to come back (429) and never reaches the server. Each node allows its share."}
        </span>
        <ErrorNote error={error} />
      </form>
    </section>
  );
}

/**
 * One upstream's hook (docs/mcp.md, "Hooks"): an https endpoint of the operator's (or the
 * project admins') that roll asks before each call is sent and about its answer, which may allow,
 * refuse or redact. Its signing secret is shown once, when it's set; a hook that doesn't answer in
 * 2 s, or answers otherwise, refuses the call.
 */
function Hook({ upstream, hook, stats, onChanged }: { upstream: Upstream; hook: UpstreamHook | null; stats?: UpstreamStats; onChanged: (h: UpstreamHook | null) => void }) {
  const [url, setUrl] = useState("");
  const [secret, setSecret] = useShownOnce<string>("the hook's signing secret");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const problem = url.trim() ? hookUrlProblem(url) : null;
  const run = async (f: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await f();
    } catch (e) {
      setError(said(e));
    } finally {
      setBusy(false);
    }
  };
  const set = () =>
    run(async () => {
      const made = await gatewayApi.setHook(upstream.id, url.trim());
      setSecret(made.secret, { name: `${upstream.name}'s hook`, unseen: "its signing secret", end: () => gatewayApi.removeHook(upstream.id).then(() => onChanged(null)) });
      setUrl("");
      onChanged(made.hook);
    });
  const off = async () => {
    if (!(await confirmAction("Take the hook off? Calls go through without your check from the next one on, and its secret stops working.", { action: "Take it off", danger: false }))) return;
    await run(async () => {
      await gatewayApi.removeHook(upstream.id);
      setSecret(undefined);
      onChanged(null);
    });
  };
  const decided = stats && (stats.hook_denied || stats.hook_failed || stats.hook_redacted);
  return (
    <section aria-label={`${upstream.name}'s hook`} className="space-y-2">
      <p className="text-muted">
        {hook ? (
          <>
            Every call is checked by the hook at <span className="font-mono text-[12px] text-fg">{hook.origin}</span> before it&apos;s sent, and its answer
            after (set {relative(hook.set_at)} by {hook.set_by}).
          </>
        ) : (
          "No hook: calls aren't checked by an endpoint of yours."
        )}
        {decided ? ` Since the node started it refused ${count(stats.hook_denied ?? 0)}, failed on ${count(stats.hook_failed ?? 0)} (so refused) and redacted ${count(stats.hook_redacted ?? 0)}.` : ""}
        {stats?.last_hook_failure && <> Last failed {relative(stats.last_hook_failure.at)}: {stats.last_hook_failure.text}</>}
      </p>
      {secret && (
        <p role="status" className="rise rounded-lg border border-line bg-panel px-3 py-2 text-muted">
          Its signing secret, shown this once: <code className="font-mono text-[12px] break-all text-fg select-all">{secret}</code>. Each request carries
          webhook-id, webhook-timestamp and webhook-signature (Standard Webhooks).
        </p>
      )}
      <form
        className="flex flex-wrap items-end gap-3"
        onSubmit={(e) => {
          e.preventDefault();
          void set();
        }}
      >
        <Field label={hook ? "Replace it (a new secret)" : "Hook URL"}>
          <input value={url} onChange={(e) => setUrl(e.target.value)} placeholder="https://hooks.example/roll" aria-label={`Hook URL for ${upstream.name}`} className={`${input} w-72 font-mono text-[12px]`} autoComplete="off" />
        </Field>
        <button type="submit" disabled={busy || !url.trim() || problem !== null} className={btn}>
          {busy ? <span className="shimmer">Saving…</span> : "Set hook"}
        </button>
        {hook && (
          <button type="button" onClick={() => void off()} disabled={busy} className={btn}>
            Take it off
          </button>
        )}
        <span className="min-w-0 basis-full text-subtle sm:basis-auto">
          {problem ?? "It may allow, refuse or redact a call, never widen one. One that doesn't answer in 2 s, or answers otherwise, refuses the call."}
        </span>
        <ErrorNote error={error} />
      </form>
    </section>
  );
}

/**
 * What's masked in one upstream's answers (docs/mcp.md, "Sensitive data in the gateway"): the
 * kinds of sensitive data written as roll's words before its hook, its recording or a model reads
 * them. Every kind is found and marks the token private whether it's masked or not.
 */
function Mask({ upstream, mask, onChanged }: { upstream: Upstream; mask: SensitiveKind[]; onChanged: (m: SensitiveKind[]) => void }) {
  const [picked, setPicked] = useState<ReadonlySet<SensitiveKind>>(() => new Set(mask));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const changed = SENSITIVE_KINDS.some(({ kind }) => picked.has(kind) !== mask.includes(kind));
  const save = async () => {
    setBusy(true);
    setError(null);
    try {
      const up = await gatewayApi.setMask(
        upstream.id,
        SENSITIVE_KINDS.filter(({ kind }) => picked.has(kind)).map(({ kind }) => kind),
      );
      onChanged(up.mask ?? []);
    } catch (e) {
      setError(said(e));
    } finally {
      setBusy(false);
    }
  };
  const named = SENSITIVE_KINDS.filter(({ kind }) => mask.includes(kind)).map(({ label }) => label);
  return (
    <section aria-label={`${upstream.name}'s masking`} className="space-y-2">
      <p className="text-muted">
        {named.length ? `Masked in its answers before its hook, its recording or a model reads them: ${named.join(", ")}.` : "Nothing is masked in its answers."} Sensitive
        data it answers is still found, counted in the audit log, and marks the token private for the flow guard.
      </p>
      <form
        className="flex flex-wrap items-center gap-3"
        onSubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        {SENSITIVE_KINDS.map(({ kind, label, masked }) => (
          <label key={kind} className="flex items-center gap-1.5 text-muted">
            <input
              type="checkbox"
              checked={picked.has(kind)}
              onChange={(e) =>
                setPicked((p) => {
                  const next = new Set(p);
                  if (e.target.checked) next.add(kind);
                  else next.delete(kind);
                  return next;
                })
              }
            />
            {label} <span className="font-mono text-[12px] text-subtle">{masked}</span>
          </label>
        ))}
        <button type="submit" disabled={busy || !changed} className={btn}>
          {busy ? <span className="shimmer">Saving…</span> : "Save masking"}
        </button>
        <ErrorNote error={error} />
      </form>
    </section>
  );
}

function ToolRow({
  upstream,
  r,
  picked,
  onPick,
  open,
  onOpen,
  onCurated,
  acknowledged,
  onAcknowledge,
}: {
  upstream: Upstream;
  r: ReviewRow;
  picked: boolean;
  onPick: () => void;
  open: boolean;
  onOpen: () => void;
  onCurated: (c: CuratedTool | CuratedItem) => void;
  acknowledged: boolean;
  onAcknowledge: () => void;
}) {
  const held = r.state === "changed" || r.state === "gone" || r.state === "unreachable";
  const listedAs = r.listedAs ?? `${upstream.name}__${r.name}`;
  const template = r.kind === "resource" && typeof (r.now ?? r.pinned)?.uriTemplate === "string";
  return (
    <li>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2">
        <input
          type="checkbox"
          checked={picked && Boolean(r.hash)}
          disabled={!r.hash || (refusedRow(r) && !picked)}
          onChange={onPick}
          aria-label={r.kind === "tool" ? `Offer ${listedAs}` : `Offer ${r.kind} ${listedAs}`}
        />
        <button onClick={onOpen} aria-expanded={open} className="flex min-h-6 min-w-0 items-center gap-1.5 text-left">
          <ChevronRight className={`size-3.5 shrink-0 text-subtle transition-transform duration-150 motion-reduce:transition-none ${open ? "rotate-90" : ""}`} strokeWidth={1.5} />
          <span className="min-w-0 truncate font-mono text-fg">{listedAs}</span>
        </button>
        {r.action && <ActionChip action={r.action} />}
        {template && <span className="shrink-0 rounded border border-line px-1.5 font-mono text-[12px] text-muted">template</span>}
        {r.curation?.alias && (
          <span className="text-subtle">
            the server&apos;s <span className="font-mono">{r.name}</span>
          </span>
        )}
        {r.action && r.pinnedAction && r.pinnedAction !== r.action && (
          <span className="text-subtle">
            its annotations say <span className="font-mono">{r.pinnedAction}</span>
          </span>
        )}
        {r.curation?.resource_arg && (
          <span className="text-subtle">
            by <span className="font-mono">{r.curation.resource_arg}</span>
          </span>
        )}
        {r.curation?.constraints && Object.keys(r.curation.constraints).length > 0 && (
          <span className="text-subtle">
            within <span className="font-mono">{Object.keys(r.curation.constraints).join(", ")}</span>
          </span>
        )}
        {r.curation?.hidden && <span className="text-fg">hidden</span>}
        <span className={`ml-auto ${held ? "text-fg" : r.state === "offered" ? "text-muted" : "text-subtle"}`}>
          {STATE_LABEL[r.state]}
          {r.state === "skipped" && r.reason ? `: ${r.reason}` : ""}
        </span>
      </div>
      {r.findings && r.findings.length > 0 && <Findings r={r} listedAs={listedAs} acknowledged={acknowledged} onAcknowledge={onAcknowledge} />}
      {open && r.pinned && <Curate upstream={upstream} r={r} onCurated={onCurated} />}
      {open && <Definition r={r} />}
    </li>
  );
}

/**
 * How a pinned tool, prompt or resource is offered (the operator's, or its project's admins'): under another name, or
 * hidden. A tool also takes a description in their own words beside the server's, a stricter
 * action than its annotations gave it (never a looser one: only stricter ones are offered), or
 * one of its string arguments marked as what a call is about, so a token's rule can name the
 * values it may be called for, or named sets of constraints on its arguments, so a rule can reach
 * only the calls within one. It's kept beside the pin, so saving it neither unpins it nor reads
 * the server again, and rules and calls still name it by its own name.
 */
function Curate({ upstream, r, onCurated }: { upstream: Upstream; r: ReviewRow; onCurated: (c: CuratedTool | CuratedItem) => void }) {
  const was = r.curation ?? NO_CURATION;
  const setsId = useId();
  const [alias, setAlias] = useState(was.alias ?? "");
  const [description, setDescription] = useState(was.description ?? "");
  const [hidden, setHidden] = useState(was.hidden);
  const [action, setAction] = useState<ToolAction | null>(was.action ?? null);
  const [resourceArg, setResourceArg] = useState<string | null>(was.resource_arg ?? null);
  const [constraints, setConstraints] = useState(constraintsText(was.constraints));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Not JSON: nothing is sent until it is (roll checks the sets against the pinned schema).
  const sets = constraintsField(constraints);
  const change = sets === undefined ? null : curationChange(was, { alias, description, hidden, action, resourceArg, constraints: sets });
  // The string arguments roll read from the pinned schema, and the one marked now if a later
  // review dropped it (so it can still be seen and cleared).
  const args = r.resourceArgs ?? [];
  const markable = was.resource_arg && !args.includes(was.resource_arg) ? [was.resource_arg, ...args] : args;
  const pinnedAs = r.pinnedAction ?? r.action ?? "write";
  // Only stricter ones, and the one it's held at now if a later review's annotations overtook it.
  const stricter = stricterThan(pinnedAs);
  const held = was.action && !stricter.includes(was.action) ? [was.action, ...stricter] : stricter;
  const own = typeof r.pinned?.description === "string" ? r.pinned.description : "";
  const save = async () => {
    if (!change) return;
    setBusy(true);
    setError(null);
    try {
      // A prompt's or resource's curation is its alias and whether it's hidden: nothing else of the form moves for one.
      onCurated(r.kind === "tool" ? await gatewayApi.curate(upstream.id, r.name, change) : await gatewayApi.curateItem(upstream.id, r.kind, r.name, change));
    } catch (e) {
      setError(said(e));
    } finally {
      setBusy(false);
    }
  };
  const mono = `${input} w-full font-mono text-[12px]`;
  return (
    <form
      className="space-y-3 border-t border-line px-3 py-3"
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      <div className="grid gap-3 sm:grid-cols-2">
        <Field label="Listed as" hint={`Empty lists it as ${r.name}. Rules and calls name it ${r.name} either way.`}>
          <span className="flex items-center gap-1.5">
            <span className="shrink-0 font-mono text-[12px] text-subtle">{upstream.name}__</span>
            <input value={alias} onChange={(e) => setAlias(e.target.value)} placeholder={r.name} aria-label={`Alias for ${r.name}`} className={mono} spellCheck={false} autoComplete="off" />
          </span>
        </Field>
        <label className="flex items-center gap-2 self-center text-muted">
          <input type="checkbox" checked={hidden} onChange={(e) => setHidden(e.target.checked)} aria-label={`Hide ${r.name}`} />
          Hidden: it stays pinned, and is neither listed nor {r.kind === "tool" ? "callable" : "read"}
        </label>
        {r.kind === "tool" && held.length > 0 && (
          <Field label="Decided as" hint={`Its annotations say ${pinnedAs}. A token needs the action you choose to call it; a tool is only ever made stricter.`}>
            <select value={action ?? ""} onChange={(e) => setAction((e.target.value || null) as ToolAction | null)} aria-label={`Action for ${r.name}`} className={`${input} font-mono text-[12px]`}>
              <option value="">{pinnedAs} (as pinned)</option>
              {held.map((a) => (
                <option key={a} value={a}>
                  {a}
                </option>
              ))}
            </select>
          </Field>
        )}
        {r.kind === "tool" && markable.length > 0 && (
          <Field
            label="A call is about"
            hint={
              resourceArg
                ? `A token's rule can name the ${resourceArg} values it may call ${r.name} for (${r.name}:acme/site); a call without ${resourceArg} is refused. A rule for the tool alone still reaches every value.`
                : "Mark one string argument, and a token's rule can name the values it may call the tool for."
            }
          >
            <select value={resourceArg ?? ""} onChange={(e) => setResourceArg(e.target.value || null)} aria-label={`Resource argument for ${r.name}`} className={`${input} font-mono text-[12px]`}>
              <option value="">the tool alone</option>
              {markable.map((a) => (
                <option key={a} value={a}>
                  {a}
                </option>
              ))}
            </select>
          </Field>
        )}
      </div>
      {r.kind === "tool" && (
        <Field
          label="Argument constraints"
          hintId={setsId}
          hint={
            sets === undefined
              ? "This isn't a JSON object of sets yet."
              : `Named sets on its top-level arguments, each one_of, min, max, glob or absent: true. A token's rule "within": "<set>" reaches only calls that meet every constraint of the set (others fall to its other rules), and a guardrail "outside": "<set>" refuses the ones that don't. Empty is none.`
          }
        >
          <textarea
            value={constraints}
            onChange={(e) => setConstraints(e.target.value)}
            rows={constraints ? 5 : 2}
            placeholder={'{"small": {"amount": {"max": 500}}}'}
            aria-label={`Argument constraints for ${r.name}`}
            aria-invalid={sets === undefined}
            aria-describedby={sets === undefined ? setsId : undefined}
            className={`${mono} resize-y leading-5`}
            spellCheck={false}
          />
        </Field>
      )}
      {r.kind === "tool" && (
        <div className="grid gap-3 sm:grid-cols-2">
          <Field label="Your description" hint="What a model reads instead of the server's. Empty uses the server's own.">
            <textarea value={description} onChange={(e) => setDescription(e.target.value)} rows={4} maxLength={2048} aria-label={`Description for ${r.name}`} className={`${input} w-full resize-y text-[12px] leading-5`} />
          </Field>
          <div className="min-w-0 space-y-1">
            <span className="block text-[12px] text-subtle">The server&apos;s own description</span>
            <pre aria-label={`The server's description of ${r.name}`} className="max-h-40 overflow-auto rounded-md border border-line-2 bg-raised px-2 py-1.5 font-mono text-[12px] leading-5 whitespace-pre-wrap break-words text-muted">
              {own ? seen(own) : "It has none."}
            </pre>
          </div>
        </div>
      )}
      <div className="flex items-center gap-2">
        <button type="submit" disabled={busy || !change} className={btn}>
          {busy ? <span className="shimmer">Saving…</span> : "Save how it's offered"}
        </button>
        <ErrorNote error={error} />
      </div>
    </form>
  );
}

/**
 * A tool's definition, as text and nothing else: never HTML, never a link (it's the upstream's
 * own words, and a model's instructions if it's pinned). A changed one shows what was pinned
 * against what it lists now, line by line.
 */
const FINDING_LABEL: Record<FindingKind, string> = {
  hidden_characters: "hidden characters",
  instructions: "instructions to the model",
  shadowing: "names or replaces another tool",
  links: "link or address",
  asks_for_context: "asks for the conversation",
  outsized: "outsized",
};

/**
 * What roll's scan found in a tool's definition (docs/mcp.md, "Scanned before pinning"), next to the tool. Each span is
 * text from outside roll, escaped by roll and shown as text only (never HTML or markdown). One with findings that changed
 * or is new is pinned only once the reviewer acknowledges them; hidden characters can't be acknowledged.
 */
function Findings({ r, listedAs, acknowledged, onAcknowledge }: { r: ReviewRow; listedAs: string; acknowledged: boolean; onAcknowledge: () => void }) {
  const refused = refusedRow(r);
  return (
    <div className="border-t border-line px-3 py-2" aria-label={`Findings for ${listedAs}`}>
      <ul className="space-y-1">
        {(r.findings ?? []).map((f, i) => (
          <li key={i} className="flex min-w-0 flex-wrap gap-x-2">
            <span className={f.kind === "hidden_characters" ? "text-danger" : "text-fg"}>{FINDING_LABEL[f.kind] ?? f.kind}</span>
            <span className="font-mono text-subtle">{seen(f.field)}</span>
            <code className="min-w-0 font-mono break-all text-muted">{seen(f.span)}</code>
          </li>
        ))}
      </ul>
      {refused ? (
        <p className="mt-1.5 text-muted">It holds characters nobody reviewing it can see, so roll won&apos;t pin it. Its vendor fixes the definition.</p>
      ) : (
        needsAcknowledgement(r) && (
          <label className="mt-1.5 flex items-center gap-2 text-muted">
            <input type="checkbox" checked={acknowledged} onChange={onAcknowledge} aria-label={`I've read the findings for ${listedAs}`} />
            I&apos;ve read these findings: pin it with them.
          </label>
        )
      )}
    </div>
  );
}

function Definition({ r }: { r: ReviewRow }) {
  const pre = "max-h-96 overflow-auto border-t border-line bg-bg px-3 py-2 font-mono text-[12px] leading-5 whitespace-pre-wrap break-words";
  if (r.state === "skipped") return <p className="border-t border-line px-3 py-2 text-subtle">roll can&apos;t pin it as it&apos;s listed, so it&apos;s never offered.</p>;
  if (r.state === "changed") {
    const lines = diffLines(definitionText(r.pinned, r.kind), definitionText(r.now, r.kind));
    return (
      <div className="border-t border-line">
        <p className="px-3 py-2 text-muted">
          Since its review: <span className="text-danger">− what was pinned</span>, <span className="text-ok">+ what it lists now</span>. Ticking it pins what it lists now.
        </p>
        <pre className={pre} aria-label="What changed">
          {lines.map((l, i) => (
            <span key={i} className={`block ${l.kind === "was" ? "text-danger" : l.kind === "now" ? "text-ok" : "text-muted"}`}>
              {l.kind === "was" ? "− " : l.kind === "now" ? "+ " : "  "}
              {l.text}
            </span>
          ))}
        </pre>
      </div>
    );
  }
  const text = definitionText(r.now ?? r.pinned, r.kind);
  return (
    <pre className={pre} aria-label={r.state === "new" ? "What it lists" : "What was pinned"}>
      {text || "It has a name and nothing else."}
    </pre>
  );
}

/**
 * An `oauth` upstream's enterprise-managed authorization (docs/mcp.md, "Through a person's enterprise sign-in"): people signed
 * in to roll through the SSO connection picked here get their token there with no Connect. The operator's alone; a
 * connection is offered only once its own toggle is on (Single sign-on), and the server's authorization server is read
 * and pinned when it's turned on.
 */
function EnterpriseSignIn({
  upstream,
  ema,
  refusals,
  lastRefusal,
  onSet,
}: {
  upstream: Upstream;
  ema: { connection: string; issuer: string } | null;
  refusals: number;
  lastRefusal: { at: number; text: string } | null;
  onSet: (u: Upstream) => void;
}) {
  const [connections, setConnections] = useState<SsoConnection[] | null>(null);
  const [picked, setPicked] = useState(ema?.connection ?? "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    accountsApi.ssoConnections().then(setConnections, () => setConnections([]));
  }, []);
  useEffect(() => setPicked(ema?.connection ?? ""), [ema?.connection]);
  const set = async (connection: string | null) => {
    setBusy(true);
    setError(null);
    try {
      onSet(await gatewayApi.setEma(upstream.id, connection));
    } catch (e) {
      setError(said(e));
    } finally {
      setBusy(false);
    }
  };
  const usable = (connections ?? []).filter((c) => c.ema || c.id === ema?.connection);
  const name = (id: string) => connections?.find((c) => c.id === id)?.name ?? id;
  return (
    <section aria-label={`${upstream.name}'s enterprise sign-in`} className="space-y-2">
      <h3 className="text-[12px] text-subtle">Enterprise sign-in</h3>
      <p className="text-subtle">
        {ema ? (
          <>
            People signed in to roll through <span className="text-fg">{name(ema.connection)}</span> get their token here with no Connect (ID-JAGs for{" "}
            <span className="font-mono">{ema.issuer}</span>). Anyone else connects themselves.
          </>
        ) : (
          "Off: everyone connects themselves. On, people signed in to roll through your identity provider get their token here without a browser."
        )}
      </p>
      {connections && usable.length === 0 && !ema ? (
        <p className="text-subtle">No single sign-on connection signs its people in to MCP servers yet: turn that on for one under Single sign-on first.</p>
      ) : (
        <div className="flex flex-wrap items-center gap-2">
          <select
            value={picked}
            onChange={(e) => setPicked(e.target.value)}
            disabled={busy || !connections}
            aria-label={`The single sign-on connection ${upstream.name} takes`}
            className={`${input} w-auto text-[12px]`}
          >
            <option value="">Choose a connection…</option>
            {usable.map((c) => (
              <option key={c.id} value={c.id}>
                {c.name}
              </option>
            ))}
          </select>
          <button onClick={() => void set(picked)} disabled={busy || !picked || picked === ema?.connection} className={btn}>
            {busy ? <span className="shimmer">Saving…</span> : ema ? "Use this one" : "Turn on"}
          </button>
          {ema && (
            <button onClick={() => void set(null)} disabled={busy} className={btn}>
              Turn off
            </button>
          )}
        </div>
      )}
      {refusals > 0 && lastRefusal && (
        <p className="text-subtle">
          {count(refusals)} sign-in{refusals === 1 ? "" : "s"} got no token here on this node; the last {relative(lastRefusal.at)}:{" "}
          <span className="break-words text-muted">{lastRefusal.text}</span>. They were asked to connect instead.
        </p>
      )}
      <ErrorNote error={error} />
    </section>
  );
}

/** Who signed in to an `oauth` upstream, and dropping one of them (never a token). */
function Connected({ upstream }: { upstream: Upstream }) {
  const [list, setList] = useState<UpstreamConnection[] | null>(null);
  const [asking, setAsking] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = useCallback(async () => {
    try {
      setList(await gatewayApi.connections(upstream.id));
    } catch (e) {
      setError(said(e));
    }
  }, [upstream.id]);
  useEffect(() => {
    void load();
  }, [load]);
  const drop = async (user: string) => {
    setError(null);
    try {
      await gatewayApi.drop(upstream.id, user);
      setAsking(null);
      await load();
    } catch (e) {
      setError(said(e));
    }
  };
  if (!list) return <ErrorNote error={error} />;
  return (
    <div className="space-y-2">
      <h3 className="text-[12px] text-subtle">Who is connected</h3>
      {list.length === 0 ? (
        <p className="text-subtle">Nobody yet.</p>
      ) : (
        <ul className="divide-y divide-line rounded-lg border border-line bg-panel">
          {list.map((c) => (
            <li key={c.user} className="flex flex-wrap items-center gap-3 px-3 py-2">
              <span className="font-mono text-fg">{c.handle}</span>
              <span className={c.state === "connected" ? "text-muted" : "text-fg"}>
                {c.state === "connected" ? `${c.via === "ema" ? "through enterprise sign-in" : "connected"} ${relative(c.connected_at)}` : c.state === "step_up" ? "needs to connect again for more scope" : "needs to connect again"}
              </span>
              {c.state === "reconnect" && c.why && <span className="min-w-0 truncate text-subtle">{c.why}</span>}
              <span className="ml-auto flex items-center gap-2">
                {asking === c.user ? (
                  <>
                    <span className="text-muted">Drop {c.handle}&apos;s sign-in?</span>
                    <button onClick={() => void drop(c.user)} className={btn}>
                      Drop
                    </button>
                    <button onClick={() => setAsking(null)} className={btn}>
                      Keep
                    </button>
                  </>
                ) : (
                  <button onClick={() => setAsking(c.user)} className={btn} aria-label={`Drop ${c.handle}`}>
                    Drop
                  </button>
                )}
              </span>
            </li>
          ))}
        </ul>
      )}
      <ErrorNote error={error} />
    </div>
  );
}
