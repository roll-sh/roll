import { HorizonMark } from "@roll/brand";
import { Boxes, Check, Copy, Database, ExternalLink, Eye, Inbox, ListChecks, Moon, Package, Pin, RefreshCw, RotateCcw, Search, Smartphone, SquareTerminal, Sun, Trash2, Waves, X, Zap, type LucideIcon } from "lucide-react";
import { type ReactNode, useEffect, useState } from "react";
import { appsApi, followShell as followAppsShell } from "@/lib/apps-api";
import { codeApi, type PreviewRead } from "@/lib/code-api";
import { Confirm } from "@/components/ui";
import { TerminalScreen } from "@/components/terminal-screen";
import { type RestorePoint, endpointSlower, type EndpointTime, a11yWords, checkSummary, seoWords, duration, followLogs, followShell, downloadFiles, openUrl, pageGroup, pageLabel, previewsApi, noteCropUrl, qrUrl, screenshotUrl, resourceId, thanMain, type CaughtMail, type PageCheck, type Preview, type TextDiff, type PreviewActivity, type PreviewVisitor, type PreviewKind, type PreviewShare, type PreviewWebhook, type RequestLine, type ServiceMetrics, type ErrorGroup, type TraceSummary, type TraceSpan, type RouteTime, type Repeated, UNTAKEN_STORIES } from "@/lib/previews-api";
import { workFromError } from "@/lib/preview-work";
import { verdict, type VerdictTarget } from "@/lib/preview-verdict";
import { isProblem, logFilter, logLevel } from "@/lib/preview-logs";
import { formatBytes } from "@/lib/roll-api";
import { Head, Label, Rows, Stat, Tabs } from "./inspector";
import { FeedbackForm, type PreviewFeedback } from "./preview-feedback";
import { replyBody, replyOf } from "@/lib/preview-replies";
import { FlowResults } from "./preview-flows";
import { MentionText, MentionTextarea } from "./preview-mentions";
import { NoteReplay } from "./preview-replay";
import { Sessions } from "./preview-sessions";
import { errorText, host, money, previewOf, since, STATE_LABEL, StateDot } from "./previews-common";
import { Connecting } from "../ui";
import { copyPlain } from "@/lib/clipboard";

/** Refuse a visual change (Chromatic's Deny): asks why in one line first, then refuses every page. */
function RefuseButton({ disabled, busy, onRefuse }: { disabled: boolean; busy: boolean; onRefuse: (why: string) => void }) {
  const [asking, setAsking] = useState(false);
  const [why, setWhy] = useState("");
  if (!asking) {
    return (
      <button type="button" disabled={disabled} onClick={() => setAsking(true)} className="h-6 shrink-0 rounded-md px-2 text-[11.5px] text-muted hover:text-fg disabled:opacity-40">
        Refuse
      </button>
    );
  }
  return (
    <form
      className="flex shrink-0 items-center gap-1"
      onSubmit={(ev) => {
        ev.preventDefault();
        onRefuse(why.trim());
        setAsking(false);
        setWhy("");
      }}
    >
      <input
        autoFocus
        value={why}
        maxLength={200}
        onChange={(ev) => setWhy(ev.target.value)}
        placeholder="Why, for the pull request's author"
        aria-label="Why it's refused"
        className="h-6 w-48 rounded-md border border-line-2 bg-transparent px-2 text-[11.5px] text-fg placeholder:text-subtle"
      />
      <button type="submit" disabled={disabled} className="h-6 rounded-md border border-line-2 px-2 text-[11.5px] text-danger hover:bg-fg/[0.05] disabled:opacity-40">
        {busy ? "Refusing…" : "Refuse"}
      </button>
    </form>
  );
}

/** "1 story", "3 stories". */
const storiesUntaken = (n: number) => (n === 1 ? "1 story" : `${n} stories`);

export const PREVIEW_KIND_ICON: Record<PreviewKind, LucideIcon> = {
  postgres: Database,
  redis: Zap,
  nosql: Boxes,
  stream: Waves,
  bucket: Package,
  queue: Inbox,
  tasks: ListChecks,
  search: Search,
};

const KIND_NAME: Record<PreviewKind, string> = {
  postgres: "Postgres",
  redis: "Redis",
  nosql: "NoSQL",
  stream: "Stream",
  bucket: "Bucket",
  queue: "Queue",
  tasks: "Tasks",
  search: "Search",
};

const small =
  "flex h-7 items-center gap-1.5 rounded-md border border-line-2 bg-raised px-2.5 text-[12px] text-muted inset-shadow-highlight transition-colors hover:border-line-3 hover:text-fg disabled:opacity-40";

const input = "h-7 rounded-md border border-line-2 bg-canvas px-2 font-mono text-[11.5px] outline-none transition-colors focus:border-accent/60";

type Act = <T>(fn: () => Promise<T>) => Promise<T>;

/**
 * One preview in the sheet over the Previews tab: its services and their URLs, its data
 * branches, cost, activity and logs, and what can be done to it.
 */
export function PreviewSheet({
  preview: p,
  names,
  masked,
  act,
  onChange,
  onClose,
  feedback,
  resolve,
  reviewPage,
  onFeedbackPosted,
}: {
  preview: Preview;
  /** A parent resource's name on the canvas, by `"<kind>:<ref>"`. */
  names: Map<string, string>;
  /** How many columns the project's rules mask, by `"<kind>:<ref>"`. */
  masked?: Map<string, number>;
  act: Act;
  onChange: (p: Preview) => void;
  onClose: () => void;
  /** A note from the preview page's feedback button, to post on the change. */
  feedback?: PreviewFeedback;
  /** A note the preview page's Resolve names (its review id), to resolve on the change. */
  resolve?: string;
  /** The page the preview page's Review opened roll for (its key, `""` the first): its review first. */
  reviewPage?: string;
  /** It was posted (the link that brought it is spent). */
  onFeedbackPosted?: () => void;
}) {
  const [tab, setTab] = useState<"Overview" | "Activity" | "Logs" | "Shell" | "Requests" | "Errors">("Overview");
  const [busy, setBusy] = useState<string | null>(null);
  // The data branch whose tables are open (`kind:parent`).
  const [browsing, setBrowsing] = useState<string | null>(null);
  // The service whose link is shown as a QR code, to open on a phone.
  const [phoneFor, setPhoneFor] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);
  const gone = p.desired === "deleted";
  const asleep = p.state === "sleeping";
  const metrics = useServiceMetrics(p);

  const run = async (key: string, fn: () => Promise<Preview>) => {
    setBusy(key);
    setError(null);
    try {
      onChange(await act(fn));
      return true;
    } catch (e) {
      setError(errorText(e));
      return false;
    } finally {
      setBusy(null);
    }
  };

  return (
    <>
      <Head
        tile={
          <span className="grid size-[30px] shrink-0 place-items-center rounded-md border border-line-2 bg-raised inset-shadow-highlight">
            <Eye className="size-3.5" />
          </span>
        }
        title={p.title}
        sub={
          <>
            <StateDot state={p.state} />
            {STATE_LABEL[p.state]} · <span className="truncate font-mono">{previewOf(p) || p.slug}</span>
          </>
        }
        actions={
          p.url && (
            <a
              href={openUrl(p)}
              target="_blank"
              rel="noreferrer"
              className="flex h-6 items-center gap-1 rounded-md border border-line-2 bg-raised px-2 text-[11px] text-muted inset-shadow-highlight hover:border-line-3 hover:text-fg"
            >
              Open <ExternalLink className="size-3.5" />
            </a>
          )
        }
        onClose={onClose}
      />
      <Tabs tabs={["Overview", "Activity", "Logs", "Shell", "Requests", "Errors"] as const} value={tab} onChange={setTab} />
      <div key={tab} className="rise flex-1 overflow-y-auto p-3 [scrollbar-width:none]">
        {tab === "Overview" ? (
          <>
            {p.error && <p className="mb-3 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-2 text-[11.5px] break-words whitespace-pre-line text-danger">{p.error}</p>}
            {feedback && (
              <div className="mb-3">
                <FeedbackForm preview={p} feedback={feedback} onPosted={onFeedbackPosted} />
              </div>
            )}
            {resolve && (
              <div className="mb-3">
                <NoteThread key={resolve} previewId={p.id} change={p.change} review={resolve} where={p} onDone={onFeedbackPosted} />
              </div>
            )}
            {reviewPage !== undefined && <PageFromReview p={p} page={reviewPage} busy={busy} gone={gone} run={run} />}
            {p.state === "awaiting_approval" &&
              (p.pull?.fork ? (
                <div className="mb-3 flex items-center gap-2 rounded-lg border border-accent/40 bg-accent/[0.06] px-2.5 py-2 text-[11.5px] text-muted">
                  <span className="min-w-0 flex-1">
                    <a href={p.pull.url || undefined} target="_blank" rel="noreferrer" className="text-accent hover:underline">
                      Pull request #{p.pull.number}
                    </a>{" "}
                    is from a fork: nothing of it runs until a writer approves <span className="font-mono text-fg">{p.head.slice(0, 12)}</span>. Its next push waits again.
                  </span>
                  <button
                    type="button"
                    disabled={busy !== null || gone}
                    onClick={() => run("approve", () => previewsApi.approve(p.id, p.head))}
                    className="h-6 shrink-0 rounded-md border border-line-2 bg-raised px-2 text-[11px] text-fg inset-shadow-highlight hover:border-line-3 disabled:opacity-50"
                  >
                    {busy === "approve" ? "Approving…" : "Approve and run"}
                  </button>
                </div>
              ) : (
                <p className="mb-3 rounded-lg border border-accent/40 bg-accent/[0.06] px-2.5 py-2 text-[11.5px] text-muted">
                  A pull request from a fork: a writer approves its head (<span className="font-mono text-fg">approve-run</span>) before its services run.
                </p>
              ))}
            {p.pull && p.state !== "awaiting_approval" && (
              <p className="mb-3 text-[11.5px] text-muted">
                <a href={p.pull.url || undefined} target="_blank" rel="noreferrer" className="text-accent hover:underline">
                  Pull request #{p.pull.number}
                </a>
                {p.pull.fork && p.pull.approved_by ? ` · from a fork, ${p.head.slice(0, 12)} approved by ${p.pull.approved_by}` : ""}
              </p>
            )}
            {!p.trusted && p.reaches === "roll" && (
              <p className="mb-3 text-[11.5px] text-muted">
                Reaches roll only: a pull request from a fork can't call anything outside roll but the project&apos;s allowed hosts, so a call to an outside API fails here. The project&apos;s rules can open it (A fork&apos;s preview reaches: Anything).
              </p>
            )}
            <VerdictStrip p={p} onTab={setTab} />
            <RegressionsAccept p={p} />
            <TimelineLine p={p} />
            {p.intercepted && (
              <p className="mb-3 text-[11.5px] text-muted">
                Keys it never holds:{" "}
                {p.intercepted.keys.length > 0 && (
                  <>
                    {p.intercepted.keys.map((k) => `${k.key} → ${k.hosts.join(", ")}`).join("; ")}
                    {` · ${p.intercepted.swapped} swapped in`}
                    {p.intercepted.refused ? `, ${p.intercepted.refused} refused` : ""}
                  </>
                )}
                {p.intercepted.on_apps && (
                  <>
                    {p.intercepted.keys.length > 0 ? " · " : ""}
                    {`on roll apps, ${p.intercepted.on_apps.swapped} swapped in`}
                    {p.intercepted.on_apps.refused?.length ? ` (latest refused: ${p.intercepted.on_apps.refused.join("; ")})` : ""}
                  </>
                )}
              </p>
            )}
            <span data-section="services" />
            <Label>Services</Label>
            {p.services.length ? (
              <div className="rounded-lg border border-line-2 bg-raised inset-shadow-highlight">
                {p.services.map((s) => (
                  <div key={s.name} className="border-t border-line px-2.5 py-1.5 first:border-t-0">
                    <div className="flex items-center gap-2 text-[12px]">
                      <StateDot state={s.state} />
                      <span className="font-medium">{s.name}</span>
                      <span className="text-[11px] text-subtle">{s.state}</span>
                      {metrics.get(s.name) && <span className="font-mono text-[10.5px] text-subtle">{metricsText(metrics.get(s.name)!)}</span>}
                      {s.deployed && <span className="ml-auto font-mono text-[10.5px] text-subtle">{s.deployed.slice(0, 8)}</span>}
                    </div>
                    <div className="mt-0.5 flex items-center gap-2">
                      <a href={openUrl(s)} target="_blank" rel="noreferrer" className="flex min-h-6 min-w-0 items-center gap-1 font-mono text-[11px] text-accent hover:underline">
                        <span className="truncate">{host(s.url)}</span>
                        <ExternalLink className="size-3.5 shrink-0" />
                      </a>
                      <button
                        type="button"
                        onClick={() => setPhoneFor((x) => (x === s.name ? null : s.name))}
                        aria-pressed={phoneFor === s.name}
                        aria-label={`Open ${s.name} on a phone`}
                        title="Open it on a phone: scan the code"
                        // On a phone already, its link is the way: the code is for another one.
                        className="ml-auto grid size-6 shrink-0 place-items-center rounded-md text-muted hover:text-fg aria-pressed:text-fg max-sm:hidden"
                      >
                        <Smartphone className="size-3.5" strokeWidth={1.5} />
                      </button>
                    </div>
                    {phoneFor === s.name && <PhoneCode id={p.id} service={s.name} />}
                    {s.error && <p className="mt-0.5 text-[11px] break-words whitespace-pre-line text-danger">{s.error}</p>}
                  </div>
                ))}
              </div>
            ) : (
              <p className="text-[11.5px] text-subtle">No services: a repo in this project runs here once its roll.toml has a [preview] section.</p>
            )}
            {(p.state === "ready" || p.state === "sleeping") && p.trusted && <Promote preview={p} />}
            <span data-section="secrets" />
            {!!p.served_secrets?.length && (
              <div className="rounded-lg border border-danger/40 bg-danger/5 px-3 py-2 text-[12px]" role="alert">
                <p className="text-danger">
                  Its pages serve {p.served_secrets.length === 1 ? "a secret value" : `${p.served_secrets.length} secret values`}: anyone who opens the preview can read {p.served_secrets.length === 1 ? "it" : "them"}.
                </p>
                <ul className="mt-1 space-y-0.5 font-mono text-[11px] break-words text-soft">
                  {p.served_secrets.map((x) => (
                    <li key={`${x.key} ${x.path}`}>
                      {x.key} in {x.path}
                    </li>
                  ))}
                </ul>
              </div>
            )}
            {p.skipped && (!!p.skipped.pages?.length || !!p.skipped.stories) && (
              <p className="text-[11.5px] text-subtle">
                Not taken in its last screenshot run:{" "}
                {[
                  p.skipped.pages?.length ? `${p.skipped.pages.join(", ")} (a run takes ten pages)` : "",
                  p.skipped.stories ? `${p.skipped.stories === 1 ? "1 story" : `${p.skipped.stories} stories`}${p.skipped.first_stories?.length ? ` (${p.skipped.first_stories.join(", ")}${p.skipped.stories > p.skipped.first_stories.length ? ", …" : ""})` : ""}` : "",
                ]
                  .filter(Boolean)
                  .join("; ")}
                .
                {p.skipped.by_files && " Its stories were chosen by the pull request's files alone: build Storybook with --stats-json so a story that imports a changed file is taken first."}
              </p>
            )}
            {!!p.browser_checks?.length && (
              <>
                <span data-section="browser" />
                <Label>Browser checks</Label>
                <ul className="space-y-1" title="Production's browser checks, run on this head's deployment as it went live (roll apps)">
                  {p.browser_checks.map((c) => (
                    <li key={`${c.service}/${c.name}`} className="text-[12px]">
                      <div className="flex items-center gap-2">
                        <span className={`size-1.5 shrink-0 rounded-full ${c.state === "passed" ? "bg-ok" : c.state === "failed" ? "bg-danger" : "bg-accent motion-safe:animate-pulse"}`} />
                        <span title={c.name} className="min-w-0 truncate">{c.name}</span>
                        <span className="shrink-0 text-subtle">{c.service}</span>
                        <span className={`ml-auto shrink-0 font-mono text-[11px] ${c.state === "failed" ? "text-danger" : "text-subtle"}`}>{c.state === "pending" ? "running" : c.state}</span>
                      </div>
                      {c.error && <p className="mt-0.5 ml-3.5 font-mono text-[10.5px] break-words text-subtle">{c.error}</p>}
                      {c.files && <CheckFiles files={c.files} check={c.name} />}
                    </li>
                  ))}
                </ul>
              </>
            )}
            {(!!p.earlier?.length || !!p.gone?.some((x) => x.startable)) && (
              <>
                <Label>Earlier pushes</Label>
                <ul className="space-y-1">
                  {p.earlier?.map((x) => (
                    <li key={`${x.service}@${x.revision}`} className="flex items-center gap-2 text-[12px]">
                      <span className="shrink-0 text-soft">{x.service}</span>
                      <span className="shrink-0 font-mono text-[10.5px] text-subtle">{x.revision.replace(/^cs_/, "").slice(0, 10)}</span>
                      {!!x.own_data?.length && (
                        <span className="shrink-0 text-[10.5px] text-subtle" title={`Its own copy of the ${x.own_data.join(", ")} data as this push left it; the rest is the preview's`}>
                          own data
                        </span>
                      )}
                      <a href={openUrl(x)} target="_blank" rel="noreferrer" className="ml-auto flex min-w-0 items-center gap-1 font-mono text-[11px] text-accent hover:underline" title={x.own_data?.length ? "On its own copy of the data, asleep until opened" : "On the preview's data, asleep until opened"}>
                        <span className="truncate">{host(x.url)}</span>
                        <ExternalLink className="size-3.5 shrink-0" />
                      </a>
                    </li>
                  ))}
                  {p.gone
                    ?.filter((x) => x.startable)
                    .slice(0, 5)
                    .map((x) => (
                      <li key={`gone:${x.service}@${x.revision}`} className="flex items-center gap-2 text-[12px]">
                        <span className="shrink-0 text-soft">{x.service}</span>
                        <span className="shrink-0 font-mono text-[10.5px] text-subtle">{x.revision.replace(/^cs_/, "").slice(0, 10)}</span>
                        <span className="shrink-0 text-[10.5px] text-subtle">not kept</span>
                        <button
                          disabled={busy !== null || gone}
                          onClick={() => run(`start:${x.service}@${x.revision}`, () => previewsApi.startPush(p.id, x.revision, x.service))}
                          className="ml-auto shrink-0 text-[11px] text-muted hover:text-fg disabled:opacity-40"
                          title={`Kept again in place of the oldest kept push of ${x.service}, on the preview's data; its link starts it on the next visit`}
                        >
                          {busy === `start:${x.service}@${x.revision}` ? <span className="shimmer">Starting…</span> : "Start again"}
                        </button>
                      </li>
                    ))}
                </ul>
              </>
            )}

            <Label>
              <span>Data branches</span>
              {p.resources.length > 1 && !gone && (
                <button disabled={busy !== null} onClick={() => run("reset", () => previewsApi.reset(p.id))} className="text-muted hover:text-fg disabled:opacity-40">
                  {busy === "reset" ? <span className="shimmer">Resetting…</span> : "Reset all"}
                </button>
              )}
            </Label>
            {p.masked_by_default && p.masked_by_default.length > 0 && (
              <p className="mb-1.5 text-[11.5px] break-words text-soft">
                Masked by default, as they look like people's data and no rule names them:{" "}
                {p.masked_by_default.map((m, i) => (
                  <span key={`${m.resource}:${m.column}`}>
                    {i > 0 ? ", " : ""}
                    <span className="font-mono text-[11px] text-fg" title={m.why}>
                      {m.column}
                    </span>
                  </span>
                ))}
                . A rule in the masking settings, or <code className="font-mono text-[11px]">keep</code>, says otherwise.
              </p>
            )}
            {p.resources.length ? (
              <div className="rounded-lg border border-line-2 bg-raised inset-shadow-highlight">
                {p.resources.map((r) => {
                  const Icon = PREVIEW_KIND_ICON[r.kind];
                  const id = resourceId(r);
                  return (
                    <div key={id} className="flex items-center gap-2 border-t border-line px-2.5 py-1.5 first:border-t-0">
                      <Icon className="size-3.5 shrink-0 text-muted" strokeWidth={1.5} />
                      <div className="min-w-0 flex-1 leading-tight">
                        <div className="flex items-center gap-1.5 text-[11.5px]">
                          <StateDot state={r.state} />
                          <span className="max-w-[50%] shrink-0 truncate">{names.get(id) ?? r.parent}</span>
                          <span className="shrink-0 text-subtle">→</span>
                          <span className="min-w-0 truncate font-mono text-[11px]">{r.ref ?? "—"}</span>
                        </div>
                        <Dotted
                          className="mt-0.5 font-mono text-[10.5px] text-subtle"
                          items={[
                            KIND_NAME[r.kind],
                            r.mode === "schema" ? "schema only" : r.mode === "subset" ? "subset" : "branch",
                            formatBytes(r.bytes),
                            !!masked?.get(id) && `masked (${masked.get(id)})`,
                            r.data === "real" && (
                              <span className="text-soft" title="Its branch holds the parent's data as it is: the preview's code reads it unmasked">
                                production data, unmasked
                              </span>
                            ),
                          ]}
                        />
                        {r.error && <p className="mt-0.5 text-[11px] break-words whitespace-pre-line text-danger">{r.error}</p>}
                      </div>
                      {!gone && r.ref && r.kind === "postgres" && r.state === "ready" && (
                        <button onClick={() => setBrowsing(browsing === id ? null : id)} aria-expanded={browsing === id} className="min-h-6 shrink-0 rounded px-1.5 py-0.5 text-[11px] text-muted hover:bg-fg/[0.06] hover:text-fg">
                          Tables
                        </button>
                      )}
                      {!gone && r.ref && <CopyConnection previewId={p.id} kind={r.kind} parent={r.parent} name={names.get(id) ?? r.parent} />}
                      {!gone && (
                        <button
                          disabled={busy !== null}
                          onClick={() => run(`reset:${id}`, () => previewsApi.reset(p.id, [id]))}
                          aria-label={`Reset ${names.get(id) ?? r.parent}`}
                          title="Branch it again from its parent"
                          className="grid size-6 shrink-0 place-items-center rounded-md text-muted hover:bg-fg/[0.06] hover:text-fg disabled:opacity-40"
                        >
                          <RotateCcw className={`size-3.5 ${busy === `reset:${id}` ? "animate-spin [animation-direction:reverse] motion-reduce:animate-none" : ""}`} />
                        </button>
                      )}
                    </div>
                  );
                })}
              </div>
            ) : (
              <p className="text-[11.5px] text-subtle">No data branches.</p>
            )}
            {browsing && <DataBrowser key={browsing} previewId={p.id} resource={browsing} />}
            {!gone && p.resources.some((r) => r.kind === "postgres" && r.ref) && <RestorePoints previewId={p.id} busy={busy} run={run} />}
            {!!p.copies?.count && (
              <p className="mt-1.5 font-mono text-[11px] text-subtle tabular-nums" title="Each earlier push's own copy of the data, as its head left it: counted in the cost above">
                earlier pushes' copies: {p.copies.count} · {formatBytes(p.copies.bytes)} · {money(p.copies.usd_month)}/mo asleep
              </p>
            )}

            {p.release && (
              <div className="mt-1.5 flex flex-wrap items-center gap-x-3 gap-y-1">
                <p className="font-mono text-[11px] text-subtle tabular-nums" title="The project's release (migrations), run on this preview's data before its services">
                  release {duration(p.release.ms)}
                  {p.release.before_ms != null ? ` · ${thanMain(p.release.ms, p.release.before_ms, "the push before") ?? "as before"}` : ""}
                </p>
                {p.release.locks && p.release.locks.length > 0 && (
                  <p className="min-w-0 break-words font-mono text-[11px] text-danger tabular-nums" title="Locks the release held that made others wait, sampled while it ran: on production it would hold them as long">
                    {p.release.locks
                      .slice(0, 3)
                      .map((l) => `${l.mode === "AccessExclusiveLock" ? "ACCESS EXCLUSIVE" : l.mode.replace(/Lock$/, "").replace(/([a-z])([A-Z])/g, "$1 $2").toUpperCase()} on ${l.table} ${duration(l.ms)}`)
                      .join(" · ")}
                  </p>
                )}
                {p.rehearsal && p.rehearsal.ok === null ? (
                  <span className="text-[11px] text-subtle">rehearsing on today's data…</span>
                ) : p.rehearsal ? (
                  <span className={`min-w-0 break-words font-mono text-[11px] tabular-nums ${p.rehearsal.ok ? "text-subtle" : "text-danger"}`} title="The release once more on fresh branches of the parents as they are now (masked as the rules say)">
                    on today's data {p.rehearsal.ok ? `passed in ${duration(p.rehearsal.ms ?? 0)}` : `failed: ${p.rehearsal.error ?? "see the activity"}`}
                  </span>
                ) : null}
                {p.main_on_change && <MainOnChangeLine m={p.main_on_change} />}
                {p.change && (
                  <button
                    type="button"
                    disabled={busy !== null || gone || p.rehearsal?.ok === null}
                    onClick={() => run("rehearse", () => previewsApi.rehearse(p.id))}
                    title="Run the release once more on fresh branches of the parents as they are now: a preview's data may be days old"
                    className="h-6 rounded-md px-2 text-[11px] text-muted hover:text-fg disabled:opacity-40"
                  >
                    {busy === "rehearse" ? "Asking…" : "Rehearse on today's data"}
                  </button>
                )}
              </div>
            )}
            {p.schema_changes && p.schema_changes.length > 0 && (
              <>
                <span data-section="schema" />
                <Label>Schema changes</Label>
                {p.schema_risks && p.schema_risks.length > 0 && (
                  <ul className="mb-1.5 space-y-0.5 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-1.5 text-[11.5px] text-danger">
                    {p.schema_risks.map((r, i) => (
                      <li key={i} className="break-words">
                        {r}
                      </li>
                    ))}
                  </ul>
                )}
                <pre className="max-h-48 overflow-auto rounded-lg border border-line-2 bg-raised px-2.5 py-1.5 font-mono text-[11px] leading-relaxed whitespace-pre-wrap [overflow-wrap:anywhere] inset-shadow-highlight">
                  {p.schema_changes.map((l, i) => (
                    <div key={i} className={l.startsWith("- ") ? "text-danger" : l.startsWith("+ ") ? "text-fg" : "text-subtle"}>
                      {l}
                    </div>
                  ))}
                </pre>
                {p.schema_overlaps && p.schema_overlaps.length > 0 && (
                  <ul className="mt-1.5 space-y-0.5 text-[11.5px] text-soft" aria-label="Other pull requests changing these tables">
                    {p.schema_overlaps.map((o) => (
                      <li key={o.preview} className="break-words">
                        <span className="font-mono text-[11px] text-fg">{o.branch || o.preview}</span> also changes{" "}
                        <span className="font-mono text-[11px]">{o.tables.join(", ")}</span>: whichever lands second migrates a table the first changed.
                      </li>
                    ))}
                  </ul>
                )}
              </>
            )}

            <span data-section="visual" />
            {p.screenshot_at ? <Screenshot id={p.id} at={p.screenshot_at} change={p.visual_change} phone={p.phone_screenshot} base={p.base_change} pages={p.pages} /> : null}
            {p.visual_review && p.visual_review.state !== "unchanged" && (
              <div className="mt-1.5 flex items-center gap-2 text-[11.5px]">
                {p.visual_review.state === "accepted" ? (
                  <span className="text-subtle">Accepted by {p.visual_review.by ?? "someone"} at this push.</span>
                ) : p.visual_review.state === "refused" ? (
                  <>
                    <span className="min-w-0 break-words text-danger">
                      Refused by {p.visual_review.by ?? "someone"}
                      {p.visual_review.reason ? `: ${p.visual_review.reason}` : ""}. A new push asks again{p.visual_review.required ? "; it can't land meanwhile" : ""}.
                    </span>
                    <button
                      type="button"
                      disabled={busy !== null || gone}
                      onClick={() => run("accept", () => previewsApi.acceptVisual(p.id, p.visual_review?.head))}
                      className="ml-auto h-6 shrink-0 rounded-md border border-line-2 px-2 text-[11.5px] text-fg hover:bg-fg/[0.05] disabled:opacity-40"
                    >
                      {busy === "accept" ? "Accepting…" : "Accept anyway"}
                    </button>
                  </>
                ) : (
                  <>
                    <span className="text-soft">
                      {p.visual_review.pages.some((pg) => pg.failed && !pg.by)
                        ? `A flow failed where ${p.visual_review.branch}'s doesn't`
                        : p.visual_review.pages.some((pg) => pg.path !== UNTAKEN_STORIES)
                        ? `Differs from ${p.visual_review.branch} by ${Math.max(p.visual_review.percent, 0.1).toFixed(1)}%`
                        : `${storiesUntaken(p.visual_review.untaken ?? 0)} the pull request touched weren't taken (past the run's 40, or out of its time)`}
                      : waiting for a review{p.visual_review.required ? " before it can land" : ""}.
                    </span>
                    <button
                      type="button"
                      disabled={busy !== null || gone}
                      onClick={() => run("accept", () => previewsApi.acceptVisual(p.id, p.visual_review?.head))}
                      className="ml-auto h-6 shrink-0 rounded-md border border-line-2 px-2 text-[11.5px] text-fg hover:bg-fg/[0.05] disabled:opacity-40"
                    >
                      {busy === "accept" ? "Accepting…" : p.visual_review.pages.length > 1 ? "Accept all" : "Accept"}
                    </button>
                    <RefuseButton disabled={busy !== null || gone} busy={busy === "refuse"} onRefuse={(why) => run("refuse", () => previewsApi.refuseVisual(p.id, p.visual_review?.head, why))} />
                  </>
                )}
              </div>
            )}
            {p.visual_review && p.visual_review.state === "changed" && p.visual_review.pages.length > 1 && (
              <ul className="mt-1 space-y-0.5 text-[11.5px]" aria-label="Pages to review">
                {p.visual_review.pages.map((pg, i, all) => (
                  <li key={pg.path} className="flex min-w-0 items-center gap-2">
                    <span className="truncate font-mono text-[11px] text-muted">{pg.path === UNTAKEN_STORIES ? `${storiesUntaken(p.visual_review?.untaken ?? 0)} not taken` : pageLabel(pg.path)}</span>
                    {pg.group && all.findIndex((x) => x.group === pg.group) === i && !pg.by && (
                      <button
                        type="button"
                        disabled={busy !== null || gone}
                        title="These pages changed the same way (Percy's grouped diffs): accept them together"
                        onClick={() => run(`accept:group:${pg.group}`, () => previewsApi.acceptVisual(p.id, p.visual_review?.head, undefined, pg.group ?? undefined))}
                        className="shrink-0 rounded px-1.5 text-[11px] text-accent hover:underline disabled:opacity-40"
                      >
                        {busy === `accept:group:${pg.group}` ? "Accepting…" : `Accept the ${all.filter((x) => x.group === pg.group).length} changed the same way`}
                      </button>
                    )}
                    {pg.failed ? (
                      <span className="shrink-0 text-[11px] text-danger">failed at step {pg.failed.step}</span>
                    ) : (
                      pg.path !== UNTAKEN_STORIES && <span className="shrink-0 font-mono text-[11px] tabular-nums text-subtle">{Math.max(pg.percent, 0.1).toFixed(1)}%</span>
                    )}
                    {pg.unstable && <span className="shrink-0 text-subtle" title="Two captures a second apart differ: the difference may be only that">moves by itself</span>}
                    {pg.by ? (
                      <span className="ml-auto shrink-0 text-subtle">accepted by {pg.by}</span>
                    ) : (
                      <button
                        type="button"
                        disabled={busy !== null || gone}
                        onClick={() => run(`accept:${pg.path}`, () => previewsApi.acceptVisual(p.id, p.visual_review?.head, pg.path))}
                        className="ml-auto h-6 shrink-0 rounded-md border border-line-2 px-2 text-[11.5px] text-fg hover:bg-fg/[0.05] disabled:opacity-40"
                      >
                        {busy === `accept:${pg.path}` ? "Accepting…" : pg.path === UNTAKEN_STORIES ? "Accept as not taken" : "Accept"}
                      </button>
                    )}
                  </li>
                ))}
              </ul>
            )}
            {p.visual_review?.flows && (
              <FlowResults flows={p.visual_review.flows.map((f) => ({ name: f.name, engine: f.engine, state: f.state, step: f.failed?.step, why: f.failed?.why ?? f.stop, retried: f.retried ? `step ${f.retried.step}: ${f.retried.why}` : null, steady_on_main: f.steady_on_main, kept_from: f.kept_from }))} branch={p.visual_review.branch} />
            )}
            {p.visual_review?.state === "changed" && p.visual_review.pages.some((pg) => pg.unstable && !pg.by) && (
              <p className="mt-1 text-[11.5px] text-subtle">
                {p.visual_review.pages
                  .filter((pg) => pg.unstable && !pg.by)
                  .map((pg) => pageLabel(pg.path))
                  .join(", ")}{" "}
                moves by itself (two captures a second apart differ), so the difference may be only that: Hide in the rules can blank what moves.
              </p>
            )}
            {/* What else differs from main, after the picture and its review: words, API, endpoints. */}
            {p.base_change?.text && <TextAgainst diff={p.base_change.text} branch={p.base_change.branch} />}
            <span data-section="api" />
            {p.base_change?.api && <TextAgainst diff={p.base_change.api} branch={p.base_change.branch} what="api" />}
            {p.base_change?.api_breaking && <ApiBreaking items={p.base_change.api_breaking} />}
            {p.base_change?.api_unread && <p className="mt-1.5 text-[11.5px] text-danger">Its OpenAPI document couldn't be read (gone, broken, or too big or slow): its API isn't compared with {p.base_change.branch}'s.</p>}
            <span data-section="endpoints" />
            {p.base_change?.endpoints && <Endpoints items={p.base_change.endpoints} branch={p.base_change.branch} />}
            <span data-section="checks" />
            {(p.page_health || p.page_links || p.page_a11y || p.page_speed) && <ChecksHeading p={p} />}
            {p.page_health && (p.page_health.errors > 0 || p.page_health.failed > 0) && (
              <div className="mt-1.5 space-y-0.5 text-[11.5px] text-danger">
                {p.page_health.errors > 0 && (
                  <p className="break-words">
                    {p.page_health.errors} {p.page_health.errors === 1 ? "error" : "errors"} while it loaded{p.page_health.first_error ? `: ${p.page_health.first_error}` : ""}
                  </p>
                )}
                {p.page_health.failed > 0 && (
                  <p className="break-words">
                    {p.page_health.failed} failed {p.page_health.failed === 1 ? "request" : "requests"}
                    {p.page_health.first_failed ? `: ${p.page_health.first_failed}` : ""}
                  </p>
                )}
                {p.base_change?.errors_added != null && (
                  <p className="text-muted">{p.base_change.errors_added === 0 ? `None of them new against ${p.base_change.branch}.` : `${p.base_change.errors_added} new against ${p.base_change.branch}.`}</p>
                )}
              </div>
            )}
            {p.page_links && p.page_links.broken.length > 0 && (
              <p className="mt-1.5 text-[11.5px] break-words text-danger">
                {p.page_links.broken.length} broken {p.page_links.broken.length === 1 ? "link" : "links"} of {p.page_links.checked}:{" "}
                <span className="font-mono text-[11px]">{p.page_links.broken.map((b) => `${b.path} ${b.status || "no answer"}`).join(", ")}</span>
                {p.base_change?.links_added != null && ` (${p.base_change.links_added === 0 ? "none" : p.base_change.links_added} new against ${p.base_change.branch})`}
              </p>
            )}
            {p.page_a11y?.seo && seoWords(p.page_a11y.seo).length > 0 && (
              <p className="mt-1.5 text-[11.5px] text-muted">
                SEO: {seoWords(p.page_a11y.seo).join(", ")}
                {p.base_change?.seo_added != null && ` (${p.base_change.seo_added === 0 ? "none" : p.base_change.seo_added} new against ${p.base_change.branch})`}
              </p>
            )}
            {p.page_a11y && a11yWords(p.page_a11y).length > 0 && (
              <p className="mt-1.5 text-[11.5px] text-muted" title={p.page_a11y.issues.map((i) => i.first).filter(Boolean).join("\n")}>
                Accessibility: {a11yWords(p.page_a11y).join(", ")}
                {p.base_change?.a11y_added != null && ` (${p.base_change.a11y_added === 0 ? "none" : p.base_change.a11y_added} new against ${p.base_change.branch})`}
              </p>
            )}
            {p.page_speed && (
              <div title="Timed by the browser that took the screenshot">
                <Dotted
                  className="mt-1.5 font-mono text-[11px] text-subtle tabular-nums"
                  items={[
                    `load ${duration(p.page_speed.now.load_ms)}${
                      p.page_speed.before && p.page_speed.before.load_ms !== p.page_speed.now.load_ms
                        ? ` (${p.page_speed.now.load_ms > p.page_speed.before.load_ms ? "+" : "−"}${duration(Math.abs(p.page_speed.now.load_ms - p.page_speed.before.load_ms))})`
                        : ""
                    }`,
                    p.page_speed.now.fcp_ms != null && `first paint ${duration(p.page_speed.now.fcp_ms)}`,
                    formatBytes(p.page_speed.now.bytes),
                    `first byte ${duration(p.page_speed.now.ttfb_ms)}`,
                    p.base_change && thanMain(p.page_speed.now.load_ms, p.base_change.load_ms, p.base_change.branch),
                  ]}
                />
              </div>
            )}
            {p.page_speed && (p.page_speed.now.lcp_ms != null || p.page_speed.now.cls != null) && (
              <p className="mt-0.5 font-mono text-[11px] text-subtle tabular-nums" title="Core Web Vitals, measured by the browser that took the screenshot">
                {[
                  p.page_speed.now.lcp_ms != null ? `LCP ${duration(p.page_speed.now.lcp_ms)}` : "",
                  p.page_speed.now.lcp_ms != null && p.base_change ? thanMain(p.page_speed.now.lcp_ms, p.base_change.lcp_ms, p.base_change.branch) : "",
                  p.page_speed.now.cls != null ? `CLS ${p.page_speed.now.cls.toFixed(2)}` : "",
                ]
                  .filter(Boolean)
                  .join(" · ")}
              </p>
            )}

            <Sessions preview={p} />
            <Mail id={p.id} />
            <Label>Cost</Label>
            <div className="grid grid-cols-3 gap-2">
              <Stat label="Asleep" value={money(p.cost.sleeping_usd_month)} note="a month" />
              <Stat label="Active" value={money(p.cost.active_usd_hour)} note="an hour" />
              <Stat label="So far" value={money(p.cost.month_to_date_usd)} note="this month" />
            </div>

            <Vars id={p.id} />
            <Shares id={p.id} />
            <Webhooks id={p.id} />

            <Label>Details</Label>
            <Rows
              rows={[
                ["repo", p.repo],
                ...(p.branch ? ([["branch", p.branch]] as [string, string][]) : []),
                ["head", p.head.slice(0, 12)],
                ...(p.runs ? ([["runs", `${p.runs.slice(0, 12)} (later pushes touched only ignored paths)`]] as [string, string][]) : []),
                ["slug", p.slug],
                ["last visit", since(p.last_active_at)],
                ...(p.last_reset_at ? ([["last reset", since(p.last_reset_at)]] as [string, string][]) : []),
                [
                  "expires",
                  p.kept_until && p.kept_until > Date.now()
                    ? `kept until ${new Date(p.kept_until).toLocaleDateString()}`
                    : p.goes_at
                      ? `goes ${new Date(p.goes_at).toLocaleString(undefined, { weekday: "short", hour: "numeric", minute: "2-digit" })}`
                      : p.expires_at
                      ? new Date(p.expires_at).toLocaleDateString()
                      : "with its pull request",
                ],
                ["created by", p.created_by],
                ...(p.reported_by ? ([["reported by", `${p.reported_by}: the pull request hears from that project's preview, not this one`]] as [string, string][]) : []),
              ]}
            />
          </>
        ) : tab === "Activity" ? (
          <ActivityList id={p.id} updated={p.updated_at} />
        ) : tab === "Logs" ? (
          <Logs preview={p} />
        ) : tab === "Shell" ? (
          <Shell preview={p} />
        ) : tab === "Requests" ? (
          <Requests preview={p} />
        ) : (
          <Errors preview={p} />
        )}
      </div>
      <div className="border-t border-line px-3 py-2">
        {error && <p className="mb-2 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-1.5 text-[11.5px] break-words text-danger">{error}</p>}
        {deleting ? (
          <Confirm
            word={p.slug}
            action="Delete preview"
            busy={busy === "delete"}
            onCancel={() => setDeleting(false)}
            onConfirm={async () => {
              if (await run("delete", () => previewsApi.remove(p.id))) setDeleting(false);
            }}
          >
            Its services stop, and every data branch and its secrets environment are deleted. The parents stay as they are.
          </Confirm>
        ) : gone ? (
          <p className="text-[11.5px] text-subtle">
            <span className="shimmer">Deleting its services and branches…</span>
          </p>
        ) : (
          <div className="flex flex-wrap items-center gap-1.5">
            {asleep ? (
              <button className={small} disabled={busy !== null} onClick={() => run("wake", () => previewsApi.wake(p.id))}>
                <Sun className="size-3.5" /> Wake
              </button>
            ) : (
              <button className={small} disabled={busy !== null || !p.services.length} onClick={() => run("sleep", () => previewsApi.sleep(p.id))}>
                <Moon className="size-3.5" /> Sleep
              </button>
            )}
            <button className={small} disabled={busy !== null} onClick={() => run("refresh", () => previewsApi.refresh(p.id))} title="Redeploy its services now">
              <RefreshCw className="size-3.5" /> Refresh
            </button>
            {p.resources.length > 0 && (
              <button className={small} disabled={busy !== null} onClick={() => run("reset", () => previewsApi.reset(p.id))} title="Branch every resource again from its parent">
                <RotateCcw className="size-3.5" /> Reset data
              </button>
            )}
            {p.kept_until && p.kept_until > Date.now() ? (
              <button className={small} disabled={busy !== null} onClick={() => run("keep", () => previewsApi.keep(p.id, 0))} title="Let the project's rules decide when it goes again">
                <Pin className="size-3.5" /> Release
              </button>
            ) : (
              <button className={small} disabled={busy !== null} onClick={() => run("keep", () => previewsApi.keep(p.id, 168))} title="Keep it for 7 days past its TTL (a landed or closed pull request still ends it)">
                <Pin className="size-3.5" /> Keep 7 days
              </button>
            )}
            <button
              className="ml-auto grid size-7 place-items-center rounded-md text-muted hover:bg-danger/10 hover:text-danger disabled:opacity-40"
              disabled={busy !== null}
              onClick={() => setDeleting(true)}
              aria-label="Delete"
              title="Delete this preview"
            >
              <Trash2 className="size-3.5" />
            </button>
          </div>
        )}
      </div>
    </>
  );
}

/** A failed browser check's screenshot and Playwright trace, kept by roll apps (`read` on its
 * service: someone without it gets nothing). */
function CheckFiles({ files, check }: { files: { service_id: string; environment: string }; check: string }) {
  const open = async (which: "screenshot" | "trace") => {
    const blob = await appsApi.checkFailure(files.service_id, files.environment, check, which).catch(() => null);
    if (!blob) return;
    const url = URL.createObjectURL(blob);
    if (which === "screenshot") window.open(url, "_blank", "noopener");
    else Object.assign(document.createElement("a"), { href: url, download: `${check}-trace.zip` }).click();
    setTimeout(() => URL.revokeObjectURL(url), 60_000);
  };
  return (
    <span className="mt-0.5 ml-3.5 flex gap-3 text-[11px]">
      <button type="button" className="text-accent hover:underline" onClick={() => void open("screenshot")}>
        Screenshot of the failure
      </button>
      <button type="button" className="text-accent hover:underline" onClick={() => void open("trace")} title="open it with npx playwright show-trace, or at trace.playwright.dev">
        Its Playwright trace
      </button>
    </span>
  );
}

/** Links for someone outside the team, each open until it ends (or is revoked). */
function Shares({ id }: { id: string }) {
  const [list, setList] = useState<PreviewShare[] | null>(null);
  const [made, setMade] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [label, setLabel] = useState("");
  const [notes, setNotes] = useState(true);
  useEffect(() => {
    let live = true;
    previewsApi.shares(id).then(
      (l) => live && setList(l),
      (e) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [id]);
  const act = async (fn: () => Promise<void>) => {
    setBusy(true);
    try {
      await fn();
      setList(await previewsApi.shares(id));
      setError(null);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  if (!list) return error ? <p className="text-[11.5px] text-danger">{error}</p> : null;
  const open = list.filter((x) => !x.revoked && x.expires_at > Date.now());
  return (
    <>
      <Label>Share</Label>
      <p className="text-[11.5px] text-subtle">A link for someone outside the team, open until it ends. Revoke it any time.</p>
      <input
        value={label}
        onChange={(e) => setLabel(e.target.value)}
        maxLength={60}
        placeholder="Who it's for (optional), e.g. Acme's review"
        aria-label="Who the link is for"
        className="h-7 w-full rounded-md border border-line-2 bg-canvas px-2 text-[11.5px] outline-none placeholder:text-subtle focus:border-accent/60"
      />
      <label className="flex items-center gap-1.5 text-[11.5px] text-muted">
        <input type="checkbox" checked={notes} onChange={(e) => setNotes(e.target.checked)} />
        They may leave notes on the pages (as guests, with a name)
      </label>
      <div className="flex gap-1.5">
        {[
          [24, "For a day"],
          [168, "For a week"],
        ].map(([hours, text]) => (
          <button key={hours} type="button" className={small} disabled={busy} onClick={() => void act(async () => setMade((await previewsApi.share(id, hours as number, { label, notes })).url))}>
            {text}
          </button>
        ))}
      </div>
      {made && (
        <div className="flex items-center gap-1.5 rounded-md border border-line-2 bg-canvas px-2 py-1.5">
          <span className="min-w-0 flex-1 truncate font-mono text-[11px]" title={made}>
            {made}
          </span>
          <button type="button" className="text-[11.5px] text-accent hover:underline" onClick={() => void copyPlain(made).catch(() => {})}>
            Copy
          </button>
        </div>
      )}
      {made && <p className="text-[11px] text-subtle">Shown only now: roll keeps no copy of it.</p>}
      {open.length > 0 && (
        <ul className="space-y-1">
          {open.map((x) => (
            <li key={x.id} className="flex items-center gap-2 text-[11.5px]">
              <span className="font-mono text-subtle">{x.label || x.id}</span>
              <span className="min-w-0 flex-1 truncate text-muted">
                until {new Date(x.expires_at).toLocaleString(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" })}
                {x.notes ? " · takes notes" : ""}
              </span>
              <button type="button" className="text-muted hover:text-danger disabled:opacity-40" disabled={busy} onClick={() => void act(() => previewsApi.unshare(id, x.id))}>
                Revoke
              </button>
            </li>
          ))}
        </ul>
      )}
      {error && <p className="text-[11.5px] text-danger">{error}</p>}
    </>
  );
}

/** URLs for webhooks into the private preview (Stripe's, GitHub's): one path each, until revoked. */
function Webhooks({ id }: { id: string }) {
  const [list, setList] = useState<PreviewWebhook[] | null>(null);
  const [made, setMade] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [path, setPath] = useState("");
  const [label, setLabel] = useState("");
  useEffect(() => {
    let live = true;
    previewsApi.webhooks(id).then(
      (l) => live && setList(l),
      (e) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [id]);
  const act = async (fn: () => Promise<void>) => {
    setBusy(true);
    try {
      await fn();
      setList(await previewsApi.webhooks(id));
      setError(null);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  if (!list) return error ? <p className="text-[11.5px] text-danger">{error}</p> : null;
  const open = list.filter((x) => !x.revoked);
  const field = "h-7 min-w-0 rounded-md border border-line-2 bg-canvas px-2 text-[11.5px] outline-none placeholder:text-subtle focus:border-accent/60";
  return (
    <>
      <Label>Webhooks</Label>
      <p className="text-[11.5px] text-subtle">A URL for a webhook (Stripe, GitHub): requests to that one path get in, for as long as the preview lives.</p>
      <form
        className="flex gap-1.5"
        onSubmit={(e) => {
          e.preventDefault();
          void act(async () => setMade((await previewsApi.webhook(id, path.trim(), label.trim())).url));
        }}
      >
        <input value={path} onChange={(e) => setPath(e.target.value)} placeholder="/api/stripe" aria-label="The path it lets in" className={`${field} flex-1 font-mono`} />
        <input value={label} onChange={(e) => setLabel(e.target.value)} maxLength={60} placeholder="For (optional)" aria-label="What it's for" className={`${field} w-28`} />
        <button type="submit" className={small} disabled={busy || !path.trim().startsWith("/")}>
          Make
        </button>
      </form>
      {made && (
        <div className="flex items-center gap-1.5 rounded-md border border-line-2 bg-canvas px-2 py-1.5">
          <span className="min-w-0 flex-1 truncate font-mono text-[11px]" title={made}>
            {made}
          </span>
          <button type="button" className="text-[11.5px] text-accent hover:underline" onClick={() => void copyPlain(made).catch(() => {})}>
            Copy
          </button>
        </div>
      )}
      {made && <p className="text-[11px] text-subtle">Shown only now: roll keeps no copy of it.</p>}
      {open.length > 0 && (
        <ul className="space-y-1">
          {open.map((x) => (
            <li key={x.id} className="flex items-center gap-2 text-[11.5px]">
              <span title={x.path} className="min-w-0 truncate font-mono text-subtle">{x.path}</span>
              <span className="min-w-0 flex-1 truncate text-muted">
                {x.label ? `${x.label} · ` : ""}
                {x.hits} {x.hits === 1 ? "request" : "requests"}
              </span>
              <button type="button" className="text-muted hover:text-danger disabled:opacity-40" disabled={busy} onClick={() => void act(() => previewsApi.unwebhook(id, x.id))}>
                Revoke
              </button>
            </li>
          ))}
        </ul>
      )}
      {error && <p className="text-[11.5px] text-danger">{error}</p>}
    </>
  );
}

/** The preview's own variables, over the project's `env` (its services redeploy with them). */
function Vars({ id }: { id: string }) {
  const [vars, setVars] = useState<Record<string, string> | null>(null);
  const [name, setName] = useState("");
  const [value, setValue] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    previewsApi.vars(id).then(
      (v) => live && setVars(v.vars),
      (e) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [id]);
  const save = async (change: Record<string, string | null>) => {
    setBusy(true);
    try {
      setVars((await previewsApi.setVars(id, change)).vars);
      setError(null);
      return true;
    } catch (e) {
      setError(errorText(e));
      return false;
    } finally {
      setBusy(false);
    }
  };
  if (!vars) return error ? <p className="text-[11.5px] text-danger">{error}</p> : null;
  return (
    <>
      <Label>Variables</Label>
      <p className="text-[11.5px] text-subtle">Its own, over the project's. Its services redeploy with them.</p>
      {Object.keys(vars).length > 0 && (
        <ul className="space-y-1">
          {Object.entries(vars).map(([k, v]) => (
            <li key={k} className="group flex items-center gap-2 font-mono text-[11.5px]">
              <span className="shrink-0">{k}</span>
              <span className="min-w-0 flex-1 truncate text-muted">{v}</span>
              <button className="text-subtle hover:text-danger disabled:opacity-40" disabled={busy} onClick={() => void save({ [k]: null })} aria-label={`Remove ${k}`}>
                <Trash2 className="size-3.5" strokeWidth={1.5} />
              </button>
            </li>
          ))}
        </ul>
      )}
      <form
        className="flex gap-1.5"
        onSubmit={async (e) => {
          e.preventDefault();
          if (name.trim() && (await save({ [name.trim()]: value }))) {
            setName("");
            setValue("");
          }
        }}
      >
        <input value={name} onChange={(e) => setName(e.target.value)} placeholder="NAME" aria-label="Name" spellCheck={false} className={`${input} w-[38%]`} />
        <input value={value} onChange={(e) => setValue(e.target.value)} placeholder="value" aria-label="Value" spellCheck={false} className={`${input} min-w-0 flex-1`} />
        <button type="submit" className={small} disabled={busy || !name.trim()}>
          Set
        </button>
      </form>
      {error && <p className="text-[11.5px] text-danger">{error}</p>}
    </>
  );
}

function ActivityList({ id, updated }: { id: string; updated: number }) {
  const [items, setItems] = useState<PreviewActivity[] | null>(null);
  const [visitors, setVisitors] = useState<PreviewVisitor[]>([]);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    // The list is a nicety: an older node without it (a 404) leaves the activity as it is.
    Promise.all([previewsApi.activity(id), previewsApi.visitors(id).catch(() => [])]).then(
      ([a, v]) => live && (setItems(a), setVisitors(v ?? []), setError(null)),
      (e) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [id, updated]);
  if (error) return <p className="text-[11.5px] text-danger">{error}</p>;
  if (!items) return <div className="text-[11.5px] text-subtle"><Connecting shape="lines" rows={2} label="Loading…" /></div>;
  return (
    <>
      {visitors.length > 0 && (
        <section className="mb-4">
          <Label>Who opened it</Label>
          <ul className="mt-2 space-y-1.5">
            {visitors.map((v) => (
              <li key={v.who} className="flex gap-2.5 text-[12px]">
                <span className="w-14 shrink-0 pt-px text-right font-mono text-[10.5px] text-subtle" title={new Date(v.last_at).toLocaleString()}>
                  {since(v.last_at)}
                </span>
                <span className="min-w-0 flex-1 truncate font-mono text-soft">{v.who}</span>
              </li>
            ))}
          </ul>
        </section>
      )}
      {items.length ? (
        <ol className="space-y-2">
          {items.map((a, i) => (
            <li key={`${a.at}-${i}`} className="flex gap-2.5 text-[12px]">
              <span className="w-14 shrink-0 pt-px text-right font-mono text-[10.5px] text-subtle" title={new Date(a.at).toLocaleString()}>
                {since(a.at)}
              </span>
              <span className="min-w-0 flex-1 break-words text-soft">{a.message}</span>
            </li>
          ))}
        </ol>
      ) : (
        <p className="text-[11.5px] text-subtle">Nothing yet.</p>
      )}
    </>
  );
}

/** Whether the page is in view (a hidden tab follows no logs). */
function useVisible() {
  const [visible, setVisible] = useState(() => typeof document === "undefined" || document.visibilityState === "visible");
  useEffect(() => {
    const on = () => setVisible(document.visibilityState === "visible");
    document.addEventListener("visibilitychange", on);
    return () => document.removeEventListener("visibilitychange", on);
  }, []);
  return visible;
}

/** The first service's page as the preview's last push left it. */
function Screenshot({
  id,
  at,
  change: changeFirst,
  phone: hasPhoneFirst,
  base: baseFirst,
  pages = [],
}: {
  id: string;
  at: number;
  change?: { since: string; percent: number; phone_percent?: number | null } | null;
  phone?: boolean;
  base?: { branch: string; percent: number; phone_percent: number | null; head?: string | null; load_ms?: number | null } | null;
  pages?: PageCheck[];
}) {
  // Which page: the first (`/`) or another of the project's (desktop only).
  const [path, setPath] = useState("/");
  const other = pages.find((x) => x.path === path);
  const hasPhone = !other && hasPhoneFirst;
  const change = other ? (other.since && other.percent != null ? { since: other.since, percent: other.percent } : null) : changeFirst;
  const baseChange = baseFirst && other ? (other.base_percent != null ? { ...baseFirst, percent: other.base_percent, phone_percent: null } : null) : baseFirst;
  const page = other?.path;
  // Main: the default branch's preview's screenshot, the one this differs from.
  const [main, setMain] = useState(false);
  // Diff: where it differs from main's (else the push before's), marked.
  const [diff, setDiff] = useState(false);
  const [src, setSrc] = useState<string | null>(null);
  // Before: the screenshot at the head before, to compare; phone: at a phone's width.
  const [before, setBefore] = useState(false);
  const [phone, setPhone] = useState(false);
  useEffect(() => {
    let url: string | null = null;
    let live = true;
    screenshotUrl(id, before && !main && !diff, phone, main && !diff, page, diff ? (baseChange ? "base" : "previous") : undefined).then(
      (u) => {
        url = u;
        if (live) setSrc(u);
        else URL.revokeObjectURL(u);
      },
      () => live && setSrc(null),
    );
    return () => {
      live = false;
      if (url) URL.revokeObjectURL(url);
    };
  }, [id, at, before, phone, main, page, diff, !!baseChange]);
  if (!src && path === "/") return null;
  const since = change?.since.replace(/^cs_/, "").slice(0, 10);
  return (
    <>
      <Label>
        <span>Screenshot</span>
        <span className="ml-auto flex items-center gap-3">
          {hasPhone && (
            <button type="button" onClick={() => setPhone((p) => !p)} aria-pressed={phone} className="text-muted hover:text-fg">
              {phone ? "Desktop" : "Phone"}
            </button>
          )}
          {baseChange && (
            <button type="button" onClick={() => setMain((m) => !m)} aria-pressed={main} className="text-muted hover:text-fg" title={`The page on ${baseChange.branch}`}>
              {main ? "This pull request" : baseChange.branch}
            </button>
          )}
          {(baseChange || change) && (
            <button
              type="button"
              onClick={() => setDiff((d) => !d)}
              aria-pressed={diff}
              className="text-muted hover:text-fg"
              title={baseChange ? `What differs from ${baseChange.branch}, marked` : "What changed since the push before, marked"}
            >
              {diff ? "Page" : "Diff"}
            </button>
          )}
          {change && (
            <button type="button" onClick={() => setBefore((b) => !b)} aria-pressed={before} className="text-muted hover:text-fg" title={`The page at ${since}, the head before`}>
              {before ? "After" : "Before"}
            </button>
          )}
        </span>
      </Label>
      {pages.length > 0 && (
        <div className="mb-1.5 space-y-0.5">
          {(() => {
            const all = ["/", ...pages.map((x) => x.path)];
            const groups = (["Pages", "Views", "States", "Stories"] as const).map((g) => [g, all.filter((x) => pageGroup(x) === g)] as const).filter(([, xs]) => xs.length);
            return groups.map(([g, xs]) => (
              <div key={g} className="flex items-start gap-1" role="group" aria-label={g}>
                {groups.length > 1 && <span className="w-12 shrink-0 pt-1 text-[10.5px] text-subtle">{g}</span>}
                <div className="flex min-w-0 flex-wrap gap-1">
          {xs.map((x) => (
            <button
              key={x}
              type="button"
              onClick={() => {
                setPath(x);
                setDiff(false);
                setPhone(false);
                setBefore(false);
                setMain(false);
              }}
              aria-pressed={path === x}
              className={`h-6 max-w-40 truncate rounded-md border px-1.5 font-mono text-[11px] transition-colors ${path === x ? "border-line-2 bg-panel text-fg" : "border-transparent text-muted hover:text-fg"}`}
            >
              {pageLabel(x)}
            </button>
          ))}
                </div>
              </div>
            ));
          })()}
        </div>
      )}
      {diff && <p className="mb-1 text-[11.5px] text-subtle">Marked: what differs from {baseChange ? baseChange.branch : "the push before"}.</p>}
      {other && other.errors > 0 && (
        <p className="mb-1 text-[11.5px] text-danger">
          {other.errors} {other.errors === 1 ? "error" : "errors"} while it loaded.
        </p>
      )}
      {other && <PageChecks page={other} branch={baseChange?.branch ?? "main"} />}
      {baseChange && (
        <p className="mb-1 text-[11.5px] text-subtle">
          {main
            ? `On ${baseChange.branch}${baseChange.head ? ` at ${baseChange.head.replace(/^cs_/, "").slice(0, 10)}, where this pull request left it` : ""}.`
            : (() => {
                const pct = phone ? baseChange.phone_percent : baseChange.percent;
                return pct == null ? "" : pct > 0 ? `Differs ${Math.max(pct, 0.1).toFixed(1)}% from ${baseChange.branch}.` : `Looks the same as ${baseChange.branch}.`;
              })()}
        </p>
      )}
      {change && (
        <p className="mb-1.5 text-[11.5px] text-subtle">
          {(() => {
            if (before) return `At ${since}, before this push.`;
            const pct = phone ? change.phone_percent : change.percent;
            if (pct == null) return "No phone-width screenshot before this push to compare.";
            return pct > 0 ? `Changed ${Math.max(pct, 0.1).toFixed(1)}% since ${since}.` : `Looks the same as at ${since}.`;
          })()}
        </p>
      )}
      {src ? (
        <a href={src} target="_blank" rel="noreferrer" title="Open it full size">
          <img
            src={src}
            alt={other ? `The first service's ${other.path}` : phone ? "The first service's page at a phone's width" : "The first service's page"}
            className={`max-h-56 rounded-lg border border-line-2 object-cover object-top ${phone && !other ? "mx-auto w-28" : "w-full"}`}
          />
        </a>
      ) : (
        <p className="text-[11.5px] text-muted">No screenshot of {path} yet.</p>
      )}
    </>
  );
}

/** The "Checks" heading: what the screenshot's session found on the first page, problems first,
 * and how many are new against main; the lines under it are each check's. */
function ChecksHeading({ p }: { p: Preview }) {
  const { problems, added } = checkSummary(p);
  return (
    <Label>
      <span>Checks</span>
      <span className={`ml-auto normal-case ${problems > 0 ? "text-danger" : "text-subtle"}`}>
        {problems === 0 ? "nothing found" : `${problems} ${problems === 1 ? "problem" : "problems"}`}
        {problems > 0 && added != null && p.base_change ? ` · ${added === 0 ? "none" : added} new against ${p.base_change.branch}` : ""}
      </span>
    </Label>
  );
}

/** Another page's checks (the first page's, read on it too), with what's new against main's. */
/** A state's slowest step against main's, when it's slower by a noticeable margin (more than
 * 200 ms to the next paint, INP's "good", and half again main's). */
export function stepSlower(now: number | null | undefined, main: number | null | undefined): string | null {
  if (now == null || now <= 200 || (main != null && now < main * 1.5 + 50)) return null;
  return main != null ? `Its slowest step takes ${now} ms to paint, ${main} ms on main.` : `Its slowest step takes ${now} ms to paint.`;
}

function PageChecks({ page, branch }: { page: PageCheck; branch: string }) {
  const new_ = (n: number | null | undefined) => (n == null ? "" : n === 0 ? " (none new)" : ` (${n} new)`);
  const a11y = page.a11y ? a11yWords(page.a11y) : [];
  const seo = page.a11y?.seo ? seoWords(page.a11y.seo) : [];
  const broken = page.links?.broken ?? [];
  const slow = stepSlower(page.step_ms, page.against?.step_ms);
  if (!page.step && !page.base_none && !page.play && !slow && !a11y.length && !seo.length && !broken.length && !page.against?.text?.added_n && !page.against?.text?.removed_n) return null;
  return (
    <div className="mb-1.5 space-y-0.5 text-[11.5px]">
      {page.step && page.step_at ? (
        <p className="break-words text-danger">
          Its flow failed at step {page.step_at}: {page.step}
          {page.against?.flow_main === undefined
            ? ""
            : page.against.flow_main === null
              ? `, where ${branch}'s passes`
              : page.against.flow_main.step === page.step_at && page.against.flow_main.why === page.step
                ? `, and the same way on ${branch}: broken there, not this change's`
                : `, where ${branch}'s fails at step ${page.against.flow_main.step}`}
          . Taken where it stopped.
        </p>
      ) : (
        page.step && <p className="break-words text-danger">Its steps stopped at {page.step}: taken as it was then.</p>
      )}
      {page.base_none && <p className="break-words text-muted">{page.base_none.charAt(0).toUpperCase() + page.base_none.slice(1)}. It isn&apos;t reviewed against {branch} until there is one.</p>}
      {page.play === "failed" && (
        <p className="break-words text-danger">
          Its interaction test failed{page.against?.play_broke ? ", where main's passes" : ""}
          {page.play_step && (
            <>
              {" at "}
              <span className="font-mono text-[11px]">{page.play_step}</span>
            </>
          )}
          : {page.play_error ? <span className="font-mono text-[11px]">{page.play_error}</span> : "the story's play function, or its render, threw."}
        </p>
      )}
      {page.play === "passed" && <p className="text-soft">Its interaction test passed.</p>}
      {slow && (
        <p className="text-soft" title="Its slowest click or typing, to the next paint (Interaction to Next Paint, in roll's browser)">
          {slow}
        </p>
      )}
      {broken.length > 0 && (
        <p className="break-words text-danger">
          {broken.length} broken {broken.length === 1 ? "link" : "links"}: <span className="font-mono text-[11px]">{broken.map((b) => `${b.path} ${b.status || "no answer"}`).join(", ")}</span>
          {new_(page.against?.links_added)}
        </p>
      )}
      {a11y.length > 0 && (
        <p className="text-muted">
          Accessibility: {a11y.join(", ")}
          {new_(page.against?.a11y_added)}
        </p>
      )}
      {seo.length > 0 && (
        <p className="text-muted">
          SEO: {seo.join(", ")}
          {new_(page.against?.seo_added)}
        </p>
      )}
      {page.against?.text && <TextAgainst diff={page.against.text} branch={branch} />}
    </div>
  );
}

/** The first page's words against the default branch's (Chromatic's DOM snapshots, in words):
 * lines it lost and gained, as text. */
export function TextAgainst({ diff, branch, what = "words" }: { diff: TextDiff; branch: string; what?: "words" | "api" }) {
  if (diff.added_n + diff.removed_n === 0) return null;
  const more = diff.added_n + diff.removed_n - diff.added.length - diff.removed.length;
  const label = what === "api" ? `Its API against ${branch}` : `Its words against ${branch}`;
  return (
    <div className="mt-1.5 text-[11.5px]" aria-label={label}>
      <p className={what === "api" && diff.removed_n > 0 ? "text-danger" : "text-muted"}>
        {what === "api" ? `${label}: ${diff.added_n} added, ${diff.removed_n} removed${diff.removed_n > 0 ? " (breaking for its callers)" : ""}` : `${label}: ${diff.added_n} new, ${diff.removed_n} gone`}
      </p>
      <ul className="mt-0.5 space-y-0.5 font-mono text-[11px] [overflow-wrap:anywhere]">
        {diff.removed.map((l, i) => (
          <li key={`-${i}`} className="text-subtle line-through decoration-white/20">
            − {l}
          </li>
        ))}
        {diff.added.map((l, i) => (
          <li key={`+${i}`} className="text-fg">
            + {l}
          </li>
        ))}
      </ul>
      {more > 0 && <p className="mt-0.5 text-subtle">and {more} more lines</p>}
    </div>
  );
}

/** The project's endpoints timed on the preview's data (`github.endpoints`: the median of 10
 * GETs) against main's, the clearly slower ones in red, and what each JSON answer lost (a field
 * gone, a type widened) under it. */
export function Endpoints({ items, branch }: { items: EndpointTime[]; branch: string }) {
  if (!items.length) return null;
  return (
    <div className="mt-1.5 text-[11.5px]" aria-label={`Its endpoints against ${branch}`}>
      <p className="text-muted">Its endpoints against {branch}</p>
      <ul className="mt-0.5 space-y-0.5 font-mono text-[11px] tabular-nums">
        {items.map((e) => (
          <li key={e.path} className={endpointSlower(e) ? "text-danger" : "text-fg"}>
            GET {e.path} {e.ms} ms{e.main_ms != null ? ` (${branch} ${e.main_ms} ms)` : ""}
            {e.status === 0 ? ", no answer" : e.status >= 400 ? `, ${e.status}` : ""}
            {!!e.shape_changes?.length && (
              <ul className="ml-3 text-danger" aria-label={`What its answer lost against ${branch}`}>
                {e.shape_changes.map((c) => (
                  <li key={c.path} className="break-words">
                    {c.path} {c.now == null ? "gone" : `${c.main} → ${c.now}`}
                  </li>
                ))}
              </ul>
            )}
          </li>
        ))}
      </ul>
    </div>
  );
}

/** With the project's regressions rule, a change's regressions against main wait for someone other
 * than its author to accept them at this head (as its visual review does). */
function RegressionsAccept({ p }: { p: Preview }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const routes = p.slower_routes?.routes.length ?? 0;
  const errors = p.new_errors?.total ?? 0;
  if (!p.regressions || !p.change || routes + errors === 0) return null;
  if (p.regressions_accepted) return <p className="mb-3 text-[11.5px] text-subtle">Its regressions against main were accepted by {p.regressions_accepted.by} at this push.</p>;
  const accept = async () => {
    setBusy(true);
    setError(null);
    try {
      await previewsApi.acceptRegressions(p.id, p.head);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="mb-3 flex flex-wrap items-center gap-2 text-[11.5px]">
      <span className="text-muted">{p.regressions === "required" ? "They keep it from landing until they're fixed or accepted." : "They fail roll/regressions until they're fixed or accepted."}</span>
      <button type="button" disabled={busy} onClick={() => void accept()} className="h-6 rounded-md border border-line-2 px-2 hover:bg-fg/[0.05] disabled:opacity-50">
        Accept them
      </button>
      {error && <span className="text-danger">{error}</span>}
    </div>
  );
}

/** roll's reviewer's read of the preview's changed pages: its latest review of the change, when
 * that read preview results (fetched again when the head or the visual review moves). */
function useReviewerRead(p: Preview): PreviewRead | null {
  const [read, setRead] = useState<PreviewRead | null>(null);
  const change = p.visual_review?.state === "changed" ? p.change : null;
  useEffect(() => {
    if (!change) return setRead(null);
    let live = true;
    codeApi.reviews(change).then(
      (all) => live && setRead(all.filter((r) => r.reviewer.kind === "roll" && !r.dismissed && r.ai?.preview).at(-1)?.ai?.preview ?? null),
      () => live && setRead(null),
    );
    return () => {
      live = false;
    };
  }, [change, p.head, p.visual_review?.pages.length]);
  return read;
}

/** What the sheet leads with: what changed against main and what waits on someone, most serious
 * first, each jumping to its section below (Vercel's deployment summary). Says nothing new when
 * there's nothing, once the preview has been compared. */
function VerdictStrip({ p, onTab }: { p: Preview; onTab: (tab: "Requests" | "Errors") => void }) {
  const read = useReviewerRead(p);
  const items = verdict(p, read);
  const jump = (target: VerdictTarget) => {
    const reduce = typeof window !== "undefined" && window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
    const go = () => document.querySelector(`[data-section="${target}"]`)?.scrollIntoView({ behavior: reduce ? "auto" : "smooth", block: "start" });
    // Its errors are their own tab.
    if (target === "errors") return onTab("Errors");
    if (target !== "routes") return go();
    // The routes are on the Requests tab, read once it opens: there when they've come.
    onTab("Requests");
    for (const ms of [50, 300, 900]) setTimeout(go, ms);
  };
  if (!items.length) {
    return p.base_change ? <p className="mb-3 text-[11.5px] text-subtle">Nothing new against {p.base_change.branch}: its pages, API and checks are as they were.</p> : null;
  }
  const tone = { danger: "border-danger/40 text-danger", attention: "border-accent/40 text-accent", note: "border-line-2 text-muted" } as const;
  return (
    <div className="mb-3 flex flex-wrap gap-1.5" role="list" aria-label="What changed">
      {items.map((v, i) => (
        <button key={i} role="listitem" type="button" onClick={() => jump(v.target)} className={`h-6 rounded-md border px-2 text-[11.5px] hover:bg-fg/[0.05] ${tone[v.tone]}`}>
          {v.text}
        </button>
      ))}
    </div>
  );
}

/** A roll apps service's build promoted to production (Vercel's promote): the preview
 * environment's live image deployed to production as is (no rebuild), with production's
 * variables (roll apps' `…/environments/production/promote`). It's the person's own call to roll
 * apps, which decides who may deploy production; previews holds no power of its own here. */
function Promote({ preview: p }: { preview: Preview }) {
  // Each roll apps service of the preview, with the deployment its environment ran when the
  // sheet opened: what was looked at is what's promoted (a newer push since is refused).
  const [services, setServices] = useState<{ id: string; name: string; seen: string | null }[]>([]);
  const [asking, setAsking] = useState<{ id: string; name: string; seen: string | null } | null>(null);
  const [busy, setBusy] = useState(false);
  const [done, setDone] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const names = p.services.map((s) => s.name).join(",");
  useEffect(() => {
    let live = true;
    const env = `pv-${p.id.replace(/^pv_/, "")}`;
    appsApi.services(p.project).then(
      async (all) => {
        const mine = all.filter((s) => s.project === p.project && names.split(",").includes(s.name));
        const seen = await Promise.all(mine.map((s) => appsApi.environments(s.id).then((es) => es.find((e) => e.name === env)?.active?.id ?? null, () => null)));
        if (live) setServices(mine.map((s, i) => ({ id: s.id, name: s.name, seen: seen[i] })).filter((s) => s.seen));
      },
      () => live && setServices([]),
    );
    return () => {
      live = false;
    };
  }, [p.project, names]);
  if (!services.length) return null;
  const env = `pv-${p.id.replace(/^pv_/, "")}`;
  return (
    <div className="mt-1.5 text-[11.5px]">
      {done && <p className="text-subtle">Promoting {done} to production: its build, not built again (roll apps).</p>}
      {error && <p className="break-words text-danger">{error}</p>}
      <div className="flex flex-wrap gap-1.5">
        {services.map((s) => (
          <button
            key={s.id}
            type="button"
            onClick={() => setAsking(s)}
            className="h-6 rounded-md border border-line-2 px-2 text-[11.5px] text-fg hover:bg-fg/[0.05]"
            title="Deploy this preview's build of it to production as is, with production's variables"
          >
            Promote {s.name} to production
          </button>
        ))}
      </div>
      {asking && (
        <Confirm
          word={asking.name}
          action="Promote to production"
          busy={busy}
          onCancel={() => setAsking(null)}
          onConfirm={async () => {
            setBusy(true);
            setError(null);
            try {
              // roll apps promotes only the deployment the sheet showed (a 409 if a newer push
              // deployed since), from the same read the promotion is made of.
              await appsApi.promote(asking.id, "production", env, asking.seen ?? undefined);
              setDone(asking.name);
              setAsking(null);
            } catch (e) {
              setError(errorText(e));
            } finally {
              setBusy(false);
            }
          }}
        >
          Production gets the image this preview runs for {asking.name}, with production's own variables and data; nothing is built again.
        </Confirm>
      )}
    </div>
  );
}

/** What a change breaks inside the API operations main's and its own both have (a parameter
 * that becomes required, a response field that goes): the change's own document's words. */
export function ApiBreaking({ items }: { items: string[] }) {
  if (!items.length) return null;
  return (
    <div className="mt-1.5 text-[11.5px]" aria-label="What it breaks in the operations it keeps">
      <p className="text-danger">It breaks callers of the operations it keeps:</p>
      <ul className="mt-0.5 space-y-0.5 font-mono text-[11px] text-fg [overflow-wrap:anywhere]">
        {items.map((b, i) => (
          <li key={i}>{b}</li>
        ))}
      </ul>
    </div>
  );
}

/** A note's reviewer's own requests through roll in the two minutes before it (Jam's backend
 * logs): newest first, each with its status and time, and one whose trace the preview keeps
 * opens its spans under it. A guest's, and a fork's preview's, say whose words their paths are. */
function NoteRequests({ previewId, requests }: { previewId: string; requests: RequestLine[] }) {
  const [open, setOpen] = useState<number | null>(null);
  const several = new Set(requests.map((r) => r.service)).size > 1;
  const failed = requests.filter((r) => r.status >= 400).length;
  return (
    <details className="mt-1.5" open={failed > 0}>
      <summary className="cursor-pointer text-subtle hover:text-soft">
        Their {requests.length === 1 ? "request" : `${requests.length} requests`} through roll before it
        {failed > 0 && <span className="text-danger"> · {failed} failed</span>}
        {requests.some((r) => r.outside) && " · paths from outside the team"}
      </summary>
      <div className="mt-1 max-h-56 overflow-auto rounded-md border border-line-2 bg-canvas [scrollbar-width:thin]">
        {requests.map((r, i) => {
          const row = (
            <>
              <span className="text-subtle">{new Date(r.at).toLocaleTimeString()}</span>
              <span className={r.status >= 500 ? "text-danger" : r.status >= 400 ? "text-fg" : "text-muted"}>{r.status}</span>
              <span className="text-muted">{r.method}</span>
              <span className="min-w-0 flex-1 truncate text-left text-soft" title={r.path}>
                {r.path}
              </span>
              {several && <span className="text-subtle">{r.service}</span>}
              <span className="text-subtle">{r.ms} ms</span>
            </>
          );
          const line = "flex w-full items-baseline gap-2 px-2.5 py-1 font-mono text-[10.5px]";
          return (
            <div key={`${r.at}-${i}`} className="border-b border-line last:border-b-0">
              {r.trace ? (
                <button type="button" aria-expanded={open === i} aria-label={`${r.method} ${r.path}: its trace`} onClick={() => setOpen(open === i ? null : i)} className={`${line} hover:bg-fg/[0.04]`}>
                  {row}
                  <span className="text-accent">trace</span>
                </button>
              ) : (
                <div className={line}>{row}</div>
              )}
              {open === i && r.trace && <ErrorTrace preview={{ id: previewId }} trace={r.trace} />}
            </div>
          );
        })}
      </div>
    </details>
  );
}

/** A note from the preview's page with its replies (Vercel Comments' threads): anyone on the
 * project replies (a comment review naming the note, which the page lists under it; on a preview
 * of no change, the preview's own, `POST …/notes`) or resolves it (`POST …/notes/{review}/resolve`,
 * kept by previews), and the page stops listing it. */
function NoteThread({ previewId, change, review, where, onDone }: { previewId: string; change: string | null; review: string; where: Pick<Preview, "repo" | "number" | "project">; onDone?: () => void }) {
  const [note, setNote] = useState<string | null>(null);
  // Its author, when roll code counts its words outside the team (a guest's, a reader's who can't
  // push): they mention only if the author is a member who opens previews.
  const [outsideBy, setOutsideBy] = useState<string | undefined>();
  // The work item roll made of it (`POST …/notes/{review}/work`), if any.
  const [made, setMade] = useState<number | null>(null);
  // Its reviewer's own requests through roll before it, when they kept them.
  const [requests, setRequests] = useState<RequestLine[]>([]);
  // Whether it keeps a session replay (read only when it's opened).
  const [recorded, setRecorded] = useState(false);
  const [replies, setReplies] = useState<{ id: string; by: string; text: string; outside?: boolean }[]>([]);
  const [reply, setReply] = useState("");
  const [state, setState] = useState<"idle" | "busy" | "done">("idle");
  const [error, setError] = useState<string | null>(null);
  // What the note is about: the picture its reviewer took of their own tab, or as the next
  // screenshot run cropped it from the page.
  const [crop, setCrop] = useState<{ url: string; as: string | null; own: boolean } | null>(null);
  useEffect(() => {
    let url: string | null = null;
    let live = true;
    noteCropUrl(previewId, review).then(
      (c) => {
        url = c?.url ?? null;
        if (live) setCrop(c);
        else if (url) URL.revokeObjectURL(url);
      },
      () => {},
    );
    return () => {
      live = false;
      if (url) URL.revokeObjectURL(url);
    };
  }, [previewId, review]);
  // A preview of no change keeps its notes itself: its own list has the note and its replies.
  const own = () =>
    previewsApi.notes(previewId).then(
      (n) => {
        const mine = n.notes.find((x) => x.id === review);
        if (!mine) return setError("That note isn't open on this preview.");
        setNote(mine.note);
        setOutsideBy(mine.by.startsWith("guest:") ? mine.by : undefined);
        setRequests(mine.requests ?? []);
        setRecorded(mine.recording === true);
        setReplies(mine.replies.map((x) => ({ id: x.id, by: x.by, text: x.note, outside: x.outside })));
      },
      (e) => setError(errorText(e)),
    );
  const load = () =>
    change === null
      ? own()
      : codeApi.reviews(change).then(
          (all) => {
            const r = all.find((x) => x.id === review);
            if (!r) return setError("That note isn't on this change.");
            setNote(r.body.split("\n\n")[1] ?? r.body);
            setOutsideBy(r.outside === true || r.reviewer.name.startsWith("guest:") ? r.reviewer.name : undefined);
            previewsApi.notes(previewId).then(
              (n) => {
                const mine = n.notes.find((x) => x.id === review);
                setMade(mine?.work?.number ?? null);
                setRequests(mine?.requests ?? []);
                setRecorded(mine?.recording === true);
              },
              () => {},
            );
            setReplies(
              all
                .filter((x) => !x.dismissed && replyOf(x.body)?.note === review)
                .sort((a, b) => a.created_at - b.created_at)
                .map((x) => ({ id: x.id, by: x.reviewer.name, text: replyOf(x.body)?.text ?? "", outside: x.outside === true || x.reviewer.name.startsWith("guest:") })),
            );
          },
          (e) => setError(errorText(e)),
        );
  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [change, review]);
  if (error) return <p className="text-[11.5px] text-danger">{error}</p>;
  if (state === "done") return <p className="text-[11.5px] text-subtle">This note is resolved: the page no longer lists it.</p>;
  const button = "h-6 rounded-md border border-line-2 px-2 text-[11.5px] text-fg hover:bg-fg/[0.05] disabled:opacity-40";
  return (
    <div className="rounded-lg border border-line-2 bg-raised px-2.5 py-2 text-[11.5px] inset-shadow-highlight">
      <p className="text-muted">A note on the preview's page</p>
      {note && (
        <p className="mt-1 break-words text-fg">
          <MentionText text={note} project={where.project} by={outsideBy} />
        </p>
      )}
      {crop && (
        <figure className="mt-1.5">
          <img src={crop.url} alt={crop.own ? "Their screen when they left the note" : "The part of the page the note is about"} className="max-h-48 max-w-full rounded-md border border-line-2" />
          {crop.own ? (
            <figcaption className="mt-0.5 text-[10.5px] text-subtle">Their own screen, from their browser</figcaption>
          ) : (
            crop.as && <figcaption className="mt-0.5 font-mono text-[10.5px] text-subtle">As they saw it: {crop.as}</figcaption>
          )}
        </figure>
      )}
      {requests.length > 0 && <NoteRequests previewId={previewId} requests={requests} />}
      {recorded && <NoteReplay previewId={previewId} note={review} projectId={where.project} />}
      {replies.map((r) => (
        <div key={r.id} className="mt-1.5 border-l border-line-2 pl-2">
          <p className="text-subtle">{r.by}</p>
          <p className="break-words text-fg">
            <MentionText text={r.text} project={where.project} by={r.outside ? r.by : undefined} />
          </p>
        </div>
      ))}
      <MentionTextarea
        project={where.project}
        aria-label="Reply"
        value={reply}
        onValue={setReply}
        placeholder="Reply…"
        rows={2}
        className="mt-2 w-full rounded-md border border-line-2 bg-canvas px-2 py-1.5 text-[11.5px] outline-none transition-colors placeholder:text-subtle focus:border-accent/60"
      />
      <div className="mt-1.5 flex justify-end gap-1.5">
        <button
          type="button"
          disabled={state === "busy" || note === null || !reply.trim()}
          onClick={async () => {
            setState("busy");
            try {
              if (change === null) await previewsApi.postNote(previewId, replyBody(review, reply));
              else await codeApi.submitReview(change, { verdict: "comment", body: replyBody(review, reply) });
              setReply("");
              await load();
            } catch (e) {
              setError(errorText(e));
            } finally {
              setState("idle");
            }
          }}
          className={button}
        >
          Reply
        </button>
        <button
          type="button"
          disabled={state === "busy" || note === null}
          onClick={async () => {
            setState("busy");
            try {
              await previewsApi.resolveNote(previewId, review);
              setState("done");
              onDone?.();
            } catch (e) {
              setError(errorText(e));
            }
          }}
          className={button}
        >
          {state === "busy" ? "Working…" : "Resolve"}
        </button>
        {where.repo && change !== null && (
          <button
            type="button"
            disabled={state === "busy" || note === null || made !== null}
            title="An issue in the repo, with the note and its page: someone, or an agent, picks it up"
            onClick={async () => {
              setState("busy");
              try {
                setMade((await previewsApi.noteWork(previewId, review)).number);
                await load();
              } catch (e) {
                setError(errorText(e));
              } finally {
                setState("idle");
              }
            }}
            className={button}
          >
            {made !== null ? `Issue #${made}` : "Make an issue"}
          </button>
        )}
      </div>
      {made !== null && where.repo && (
        <p className="mt-1 text-right text-[11px]">
          <a href={`/${where.repo}/work`} className="text-accent hover:underline">
            Open the repo's work
          </a>
        </p>
      )}
    </div>
  );
}

/** The mail the preview's services sent, caught by roll (never delivered): who it was for and
 * its subject, each opened as text (never rendered: it's the preview's own content). */
function Mail({ id }: { id: string }) {
  const [list, setList] = useState<CaughtMail[] | null>(null);
  const [open, setOpen] = useState<{ id: string; text: string } | null>(null);
  useEffect(() => {
    let live = true;
    previewsApi.mail(id).then(
      (r) => live && setList(r.mail),
      () => live && setList([]),
    );
    return () => {
      live = false;
    };
  }, [id]);
  if (!list?.length) return null;
  return (
    <>
      <Label>Mail caught ({list.length})</Label>
      <div className="rounded-lg border border-line-2 bg-raised inset-shadow-highlight">
        {list.map((m) => (
          <div key={m.id} className="border-t border-line px-2.5 py-1.5 first:border-t-0">
            <button
              type="button"
              onClick={async () => setOpen(open?.id === m.id ? null : { id: m.id, text: await previewsApi.mailText(id, m.id).catch(errorText) })}
              aria-expanded={open?.id === m.id}
              className="flex w-full min-w-0 items-center gap-2 text-left text-[11.5px]"
            >
              <span className="truncate">{m.subject ?? "(no subject)"}</span>
              <span className="ml-auto shrink-0 truncate font-mono text-[10.5px] text-subtle">to {m.to.join(", ")}</span>
            </button>
            {open?.id === m.id && (
              <pre className="mt-1 max-h-56 overflow-auto rounded-md border border-line px-2 py-1.5 font-mono text-[10.5px] whitespace-pre-wrap [overflow-wrap:anywhere] text-muted">{open.text}</pre>
            )}
          </div>
        ))}
      </div>
      <p className="mt-1 text-[11px] text-subtle">Its services' mail stops here: nobody in its data got it.</p>
    </>
  );
}

/** Copy a data branch's connection (`DATABASE_URL`, …: the branch's own credentials), to query
 * what the preview sees from a laptop (Neon's connection strings). Fetched only when asked. */
function CopyConnection({ previewId, kind, parent, name }: { previewId: string; kind: PreviewKind; parent: string; name: string }) {
  const [state, setState] = useState<"idle" | "busy" | "copied" | "none">("idle");
  return (
    <button
      type="button"
      disabled={state === "busy"}
      onClick={async () => {
        setState("busy");
        try {
          const { branches } = await previewsApi.connections(previewId);
          const url = Object.values(branches.find((b) => b.kind === kind && b.parent === parent)?.vars ?? {})[0];
          if (!url) return setState("none");
          await copyPlain(url);
          setState("copied");
          setTimeout(() => setState("idle"), 1500);
        } catch {
          setState("none");
        }
      }}
      aria-label={`Copy ${name}'s connection`}
      title={state === "copied" ? "Copied" : state === "none" ? "No connection to copy" : "Copy its connection (the branch's own credentials)"}
      className="grid size-6 shrink-0 place-items-center rounded-md text-muted hover:bg-fg/[0.06] hover:text-fg disabled:opacity-40"
    >
      {state === "copied" ? <Check className="size-3.5" /> : <Copy className="size-3.5" />}
    </button>
  );
}

/** A service's link, with the preview's access, as a QR code to scan (Vercel's toolbar): fetched
 * when asked, released when closed. */
export function PhoneCode({ id, service }: { id: string; service: string }) {
  const [src, setSrc] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let url: string | null = null;
    let live = true;
    qrUrl(id, service).then(
      (u) => {
        url = u;
        if (live) setSrc(u);
        else URL.revokeObjectURL(u);
      },
      (e) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
      if (url) URL.revokeObjectURL(url);
    };
  }, [id, service]);
  if (error) return <p className="mt-1 text-[11px] text-danger">{error}</p>;
  return (
    <div className="mt-1.5 flex items-center gap-2.5">
      {src ? <img src={src} alt={`A QR code that opens ${service} on a phone`} className="size-28 rounded-md bg-white p-1" /> : <div className="size-28 rounded-md bg-fg/[0.04]" />}
      <p className="text-[11px] text-subtle">Scan it with a phone's camera: it opens with the preview's access, so share it only with people who may see it.</p>
    </div>
  );
}

/** Lines a followed log keeps. */
const LOG_KEEP = 2000;

/** What its running services use, read again every 15 s while one runs and the sheet is in view. */
function useServiceMetrics(p: Preview): Map<string, ServiceMetrics> {
  const [m, setM] = useState<Map<string, ServiceMetrics>>(new Map());
  const running = p.services.some((s) => s.state === "running");
  const visible = useVisible();
  useEffect(() => {
    if (!running || !visible) {
      setM(new Map());
      return;
    }
    let live = true;
    const read = () =>
      previewsApi.metrics(p.id).then(
        (r) => live && setM(new Map(r.services.map((x) => [x.service, x]))),
        () => {},
      );
    void read();
    const t = setInterval(read, 15_000);
    return () => {
      live = false;
      clearInterval(t);
    };
  }, [p.id, running, visible]);
  return m;
}

/** `0.25 CPU · 96 of 256 MB`. */
function metricsText(m: ServiceMetrics): string {
  const mb = Math.round(m.memory_bytes / (1024 * 1024));
  return `${m.cpu < 0.01 ? "0" : m.cpu.toFixed(2)} CPU · ${mb}${m.memory_mb > 0 ? ` of ${m.memory_mb}` : ""} MB`;
}

/** Its latest requests through roll (Vercel's request log): newest first, errors at a glance. */
/** Its recent GETs (and kept writes, on copies of both previews' data) replayed against main's preview (Signadot's SmartTests): what answered differently. */
function Replay({ preview: p }: { preview: Preview }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const r = p.replay;
  const differs = (r?.requests ?? []).filter((q) => q.status !== q.main_status || q.removed.length > 0);
  // Both sides refused it (401 or 403): not exercised, never "as main's did".
  const refused = (r?.requests ?? []).filter((q) => q.exercised === false).length;
  const ran = (r?.requests.length ?? 0) - refused;
  const said = (s: number) => (s === 0 ? "no answer" : String(s));
  return (
    <div className="mb-3 flex flex-col gap-1.5 rounded-lg border border-line-2 bg-canvas px-2.5 py-2 text-[11.5px]">
      <div className="flex items-center gap-2">
        <span className="min-w-0 flex-1 text-muted">
          {!r ? "Replay its recent requests against main's preview." : r.ok === null ? "Replaying against main's preview…" : r.error ? `Couldn't replay: ${r.error}` : differs.length ? `${differs.length} of ${r.requests.length} answered differently from main's` : ran === 0 ? "Nothing was exercised: both sides refused every request" : `All ${ran} exercised answered as main's did`}
        </span>
        <button
          type="button"
          disabled={busy || r?.ok === null}
          onClick={async () => {
            setBusy(true);
            try {
              await previewsApi.replay(p.id);
              setError(null);
            } catch (e) {
              setError(errorText(e));
            } finally {
              setBusy(false);
            }
          }}
          className="h-6 rounded-md border border-line-2 px-2 text-[11.5px] text-fg hover:bg-fg/[0.05] disabled:opacity-40"
        >
          {r ? "Replay again" : "Replay"}
        </button>
      </div>
      {differs.slice(0, 8).map((q) => (
        <p key={`${q.service}${q.method}${q.path}`} className="min-w-0 break-words font-mono text-[10.5px] text-danger">
          {q.method && q.method !== "GET" ? `${q.method} ` : ""}{q.path} {said(q.status)} (main {said(q.main_status)}){q.removed.length ? ` · lost ${q.removed.slice(0, 4).join(", ")}` : ""}
        </p>
      ))}
      {r && r.ok !== null && refused > 0 && <p className="text-muted">{refused} not exercised: 401 or 403 on both sides.</p>}
      {r?.sign_in && <p className="text-muted">{r.sign_in.signed_in ? "Both runs signed in first." : `Replayed signed out: ${r.sign_in.why ?? "its sign-in said nothing"}`}</p>}
      {r?.copies_error && <p className="text-muted">Not on copies of the data (GETs asked as they serve, writes not replayed): {r.copies_error}</p>}
      {error && <p className="text-danger">{error}</p>}
    </div>
  );
}

function Requests({ preview: p }: { preview: Preview }) {
  const [list, setList] = useState<RequestLine[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [errorsOnly, setErrorsOnly] = useState(false);
  const [n, setN] = useState(0);
  useEffect(() => {
    let live = true;
    setError(null);
    previewsApi.requests(p.id).then(
      (r) => live && setList(r.requests),
      (e) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [p.id, n]);
  const shown = (list ?? []).filter((r) => !errorsOnly || r.status >= 400);
  const several = p.services.length > 1;
  return (
    <>
      {p.change && <Replay preview={p} />}
      <div className="mb-2 flex items-center gap-2">
        <label className="flex flex-1 items-center gap-1.5 text-[11.5px] text-muted">
          <input type="checkbox" checked={errorsOnly} onChange={(e) => setErrorsOnly(e.target.checked)} className="accent-accent" />
          Errors only (4xx, 5xx)
        </label>
        <button onClick={() => setN((x) => x + 1)} aria-label="Read the requests again" className="grid size-7 place-items-center rounded-md text-muted hover:bg-fg/[0.06] hover:text-fg">
          <RefreshCw className="size-3.5" />
        </button>
      </div>
      {error ? (
        <p className="text-[11.5px] text-danger">{error}</p>
      ) : !list ? (
        <div className="text-[11.5px] text-subtle"><Connecting shape="lines" rows={2} label="Loading…" /></div>
      ) : !shown.length ? (
        <p className="text-[11.5px] text-subtle">{list.length ? "No errors among its latest requests." : "No requests through roll yet (services on roll apps keep their own)."}</p>
      ) : (
        <div className="max-h-[60vh] overflow-auto rounded-lg border border-line-2 bg-canvas [scrollbar-width:thin]">
          {shown.map((r, i) => (
            <div key={`${r.at}-${i}`} className="flex items-baseline gap-2 border-b border-line px-2.5 py-1 font-mono text-[10.5px] last:border-b-0">
              <span className="text-subtle">{new Date(r.at).toLocaleTimeString()}</span>
              <span className={r.status >= 500 ? "text-danger" : r.status >= 400 ? "text-fg" : "text-muted"}>{r.status}</span>
              <span className="text-muted">{r.method}</span>
              <span className="min-w-0 flex-1 truncate text-soft" title={r.path}>
                {r.path}
              </span>
              {several && <span className="text-subtle">{r.service}</span>}
              <span className="text-subtle">{r.ms} ms</span>
            </div>
          ))}
        </div>
      )}
      <Traces preview={p} n={n} />
    </>
  );
}

/** Its recent traces (the project's `traces`), newest first; one opens to its spans as bars on
 * the trace's time. Masked by the server as its logs are. */
function Traces({ preview: p, n }: { preview: Preview; n: number }) {
  const [list, setList] = useState<TraceSummary[] | null>(null);
  const [routes, setRoutes] = useState<RouteTime[]>([]);
  const [open, setOpen] = useState<{ trace: string; spans: TraceSpan[]; repeated?: Repeated | null } | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    previewsApi.traces(p.id, 60).then(
      (r) => live && setList(r.traces),
      (e) => live && setError(errorText(e)),
    );
    previewsApi.routes(p.id, 60).then(
      (r) => live && setRoutes(r.routes),
      () => live && setRoutes([]),
    );
    return () => {
      live = false;
    };
  }, [p.id, n]);
  const show = async (trace: string) => {
    if (open?.trace === trace) return setOpen(null);
    try {
      setOpen(await previewsApi.trace(p.id, trace));
    } catch (e) {
      setError(errorText(e));
    }
  };
  if (!list || (!list.length && !error)) return null;
  return (
    <div className="mt-3 border-t border-line pt-3" data-section="routes">
      <Label>Traces</Label>
      {error && <p className="mb-1.5 text-[11.5px] text-danger">{error}</p>}
      {routes.length > 0 && (
        <div className="mb-2 rounded-lg border border-line-2 bg-canvas">
          {/* A route a row of its own: its name the full width (a sheet is narrow), its times under it. */}
          {routes.slice(0, 12).map((r) => (
            <div key={r.name} className="border-b border-line px-2.5 py-1 font-mono last:border-b-0" title={r.slower ? "clearly slower than main's preview" : undefined}>
              <div className="flex items-baseline gap-2 text-[10.5px]">
                <span className={`min-w-0 flex-1 truncate ${r.slower || r.over_budget ? "text-danger" : "text-soft"}`} title={r.name}>
                  {r.name}
                </span>
                {r.repeated && <RepeatedTag repeated={r.repeated} />}
              </div>
              <div className="flex flex-wrap gap-x-3 text-[10px] text-subtle tabular-nums">
                <span>{r.count}×</span>
                <span className={r.slower || r.over_budget ? "text-danger" : "text-muted"}>p50 {r.p50_ms} ms</span>
                {r.budget_ms != null && <span className={r.over_budget ? "text-danger" : ""}>budget {r.budget_ms} ms</span>}
                <span>p95 {r.p95_ms} ms</span>
                <span>main {r.main_p50_ms == null ? "—" : `${r.main_p50_ms} ms`}</span>
                {r.grew && (
                  <span className="min-w-0 truncate text-danger" title={`${r.grew.span}: ${r.grew.ms} ms here, ${r.grew.main_ms} ms on main's preview`}>
                    {r.grew.span} +{r.grew.ms - r.grew.main_ms} ms
                  </span>
                )}
              </div>
            </div>
          ))}
        </div>
      )}
      <div className="max-h-[50vh] overflow-auto rounded-lg border border-line-2 bg-canvas [scrollbar-width:thin]">
        {list.map((t) => (
          <div key={t.trace} className="border-b border-line last:border-b-0">
            <button onClick={() => void show(t.trace)} className="flex w-full items-baseline gap-2 px-2.5 py-1 text-left font-mono text-[10.5px] hover:bg-fg/[0.04]">
              <span className="text-subtle">{new Date(t.start_ms).toLocaleTimeString()}</span>
              <span className={`min-w-0 flex-1 truncate ${t.error ? "text-danger" : "text-soft"}`} title={t.name}>
                {t.name}
              </span>
              {t.repeated && <RepeatedTag repeated={t.repeated} />}
              <span className="text-subtle">{t.spans} spans</span>
              <span className="text-muted">{t.ms} ms</span>
            </button>
            {open?.trace === t.trace && open.repeated && (
              <p className="px-2.5 pt-1 font-mono text-[10px] text-danger">
                runs {open.repeated.count}× <span className="text-soft">{open.repeated.statement}</span>. One query a row is an N+1: batch it, or join.
              </p>
            )}
            {open?.trace === t.trace && <Waterfall spans={open.spans} />}
          </div>
        ))}
      </div>
    </div>
  );
}

/** A statement a trace runs many times (Sentry's N+1), the statement in its title. */
function RepeatedTag({ repeated }: { repeated: Repeated }) {
  return (
    <span className="shrink-0 rounded border border-danger/40 px-1 text-[9.5px] text-danger" title={`${repeated.count}× ${repeated.statement}`}>
      N+1
    </span>
  );
}

/** A trace's spans as bars on its own time, nested by their parents' order. */
function Waterfall({ spans }: { spans: TraceSpan[] }) {
  const t0 = Math.min(...spans.map((s) => s.start));
  const total = Math.max(1, Math.max(...spans.map((s) => s.end)) - t0);
  return (
    <div className="space-y-0.5 px-2.5 pt-0.5 pb-2">
      {spans.map((s) => (
        <div key={s.span} className="font-mono text-[10px]" title={(s.attrs ?? []).map(([k, v]) => `${k}=${v}`).join("\n")}>
          <div className="flex items-baseline gap-2">
            <span title={s.name} className={`min-w-0 flex-1 truncate ${s.error ? "text-danger" : "text-muted"}`}>{s.name}</span>
            <span className="text-subtle">{Math.round((s.end - s.start) / 1e6)} ms</span>
          </div>
          <div className="relative h-1 rounded-full bg-line">
            <div className={`absolute h-1 rounded-full ${s.error ? "bg-danger" : "bg-accent/70"}`} style={{ left: `${((s.start - t0) / total) * 100}%`, width: `${Math.max(0.5, ((s.end - s.start) / total) * 100)}%` }} />
          </div>
        </div>
      ))}
    </div>
  );
}

/** The trace an error's sample names: its request's spans, under the sample. */
function ErrorTrace({ preview: p, trace }: { preview: Pick<Preview, "id">; trace: string }) {
  const [spans, setSpans] = useState<TraceSpan[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    previewsApi.trace(p.id, trace).then(
      (r) => live && setSpans(r.spans),
      (e) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [p.id, trace]);
  const ms = spans?.length ? Math.round((Math.max(...spans.map((s) => s.end)) - Math.min(...spans.map((s) => s.start))) / 1e6) : 0;
  return (
    <div className="rise border-t border-line pt-1.5">
      <p className="px-2.5 font-mono text-[10px] text-subtle">
        {error ? <span className="text-danger">{error}</span> : spans ? `its request's trace: ${spans.length} spans, ${ms} ms` : "its request's trace…"}
      </p>
      {spans && <Waterfall spans={spans} />}
    </div>
  );
}

/** Spans the Errors tab reads, in minutes. */
const ERROR_SPANS = [
  [60, "1 hour"],
  [360, "6 hours"],
  [1440, "24 hours"],
] as const;

/** Its services' errors, grouped (Sentry's issues, from its output alone): newest first, each opening to its newest sample. */
function Errors({ preview: p }: { preview: Preview }) {
  const [minutes, setMinutes] = useState<number>(60);
  const [list, setList] = useState<ErrorGroup[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [open, setOpen] = useState<string | null>(null);
  const [n, setN] = useState(0);
  useEffect(() => {
    let live = true;
    setError(null);
    setList(null);
    previewsApi.errors(p.id, minutes).then(
      (r) => live && setList(r.groups),
      (e) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [p.id, minutes, n]);
  const several = p.services.length > 1;
  return (
    <>
      <div className="mb-2 flex items-center gap-2">
        <select
          aria-label="Span"
          value={minutes}
          onChange={(e) => setMinutes(Number(e.target.value))}
          className="h-7 min-w-0 flex-1 rounded-md border border-line-2 bg-canvas px-2 text-[11.5px] outline-none focus:border-accent/60"
        >
          {ERROR_SPANS.map(([m, label]) => (
            <option key={m} value={m}>
              Last {label}
            </option>
          ))}
        </select>
        <button onClick={() => setN((x) => x + 1)} aria-label="Read the errors again" className="grid size-7 place-items-center rounded-md text-muted hover:bg-fg/[0.06] hover:text-fg">
          <RefreshCw className="size-3.5" />
        </button>
      </div>
      {error ? (
        <p className="text-[11.5px] text-danger">{error}</p>
      ) : !list ? (
        <div className="text-[11.5px] text-subtle"><Connecting shape="lines" rows={2} label="Loading…" /></div>
      ) : !list.length ? (
        <p className="text-[11.5px] text-subtle">No errors in its output.</p>
      ) : (
        <ul className="overflow-hidden rounded-lg border border-line-2 bg-canvas" aria-label="Errors">
          {list.map((g) => {
            const key = `${g.service}/${g.fingerprint}`;
            const shown = open === key;
            return (
              <li key={key} className="border-b border-line last:border-b-0">
                <button onClick={() => setOpen(shown ? null : key)} aria-expanded={shown} className="flex w-full items-baseline gap-2 px-2.5 py-1.5 text-left hover:bg-fg/[0.03]">
                  <span className="w-9 shrink-0 text-right font-mono text-[10.5px] text-danger tabular-nums" title={`${g.count} since ${new Date(g.first_seen).toLocaleString()}`}>
                    {g.count > 999 ? "999+" : `${g.count}×`}
                  </span>
                  <span className="min-w-0 flex-1 truncate font-mono text-[11px] text-soft" title={g.title}>
                    {g.title}
                  </span>
                  {several && <span className="shrink-0 font-mono text-[10.5px] text-subtle">{g.service}</span>}
                  <span className="shrink-0 text-[10.5px] text-subtle" title={new Date(g.last_seen).toLocaleString()}>
                    {since(g.last_seen)}
                  </span>
                </button>
                {shown && (
                  <pre className="rise max-h-[40vh] overflow-auto border-t border-line px-2.5 py-2 font-mono text-[10.5px] leading-relaxed whitespace-pre-wrap text-soft [scrollbar-width:thin]">{g.sample}</pre>
                )}
                {shown && g.trace && <ErrorTrace preview={p} trace={g.trace} />}
                {shown && p.repo && <ErrorWork preview={p} group={g} />}
              </li>
            );
          })}
        </ul>
      )}
    </>
  );
}

/** A look at a data branch (Neon's Tables): its tables as the branch's own role sees them, and a
 * table's first rows, read-only, cells as text (the branch's data, masked as the preview's is). */
/** Restore points (Neon's snapshots): the preview's Postgres, NoSQL, Redis, stream and search data saved now and put back later,
 * after a test run or a demo changed it. Putting one back is the preview's next converge. */
function RestorePoints({ previewId, busy, run }: { previewId: string; busy: string | null; run: (key: string, fn: () => Promise<Preview>) => Promise<boolean> }) {
  const [points, setPoints] = useState<{ points: RestorePoint[]; max: number } | null>(null);
  const [label, setLabel] = useState("");
  const [working, setWorking] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = () => previewsApi.restorePoints(previewId).then(setPoints, (e) => setError(errorText(e)));
  useEffect(() => {
    let live = true;
    previewsApi.restorePoints(previewId).then(
      (v) => live && setPoints(v),
      (e) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [previewId]);
  const act = async (key: string, fn: () => Promise<unknown>) => {
    setWorking(key);
    setError(null);
    try {
      await fn();
      await load();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setWorking(null);
    }
  };
  const full = !!points && points.points.length >= points.max;
  return (
    <>
      <Label>
        <span>Restore points</span>
      </Label>
      <div className="rounded-lg border border-line-2 bg-raised inset-shadow-highlight">
        {points?.points.map((pt) => (
          <div key={pt.id} className="flex items-center gap-2 border-t border-line px-2.5 py-1.5 first:border-t-0">
            <div className="min-w-0 flex-1 leading-tight">
              <div className="truncate text-[11.5px]">{pt.label || "Restore point"}</div>
              <div className="mt-0.5 truncate font-mono text-[10.5px] text-subtle">
                {since(pt.at)} · {pt.by} · {pt.data.join(", ")}
              </div>
            </div>
            <button
              disabled={busy !== null || working !== null}
              onClick={() => run(`restore:${pt.id}`, () => previewsApi.restorePoint(previewId, pt.id))}
              title="Put the data back as this point left it: its services sleep meanwhile, and the seed doesn't run again"
              className="min-h-6 shrink-0 rounded px-1.5 py-0.5 text-[11px] text-muted hover:bg-fg/[0.06] hover:text-fg disabled:opacity-40"
            >
              {busy === `restore:${pt.id}` ? <span className="shimmer">Putting back…</span> : "Restore"}
            </button>
            <button
              disabled={working !== null}
              onClick={() => act(`delete:${pt.id}`, () => previewsApi.deletePoint(previewId, pt.id))}
              aria-label={`Delete ${pt.label || pt.id}`}
              className="grid size-6 shrink-0 place-items-center rounded-md text-muted hover:bg-fg/[0.06] hover:text-fg disabled:opacity-40"
            >
              <Trash2 className="size-3.5" strokeWidth={1.5} />
            </button>
          </div>
        ))}
        <form
          className="flex items-center gap-2 border-t border-line px-2.5 py-1.5 first:border-t-0"
          onSubmit={(e) => {
            e.preventDefault();
            act("save", async () => {
              await previewsApi.savePoint(previewId, label);
              setLabel("");
            });
          }}
        >
          <input
            value={label}
            onChange={(e) => setLabel(e.target.value)}
            maxLength={60}
            placeholder={full ? `${points?.max} kept at most: delete one first` : "Label (optional), e.g. before the test run"}
            disabled={full}
            aria-label="Restore point label"
            className="h-6 min-w-0 flex-1 bg-transparent text-[11.5px] outline-none placeholder:text-subtle"
          />
          <button type="submit" disabled={full || working !== null || !points} className="min-h-6 shrink-0 rounded px-1.5 py-0.5 text-[11px] text-muted hover:bg-fg/[0.06] hover:text-fg disabled:opacity-40">
            {working === "save" ? <span className="shimmer">Saving…</span> : "Save now"}
          </button>
        </form>
      </div>
      {error && <p className="mt-1 text-[11.5px] break-words text-danger">{error}</p>}
    </>
  );
}

function DataBrowser({ previewId, resource }: { previewId: string; resource: string }) {
  const [tables, setTables] = useState<{ name: string; rows: number }[] | null>(null);
  const [table, setTable] = useState<string | null>(null);
  const [rows, setRows] = useState<{ columns: string[]; rows: (string | null)[][]; more: boolean } | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    previewsApi.browse(previewId, resource).then(
      (b) => live && "tables" in b && setTables(b.tables),
      (e) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [previewId, resource]);
  useEffect(() => {
    if (!table) return;
    let live = true;
    setRows(null);
    previewsApi.browse(previewId, resource, table).then(
      (b) => live && "columns" in b && setRows(b),
      (e) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [previewId, resource, table]);
  if (error) return <p className="mt-1.5 text-[11.5px] text-danger">{error}</p>;
  if (!tables) return <div className="mt-1.5"><Connecting shape="lines" rows={2} label="Reading its tables…" /></div>;
  return (
    <div className="mt-1.5 rounded-lg border border-line-2 bg-canvas p-2 text-[11.5px]">
      {!tables.length ? (
        <p className="text-subtle">The branch's role can read no tables.</p>
      ) : (
        <select aria-label="Table" value={table ?? ""} onChange={(e) => setTable(e.target.value || null)} className="h-7 w-full rounded-md border border-line-2 bg-canvas px-2 font-mono text-[11px] outline-none focus:border-accent/60">
          <option value="">A table…</option>
          {tables.map((t) => (
            <option key={t.name} value={t.name}>
              {t.name} (about {t.rows} rows)
            </option>
          ))}
        </select>
      )}
      {table && !rows && <p className="mt-1.5 text-subtle">Reading {table}…</p>}
      {rows && (
        <div className="mt-1.5 max-h-[40vh] overflow-auto [scrollbar-width:thin]">
          <table className="w-max min-w-full border-collapse font-mono text-[10.5px]">
            <thead>
              <tr>
                {rows.columns.map((c) => (
                  <th key={c} className="sticky top-0 border-b border-line bg-canvas px-1.5 py-1 text-left font-normal text-muted">
                    {c}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {rows.rows.map((r, i) => (
                <tr key={i} className="border-b border-line last:border-b-0">
                  {r.map((v, j) => (
                    <td key={j} className={`max-w-64 truncate px-1.5 py-0.5 ${v === null ? "text-subtle" : "text-soft"}`} title={v ?? "null"}>
                      {v ?? "null"}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
          {rows.more && <p className="mt-1 text-subtle">The first 50 rows.</p>}
        </div>
      )}
    </div>
  );
}

/** An error group made a work item in the preview's repo (its sample as the preview shows it,
 * masked): someone, or an agent, picks it up. */
function ErrorWork({ preview: p, group }: { preview: Preview; group: ErrorGroup }) {
  const [state, setState] = useState<"idle" | "busy" | { made: number } | { error: string }>("idle");
  if (typeof state === "object" && "made" in state)
    return (
      <p className="border-t border-line px-2.5 py-1.5 text-[11px] text-soft">
        Issue #{state.made}
        {" · "}
        <a href={`/${p.repo}/work`} className="text-accent hover:underline">
          open the repo's issues
        </a>
      </p>
    );
  return (
    <div className="flex items-center justify-end gap-2 border-t border-line px-2.5 py-1.5 text-[11px]">
      {typeof state === "object" && "error" in state && <span className="mr-auto text-danger">{state.error}</span>}
      <button
        type="button"
        disabled={state === "busy"}
        onClick={async () => {
          if (!p.repo) return;
          setState("busy");
          try {
            const item = await codeApi.createWork(p.repo, workFromError(p, group));
            setState({ made: item.number });
          } catch (e) {
            setState({ error: errorText(e) });
          }
        }}
        className="h-6 rounded-md border border-line-2 px-2 text-fg hover:bg-fg/[0.05] disabled:opacity-40"
      >
        {state === "busy" ? "Making…" : "Make an issue"}
      </button>
    </div>
  );
}

/** A shell in one of the preview's services (Render's shell, `heroku run`): opened on request, its
 * screen in a terminal, closed when it ends or the tab goes. A `roll.toml` service's is previews'
 * (`…/previews/{id}/shell`); a roll apps service's is roll apps' own, on the preview's `pv-`
 * environment, as Promote finds it (the project's roll apps service of that name). */
function Shell({ preview: p }: { preview: Preview }) {
  const [service, setService] = useState(p.services[0]?.name ?? "");
  // The session, and the roll apps service it's on (null: previews' own).
  const [session, setSession] = useState<{ id: string; apps: string | null } | null>(null);
  const [state, setState] = useState<"idle" | "opening" | "ended">("idle");
  const [error, setError] = useState<string | null>(null);
  // The preview's services that roll apps runs: name → roll apps service id, for a service of
  // that name with this preview's `pv-` environment (a production service that shares a
  // `roll.toml` service's name isn't it), as previews' own `find` decides.
  const env = `pv-${p.id.replace(/^pv_/, "")}`;
  const [onApps, setOnApps] = useState<Record<string, string>>({});
  useEffect(() => {
    let live = true;
    appsApi.services(p.project).then(
      async (all) => {
        const mine = all.filter((s) => s.project === p.project);
        const has = await Promise.all(mine.map((s) => appsApi.environments(s.id).then((es) => es.some((e) => e.name === env), () => false)));
        if (live) setOnApps(Object.fromEntries(mine.filter((_, i) => has[i]).map((s) => [s.name, s.id])));
      },
      () => live && setOnApps({}),
    );
    return () => {
      live = false;
    };
  }, [p.project, env]);
  if (!p.services.length) return <p className="text-[11.5px] text-subtle">No services, so no shell.</p>;
  const apps = onApps[service] ?? null;
  const open = async () => {
    setError(null);
    setState("opening");
    try {
      const { id } = apps ? await appsApi.openShell(apps, env, { cols: 80, rows: 24 }) : await previewsApi.openShell(p.id, { service, cols: 80, rows: 24 });
      setSession({ id, apps });
      setState("idle");
    } catch (e) {
      setError(errorText(e));
      setState("idle");
    }
  };
  return (
    <>
      <div className="mb-2 flex items-center gap-2">
        <select
          aria-label="Service"
          value={service}
          disabled={!!session}
          onChange={(e) => setService(e.target.value)}
          className="h-7 min-w-0 flex-1 rounded-md border border-line-2 bg-canvas px-2 font-mono text-[11.5px] outline-none focus:border-accent/60"
        >
          {p.services.map((s) => (
            <option key={s.name} value={s.name}>
              {s.name}
            </option>
          ))}
        </select>
        {session ? (
          <button onClick={() => setSession(null)} aria-label="Close the shell" className="flex h-7 items-center gap-1.5 rounded-md border border-line-2 px-2.5 text-[11.5px] text-soft hover:bg-fg/[0.06] hover:text-fg">
            <X className="size-3.5" /> Close
          </button>
        ) : (
          <button onClick={() => void open()} disabled={state === "opening"} className="flex h-7 items-center gap-1.5 rounded-md bg-fg px-2.5 text-[11.5px] font-medium text-canvas disabled:opacity-60">
            <SquareTerminal className="size-3.5" /> {state === "opening" ? "Opening…" : state === "ended" ? "Open another" : "Open a shell"}
          </button>
        )}
      </div>
      {session ? (
        <TerminalScreen
          key={session.id}
          session={session.id}
          className="h-[52vh] rounded-lg border border-line-2 bg-canvas p-1.5"
          link={
            session.apps
              ? {
                  follow: (h) => followAppsShell(session.apps!, env, session.id, h),
                  keys: (data) => appsApi.shellKeys(session.apps!, env, session.id, data),
                  resize: (size) => appsApi.resizeShell(session.apps!, env, session.id, size),
                  close: () => appsApi.closeShell(session.apps!, env, session.id),
                }
              : {
                  follow: (h) => followShell(p.id, session.id, h),
                  keys: (data) => previewsApi.shellKeys(p.id, session.id, data),
                  resize: (size) => previewsApi.resizeShell(p.id, session.id, size),
                  close: () => previewsApi.closeShell(p.id, session.id),
                }
          }
          onEnded={() => {
            setSession(null);
            setState("ended");
          }}
        />
      ) : (
        <>
          {error && <p className="mb-1.5 text-[11.5px] leading-relaxed text-danger">{error}</p>}
          <p className="text-[11.5px] leading-relaxed text-subtle">
            {state === "ended" ? "The shell ended." : "bash (or sh) in the running service, with the preview's variables and its branches' data, never production's. A service that's asleep is started and kept awake while the shell is open; the activity says who opened it."}{" "}
            From a terminal: <code className="font-mono text-soft">{apps ? `roll apps ssh -s ${service} -e ${env}` : `roll preview shell ${p.id} -s ${service}`}</code>.
          </p>
        </>
      )}
      <FilesAndPorts preview={p} service={service} apps={apps} env={env} />
    </>
  );
}

/** Files out of a service (a dump the shell made, a report), as a tar from `…/files`, and the
 * terminal lines for files in and for a port on this machine (`roll preview cp`/`forward`; a roll
 * apps service's are roll apps' own). */
function FilesAndPorts({ preview: p, service, apps, env }: { preview: Preview; service: string; apps: string | null; env: string }) {
  const [path, setPath] = useState("/app/");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const download = async () => {
    setError(null);
    setBusy(true);
    try {
      const blob = await downloadFiles(p.id, service, path.trim());
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = `${service}-${path.trim().replace(/\/+$/, "").split("/").pop() || "root"}.tar`;
      a.click();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="mt-3 border-t border-line pt-3">
      <Label>Files and ports</Label>
      {!apps && (
        <div className="mb-1.5 flex items-center gap-2">
          <input
            value={path}
            onChange={(e) => setPath(e.target.value)}
            aria-label="A path in the service"
            placeholder="/app/report.csv"
            className="h-7 min-w-0 flex-1 rounded-md border border-line-2 bg-canvas px-2 font-mono text-[11.5px] outline-none focus:border-accent/60"
          />
          <button onClick={() => void download()} disabled={busy || !path.trim().startsWith("/")} className="flex h-7 shrink-0 items-center rounded-md border border-line-2 px-2.5 text-[11.5px] text-soft hover:bg-fg/[0.06] hover:text-fg disabled:opacity-50">
            {busy ? "Reading…" : "Download"}
          </button>
        </div>
      )}
      {error && <p className="mb-1.5 text-[11.5px] text-danger">{error}</p>}
      <p className="text-[11.5px] leading-relaxed text-subtle">
        {apps ? (
          <>
            Files: <code className="font-mono text-soft">roll apps cp -s {service} -e {env} ./file :/tmp/</code>. A port here: <code className="font-mono text-soft">roll apps proxy -s {service} -e {env}</code>.
          </>
        ) : (
          <>
            A tar of what's there, read as the shell would. Files in: <code className="font-mono text-soft">roll preview cp {p.id} ./file :/tmp/ -s {service}</code>. Any port it listens on, here (a debugger's): <code className="font-mono text-soft">roll preview forward {p.id} 9229 -s {service}</code>.
          </>
        )}
      </p>
    </div>
  );
}

function Logs({ preview: p }: { preview: Preview }) {
  const [service, setService] = useState(p.services[0]?.name ?? "");
  // Each line, and whether it came on stderr (known while it's followed; a tail read once doesn't say).
  const [lines, setLines] = useState<{ text: string; stderr: boolean }[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [n, setN] = useState(0);
  // A filter over what's shown (text, or `/regex/`), warnings-and-worse only and stderr only: in
  // the browser, on the masked lines, never sent anywhere.
  const [q, setQ] = useState("");
  const [problems, setProblems] = useState(false);
  const [stderrOnly, setStderrOnly] = useState(false);
  // A running service's log follows as it comes (pushed) while the page is in view; any other
  // is read once.
  const running = p.services.some((x) => x.name === service && x.state === "running");
  const visible = useVisible();
  useEffect(() => {
    if (!service || !visible) return;
    let live = true;
    setError(null);
    if (!running) {
      previewsApi.logs(p.id, { service, lines: 300 }).then(
        (l) => live && setLines(l.lines.map((text) => ({ text, stderr: false }))),
        (e) => live && setError(errorText(e)),
      );
      return () => {
        live = false;
      };
    }
    const abort = new AbortController();
    let got: { text: string; stderr: boolean }[] = [];
    setLines(null);
    followLogs(
      p.id,
      service,
      300,
      (text, stderr) => {
        got = [...got.slice(-(LOG_KEEP - 1)), { text, stderr }];
        if (live) setLines(got);
      },
      abort.signal,
    ).then(
      () => live && setLines(got),
      (e) => live && !abort.signal.aborted && setError(errorText(e)),
    );
    return () => {
      live = false;
      abort.abort();
    };
  }, [p.id, service, running, visible, n]);
  const filter = logFilter(q);
  const shown = (lines ?? []).map(({ text, stderr }) => ({ line: text, stderr, level: logLevel(text) })).filter((l) => (filter ? filter(l.line) : true) && (!problems || isProblem(l.level)) && (!stderrOnly || l.stderr));
  if (!p.services.length) return <p className="text-[11.5px] text-subtle">No services, so no logs.</p>;
  return (
    <>
      <div className="mb-2 flex items-center gap-2">
        <select
          aria-label="Service"
          value={service}
          onChange={(e) => setService(e.target.value)}
          className="h-7 min-w-0 flex-1 rounded-md border border-line-2 bg-canvas px-2 font-mono text-[11.5px] outline-none focus:border-accent/60"
        >
          {p.services.map((s) => (
            <option key={s.name} value={s.name}>
              {s.name}
            </option>
          ))}
        </select>
        <button onClick={() => setN((x) => x + 1)} aria-label="Read the logs again" className="grid size-7 place-items-center rounded-md text-muted hover:bg-fg/[0.06] hover:text-fg">
          <RefreshCw className="size-3.5" />
        </button>
      </div>
      <div className="mb-2 flex items-center gap-2">
        <input
          value={q}
          onChange={(e) => setQ(e.target.value)}
          placeholder="Filter (text or /regex/)"
          aria-label="Filter the log"
          className={`h-7 min-w-0 flex-1 rounded-md border bg-canvas px-2 font-mono text-[11.5px] outline-none focus:border-accent/60 ${filter ? "border-line-2" : "border-danger/60"}`}
        />
        <label className="flex shrink-0 items-center gap-1.5 text-[11.5px] text-soft">
          <input type="checkbox" checked={problems} onChange={(e) => setProblems(e.target.checked)} className="accent-[var(--color-accent)]" />
          Problems only
        </label>
        {running && (
          <label className="flex shrink-0 items-center gap-1.5 text-[11.5px] text-soft">
            <input type="checkbox" checked={stderrOnly} onChange={(e) => setStderrOnly(e.target.checked)} className="accent-[var(--color-accent)]" />
            stderr
          </label>
        )}
      </div>
      {error ? (
        <p className="text-[11.5px] text-danger">{error}</p>
      ) : !lines ? (
        <div className="text-[11.5px] text-subtle"><Connecting shape="lines" rows={2} label="Loading…" /></div>
      ) : (
        <>
          {(q.trim() || problems || stderrOnly) && lines.length > 0 && (
            <p className="mb-1.5 font-mono text-[10.5px] text-subtle">
              {filter ? `${shown.length} of ${lines.length} lines` : "That regex doesn't read: fix it to filter."}
            </p>
          )}
          <pre className="max-h-[60vh] overflow-auto rounded-lg border border-line-2 bg-canvas p-2.5 font-mono text-[10.5px] leading-relaxed whitespace-pre-wrap text-soft [scrollbar-width:thin]">
            {!lines.length
              ? "No output yet."
              : !shown.length
                ? "No lines match."
                : shown.map(({ line, level, stderr }, i) => (
                    <span key={i} title={stderr ? "stderr" : undefined} className={level === "error" || level === "fatal" ? "text-danger" : level === "warn" || stderr ? "text-fg" : undefined}>
                      {line}
                      {"\n"}
                    </span>
                  ))}
          </pre>
        </>
      )}
    </>
  );
}

/** Items in a wrapping row, each separator after its item: a line that wraps ends with "·",
 * never starts with one. Falsy items are left out. */
function Dotted({ items, className }: { items: ReactNode[]; className?: string }) {
  const shown = items.filter((x) => x !== false && x !== null && x !== undefined && x !== "");
  return (
    <div className={`flex flex-wrap gap-x-1 ${className ?? ""}`}>
      {shown.map((x, i) => (
        <span key={i} className="whitespace-nowrap">
          {x}
          {i < shown.length - 1 ? " ·" : ""}
        </span>
      ))}
    </div>
  );
}

/** How its head came up: "Up in 9.4 s: data 4.1 s · setup 1.2 s · deploy 3.0 s · checks 0.4 s",
 * or the steps so far while it's on its way. */
function TimelineLine({ p }: { p: Preview }) {
  const t = p.timeline;
  if (!t || t.steps.length === 0) return null;
  const ready = t.steps.find((x) => x.step === "ready");
  const shown = t.steps.filter((x) => x.step !== "ready");
  const items = shown.map((x, i) => `${x.step} ${duration(x.at - (i === 0 ? t.started_at : shown[i - 1].at))}`);
  return (
    <div className="mb-3 flex flex-wrap items-baseline gap-x-1.5 text-[11.5px] text-muted" title={`How ${t.head.replace(/^cs_/, "").slice(0, 10)} came up, step by step`}>
      <span>{ready ? `Up in ${duration(ready.at - t.started_at)}:` : "So far:"}</span>
      <Dotted className="font-mono text-[11px] text-subtle tabular-nums" items={items} />
    </div>
  );
}

/** A note's Reply or Resolve from the preview's page in a small window of its own (Vercel's
 * comment threads answer in place): the preview read, the note's thread alone, and the window
 * closed once it's resolved. */
export function ThreadPopup({ preview, review, close = () => window.close() }: { preview?: string; review: string; close?: () => void }) {
  const [p, setP] = useState<Preview | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    if (!preview) return;
    let live = true;
    previewsApi
      .get(preview)
      .then((x) => live && setP(x))
      .catch((e: unknown) => live && setError(errorText(e)));
    return () => {
      live = false;
    };
  }, [preview]);
  return (
    <div className="mx-auto w-full max-w-md space-y-3 px-4 py-5">
      <div className="flex items-center gap-2 text-[13px] font-semibold tracking-[-0.04em]">
        <HorizonMark size={16} interactive={false} />
        <span className="truncate">{p ? `Note on ${p.title || p.slug}` : "Note"}</span>
      </div>
      {!preview ? (
        <p className="text-[12.5px] text-muted">This link doesn't name a preview.</p>
      ) : error ? (
        <p className="text-[12.5px] text-danger">{error}</p>
      ) : !p ? (
        <p className="shimmer text-[12.5px] text-muted">Opening the preview…</p>
      ) : (
        <NoteThread previewId={p.id} change={p.change} review={review} where={p} onDone={() => setTimeout(close, 900)} />
      )}
    </div>
  );
}

/** Main's code on a copy of this head's migrated data: the pages that broke there, or that none did. */
function MainOnChangeLine({ m }: { m: NonNullable<Preview["main_on_change"]> }) {
  const said = (s: number) => (s === 0 ? "no answer" : String(s));
  const broke = m.pages.filter((x) => (x.main_status > 0 && x.main_status < 500) && (x.status === 0 || x.status >= 500));
  const title = "Main's live build, taking no traffic, on a copy of this pull request's branches as its release left them: while the pull request deploys, the version before it serves on this schema";
  if (m.error) return <span className="min-w-0 break-words text-[11px] text-subtle" title={title}>main's code on this data: {m.error}</span>;
  if (broke.length === 0) return <span className="text-[11px] text-subtle" title={title}>main's code still answers on this data ({m.pages.length} {m.pages.length === 1 ? "page" : "pages"})</span>;
  return (
    <span className="min-w-0 break-words font-mono text-[11px] text-danger tabular-nums" title={title}>
      main's code breaks on this data: {broke.slice(0, 3).map((x) => `${x.path} ${said(x.status)} (main ${said(x.main_status)})`).join(" · ")}
    </span>
  );
}

/** The page a preview page's Review opened roll for: how much it differs from main's and who
 * accepted it at this push, with its own Accept (the page only links here: accepting is a signed-in
 * person's, in roll). */
function PageFromReview({ p, page, busy, gone, run }: { p: Preview; page: string; busy: string | null; gone: boolean; run: (key: string, fn: () => Promise<Preview>) => Promise<boolean> }) {
  const review = p.visual_review;
  const pg = review?.pages.find((x) => x.path === page);
  const label = page === "" ? "Its first page" : pageLabel(page);
  return (
    <div className="mb-3 flex items-center gap-2 rounded-lg border border-line-2 px-2.5 py-2 text-[11.5px]" aria-label="The page you came from">
      <span className="min-w-0 flex-1 text-muted">
        <span className="font-mono text-[11px] text-fg">{label}</span>{" "}
        {!review || !pg
          ? `has nothing to review against ${review?.branch ?? "main"} at this push.`
          : pg.by
            ? `was accepted by ${pg.by} at this push.`
            : `differs from ${review.branch} by ${Math.max(pg.percent, 0.1).toFixed(1)}%${pg.refused ? `; refused by ${pg.refused.by}` : ""}.`}
      </span>
      {review && pg && !pg.by && (
        <button
          type="button"
          disabled={busy !== null || gone}
          onClick={() => run(`accept:${pg.path}`, () => previewsApi.acceptVisual(p.id, review.head, pg.path))}
          className="h-6 shrink-0 rounded-md border border-line-2 px-2 text-[11.5px] text-fg hover:bg-fg/[0.05] disabled:opacity-40"
        >
          {busy === `accept:${pg.path}` ? "Accepting…" : "Accept this page"}
        </button>
      )}
    </div>
  );
}
