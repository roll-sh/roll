/**
 * The transcript, as T3 Code's message timeline (`components/chat/MessagesTimeline.tsx`,
 * `TimelineWorkGroupRows.tsx`, `WorkLog.tsx`, `ProposedPlanCard.tsx`, `ChangedFilesCard.tsx`; MIT):
 * the user's turn in a bubble on the right, the agent's words bare on the left, and everything it
 * did between them in a calm work log: steps grouped into one sentence ("Ran 3 commands and read
 * 2 files"), a live group showing its latest step, a finished run folded into "Worked for 2m 13s"
 * above its answer. Plans are cards, task lists tick, subagents nest, requests are answered in
 * place (`request-card.tsx`). The grouping is `lib/agents-worklog.ts`.
 */

import { useReducedMotion } from "@roll/brand";
import { saidFrom } from "@/lib/here";
import { copyOrSay } from "@/lib/notice";
import {
  ArrowRight,
  ChartNoAxesColumn,
  Check,
  ChevronRight,
  CircleAlert,
  CircleCheck,
  CircleDashed,
  Copy,
  CornerDownRight,
  FileDiff as DiffIcon,
  ListChecks,
  ListTodo,
  Minimize2,
  Pencil,
  RotateCcw,
  Split,
  X,
} from "lucide-react";
import { Fragment, useCallback, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { useEscapeLayer } from "./escape-layers";
import type { Checkpoint, DiffStat, FileChange, Node, ProviderInfo, Request, RequestResponse, Run } from "@/lib/agents-api";
import { formatContextTokens } from "@/lib/agents-context";
import { placedFiles, promptWithNames } from "@/lib/agents-compose";
import type { NodeTree } from "@/lib/agents-store";
import { delegatedTasks, ended, foldLabel, foldTurn, splitAtSteers, timelineItems, type TimelineItem } from "@/lib/agents-worklog";
import { Markdown } from "../code/markdown";
import { Collapse } from "./animated-height";
import { useHeightGlide } from "./glide";
import { PicturePreviews, PromptWithFiles } from "./attachments";
import { PlanCard } from "./plan";
import { ProviderLogo } from "./provider-logo";
import { RequestCard, toFileDiff } from "./request-card";
import { SubagentGroup, SubagentRow } from "./subagents";
import { StepRow, WorkGroup } from "./work-log";
import { DeliveredText, elapsed, runStatusLabel, Stat, usageLine } from "./shared";
import { cn, Popover, PopoverPopup, PopoverTrigger } from "./ui";
import { Tip } from "./ui/tooltip";
import { useAgents } from "./use-agents";
import { LocalTime } from "./local-time";

export interface TranscriptActions {
  /** Answer a request (unset when read-only: requests show what they asked). */
  respond?: (request: string, r: RequestResponse) => Promise<unknown>;
  /** Show this run's diff (or the whole thread's with `null`); unset when there's none to fetch. */
  showDiff?: (run: string | null) => void;
  rollback?: (checkpoint: Checkpoint) => Promise<unknown>;
  fork?: (run: Run) => Promise<unknown>;
  /**
   * T3's "Edit from here": roll the files and the conversation back to before this message and
   * put it back in the composer (unset: not offered, e.g. read-only, running, no checkpoint).
   */
  editFrom?: (run: Run) => Promise<unknown>;
  openThread: (thread: string) => void;
  /** Open a provider subagent's own transcript (unset: its work opens inline under its row). */
  openSubagent?: (node: string) => void;
  /** The composer below carries a ready plan's Implement and Refine (the transcript just says so). */
  hostsPlan?: boolean;
  /** Write a plan into the thread's workspace (T3's "Save to workspace"); answers the path written. */
  savePlan?: (path: string, text: string) => Promise<string>;
}

interface Ctx {
  requests: ReadonlyMap<string, Request>;
  actions: TranscriptActions;
  now: number;
  /** The run is a compaction the daemon started (`run.idle_compaction`). */
  idle?: boolean;
}

const nearEnd = (el: HTMLElement) => el.scrollHeight - el.scrollTop - el.clientHeight < 24;

/** Follow incoming work and a growing composer until the reader scrolls away. */
export function useTranscriptScroll(thread: string, sub?: string | null) {
  const scroller = useRef<HTMLDivElement>(null);
  const [atEnd, setAtEnd] = useState(true);
  // The viewport height we last followed at, or null while the reader is looking back.
  const followedHeight = useRef<number | null>(0);
  const reduced = useReducedMotion();
  useLayoutEffect(() => {
    followedHeight.current = 0;
    setAtEnd(true);
  }, [thread, sub]);
  const follow = useCallback(() => {
    const el = scroller.current;
    if (!el) return;
    if (followedHeight.current === null) {
      // Enlarging the panel can bring the end back into view without a scroll event.
      if (!nearEnd(el)) return;
      setAtEnd(true);
    }
    followedHeight.current = el.clientHeight;
    el.scrollTop = el.scrollHeight;
  }, []);
  useLayoutEffect(follow);
  // The composer can grow without a new turn (a wrapped line, a pasted picture or a queue).
  // Disable browser scroll anchoring here so a resize can't look like scrolling away from the end.
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(follow);
    observer.observe(el);
    return () => observer.disconnect();
  }, [follow]);
  const onScroll = () => {
    const el = scroller.current!;
    // Pasting files can resize the draft and fire scroll before ResizeObserver
    // has followed the new bottom. That scroll wasn't the reader moving away.
    if (followedHeight.current !== null && followedHeight.current !== el.clientHeight) return;
    const end = nearEnd(el);
    followedHeight.current = end ? el.clientHeight : null;
    setAtEnd(end);
  };
  const scrollToEnd = () => {
    const el = scroller.current;
    if (el) el.scrollTo({ top: el.scrollHeight, behavior: reduced ? "instant" : "smooth" });
  };
  return { scroller, onScroll, atEnd, scrollToEnd };
}

/** One run: what the user sent, then the agent's work, then how it ended. */
export function RunView({
  run,
  providers,
  tree,
  requests,
  checkpoint,
  now,
  actions,
  busyThread,
  last = false,
}: {
  run: Run;
  providers?: readonly ProviderInfo[];
  tree: NodeTree[];
  requests: ReadonlyMap<string, Request>;
  checkpoint: Checkpoint | undefined;
  now: number;
  actions: TranscriptActions;
  busyThread: boolean;
  /** The newest run: its actions show without hovering, as T3 does for a turn's final message. */
  last?: boolean;
}) {
  const live = !ended(run);
  const items = timelineItems(tree);
  const turn = foldTurn(items, run);
  const steered = splitAtSteers(turn.rest, run);
  const ctx: Ctx = { requests, actions, now, idle: run.idle_compaction };
  const changes = runChanges(run, changedFiles(tree));
  return (
    <section className={cn("group/run flex flex-col gap-2.5", run.status === "rolled_back" && "opacity-50")} aria-label={`Run ${run.ordinal}`}>
      {/* Nobody typed an idle compaction or a delegated task's result: their rows say what happened (T3). */}
      {run.delivers?.length ? <Delivered run={run} actions={actions} /> : !run.idle_compaction && <UserMessage run={run} steers={steered.before} editFrom={run.status !== "rolled_back" ? actions.editFrom : undefined} />}
      <RunHeader run={run} providers={providers} work={turn.fold} ctx={ctx} />
      {steered.parts.map((part, i) => (
        <Fragment key={i}>
          <Items items={part.items} ctx={ctx} live={live && i === steered.parts.length - 1} />
          {part.steers.length > 0 && (
            <div className="flex flex-col items-end gap-1">
              <Steers steers={part.steers} />
            </div>
          )}
        </Fragment>
      ))}
      {!live && (
        <>
          {changes && run.status !== "rolled_back" && <ChangedFiles {...changes} onOpen={actions.showDiff && (() => actions.showDiff!(run.id))} />}
          <RunMeta run={run} tree={tree} checkpoint={checkpoint} actions={actions} busyThread={busyThread} last={last} />
        </>
      )}
      {run.error && <p className="rounded-xl border border-danger/40 bg-danger/10 px-3 py-2 text-[12.5px] text-danger">{run.error}</p>}
    </section>
  );
}

/** The run keeps its model even when the next prompt switches providers. */
function RunHeader({ run, providers, work, ctx }: { run: Run; providers?: readonly ProviderInfo[]; work: TimelineItem[] | null; ctx: Ctx }) {
  const [open, setOpen] = useState(false);
  const provider = providers?.find((p) => p.id === run.provider);
  const model = provider?.models.find((m) => m.id === run.model);
  const name = provider?.name ?? run.provider.replace(/^acp:/, "");
  const live = !ended(run);
  const waiting = run.status === "waiting";
  const start = live ? since(run, ctx.requests) : null;
  // A stopped run's disclosure already says who stopped it and when.
  const showStatus = !live && run.status !== "completed" && !(work && (run.status === "interrupted" || run.status === "cancelled"));
  if (run.idle_compaction && !work && !showStatus) return null;
  return (
    <div>
      <div className="flex min-h-6 flex-wrap items-center gap-x-2 gap-y-0.5 px-1 text-[12px] text-muted tabular-nums">
        {!run.idle_compaction && (
          <span className="flex min-w-0 max-w-full items-center gap-2 text-[13px] font-medium tracking-[-0.01em] text-fg" title={model?.name ?? run.model ?? name}>
            <ProviderLogo provider={{ id: run.provider, name }} />
            <span className="truncate">{model?.short_name ?? model?.name ?? run.model ?? name}</span>
          </span>
        )}
        {live && (
          <span className="ml-1 inline-flex shrink-0 items-center gap-1.5">
            <span className={cn("size-1.5 rounded-full bg-accent", !waiting && "pulse-dot")} aria-hidden />
            <span className={waiting ? "" : "shimmer"}>{waiting ? "Waiting for you" : "Working"}</span>
            {start != null && ctx.now - start >= 1000 && <span className="text-subtle">{elapsed(ctx.now - start)}</span>}
          </span>
        )}
        {work && (
          <button
            onClick={() => setOpen((o) => !o)}
            aria-expanded={open}
            className="inline-flex min-h-6 shrink-0 items-center gap-0.5 rounded-md px-1.5 transition-colors hover:bg-fg/[0.05] hover:text-fg"
          >
            {foldLabel(run)}
            <ChevronRight className={cn("size-3.5 text-subtle transition-transform duration-200 motion-reduce:transition-none", open && "rotate-90")} />
          </button>
        )}
        {showStatus && <span className={cn("shrink-0", run.status === "failed" && "text-danger")}>{runStatusLabel[run.status]}</span>}
      </div>
      {work && (
        <Collapse open={open}>
          <div className="mt-2 ml-3 flex flex-col gap-2 border-l border-line-2 pl-2">
            {/* A short log fits in the space of a few lines. Skip the second disclosure. */}
            {work.length === 1 && work[0].kind === "work" && work[0].entries.length <= 6 ? (
              <div>{work[0].entries.map((t) => <StepRow key={t.node.id} node={t.node} />)}</div>
            ) : (
              <Items items={work} ctx={ctx} live={false} />
            )}
          </div>
        </Collapse>
      )}
    </div>
  );
}

/**
 * Since when the live line counts: a waiting run from its newest pending request (it counted from
 * the run's start, so a request asked again after a steer said minutes at once), else its start.
 */
function since(run: Run, requests: ReadonlyMap<string, Request>): number | null {
  if (run.status === "waiting") {
    let at = 0;
    for (const r of requests.values()) if (r.run === run.id && r.status === "pending") at = Math.max(at, r.created_at);
    if (at) return at;
  }
  return run.started_at ?? null;
}

/** The turn's actions stay together. The time opens that turn's usage, separate from the thread total. */
function RunMeta({ run, tree, checkpoint, actions, busyThread, last }: { run: Run; tree: NodeTree[]; checkpoint: Checkpoint | undefined; actions: TranscriptActions; busyThread: boolean; last: boolean }) {
  const [confirmRollback, setConfirmRollback] = useState(false);
  useEscapeLayer(confirmRollback, () => setConfirmRollback(false));
  const answer = tree.findLast((t) => t.node.body.type === "message")?.node.body;
  if (confirmRollback && actions.rollback && checkpoint && !busyThread && run.status !== "rolled_back") {
    return (
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1 px-1 text-[12px] text-muted">
        <span>Restore files and drop later runs?</span>
        <button
          onClick={() => {
            setConfirmRollback(false);
            void actions.rollback!(checkpoint);
          }}
          className="h-7 rounded-md px-2 font-medium text-danger hover:bg-danger/10"
        >
          Roll back
        </button>
        <button onClick={() => setConfirmRollback(false)} className="grid size-7 place-items-center rounded-md hover:bg-fg/[0.06] hover:text-fg" aria-label="Keep">
          <X className="size-3.5" />
        </button>
      </div>
    );
  }
  return (
    <div
      className={cn(
        "-mt-1 -ml-0.5 flex items-center gap-0.5 text-subtle transition-opacity duration-150 motion-reduce:transition-none",
        !last && "opacity-0 group-hover/run:opacity-100 focus-within:opacity-100 has-[[data-popup-open]]:opacity-100 [@media(hover:none)]:opacity-100",
      )}
    >
      {answer?.type === "message" && answer.text && <CopyButton text={answer.text} />}
      {actions.fork && run.status !== "rolled_back" && (
        <MetaButton onClick={() => void actions.fork!(run)} label="Fork from here">
          <Split className="size-3.5" />
        </MetaButton>
      )}
      {actions.rollback && checkpoint && run.status !== "rolled_back" && !busyThread && (
        <MetaButton onClick={() => setConfirmRollback(true)} label="Roll back to here">
          <RotateCcw className="size-3.5" />
        </MetaButton>
      )}
      <RunDetails run={run} />
    </div>
  );
}

function RunDetails({ run }: { run: Run }) {
  const usage = usageLine(run.usage);
  const { input_tokens, output_tokens, cached_tokens } = run.usage;
  const duration = run.started_at != null && run.completed_at != null ? elapsed(run.completed_at - run.started_at) : null;
  return (
    <Popover>
      <PopoverTrigger
        aria-label={`Run ${run.ordinal} details`}
        openOnHover
        delay={350}
        className="inline-flex h-7 items-center gap-1.5 rounded-md px-1.5 text-[11.5px] tabular-nums transition-colors hover:bg-fg/[0.06] hover:text-fg data-popup-open:bg-fg/[0.06] data-popup-open:text-fg"
      >
        <ChartNoAxesColumn className="size-3.5" />
        {run.completed_at != null && <time><LocalTime at={run.completed_at} format={clock} /></time>}
      </PopoverTrigger>
      <PopoverPopup side="top" align="start" sideOffset={6} aria-label="Run details" className="agent-picker w-60 flex-col gap-2.5 overflow-y-auto p-3 text-[12px]">
        <div className="flex items-center justify-between gap-3">
          <span className="font-medium">Run {run.ordinal}</span>
          <span className="text-muted">{runStatusLabel[run.status]}{duration && ` · ${duration}`}</span>
        </div>
        {run.model && <span className="wrap-anywhere font-mono text-[11.5px] text-muted">{run.model}</span>}
        {usage && (
          <dl className="grid grid-cols-[1fr_auto] gap-y-1 border-t border-line pt-2 text-muted [&_dd]:text-right [&_dd]:font-mono [&_dd]:text-fg">
            <dt>Input</dt><dd>{input_tokens.toLocaleString()}</dd>
            <dt>Output</dt><dd>{output_tokens.toLocaleString()}</dd>
            {cached_tokens > 0 && <><dt>Cached</dt><dd>{cached_tokens.toLocaleString()}</dd></>}
            <dt>Total</dt><dd>{usage}</dd>
          </dl>
        )}
      </PopoverPopup>
    </Popover>
  );
}

function MetaButton({ onClick, label, children }: { onClick: () => void; label: string; children: ReactNode }) {
  return (
    <Tip label={label}>
      <button type="button" onClick={onClick} aria-label={label} className="inline-grid size-7 place-items-center rounded-md transition-colors hover:bg-fg/[0.06] hover:text-fg pointer-coarse:size-8">
        {children}
      </button>
    </Tip>
  );
}

/** T3's copy button: the icon turns into a check for a moment. */
function CopyButton({ text, label = "Copy" }: { text: string; label?: string }) {
  const [done, setDone] = useState(false);
  return (
    <MetaButton
      onClick={() => {
        void copyOrSay(text).then((ok) => {
          if (!ok) return;
          setDone(true);
          setTimeout(() => setDone(false), 1200);
        });
      }}
      label={label}
    >
      {done ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
    </MetaButton>
  );
}

const clock = (at: number) => new Date(at).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });

/** Steers, as the person's messages they are, marked so. */
function Steers({ steers }: { steers: readonly string[] }) {
  return (
    <>
      {steers.map((s, i) => (
        <div key={i} className="max-w-[85%] rounded-2xl rounded-tr-md bg-message px-3.5 py-2 text-[13.5px] wrap-anywhere whitespace-pre-wrap">
          <span className="mr-1.5 font-mono text-[10px] tracking-wide text-accent uppercase">steer</span>
          {/* Steers store only their text. An empty one was sent with files alone. */}
          {s.trim() ? s : "Attachment sent"}
        </div>
      ))}
    </>
  );
}

/** Fit the actions beside short prompts. On touch they stay visible. */
function UserMessage({ run, steers, editFrom }: { run: Run; steers: readonly string[]; editFrom?: (run: Run) => Promise<unknown> }) {
  const [open, setOpen] = useState(false);
  const [confirming, setConfirming] = useState(false);
  useEscapeLayer(confirming, () => setConfirming(false));
  const { text: prompt, from } = saidFrom(run.prompt);
  const long = prompt.length > 600 || prompt.split("\n").length > 8;
  const files = placedFiles(prompt, run.attachments);
  // Show full message / Show less: the text's height eases between the two.
  const text = useRef<HTMLParagraphElement>(null);
  useHeightGlide(text, String(open));
  return (
    <div className="group/user mb-3 flex flex-row-reverse flex-wrap items-center gap-x-2 gap-y-1">
      <div className="max-w-[85%] rounded-[17px] rounded-br-md bg-message px-4 py-2.5 text-fg">
        <PicturePreviews files={files} className="mb-2 flex-wrap justify-end" />
        <p
          ref={text}
          className={`text-[14px] leading-[1.55] wrap-anywhere whitespace-pre-wrap ${long ? "overflow-hidden" : ""} ${long && !open ? "max-h-44 [mask-image:linear-gradient(to_bottom,black_70%,transparent)]" : ""}`}
        >
          <PromptWithFiles text={prompt} files={files} />
        </p>
        {long && (
          <button onClick={() => setOpen((o) => !o)} className="mt-1 text-[12px] text-muted hover:text-fg">
            {open ? "Show less" : "Show full message"}
          </button>
        )}
      </div>
      <div
        className={cn(
          "flex items-center gap-0.5 text-[11.5px] text-subtle transition-opacity duration-150 motion-reduce:transition-none",
          confirming ? "w-full flex-wrap justify-end gap-y-1" : "opacity-0 group-hover/user:opacity-100 focus-within:opacity-100 [@media(hover:none)]:opacity-100",
        )}
      >
        {confirming ? (
          <>
            <span className="text-muted">Go back to before this message? Later runs and their file changes are undone.</span>
            <button
              type="button"
              onClick={() => {
                setConfirming(false);
                void editFrom?.(run);
              }}
              className="rounded-md px-1.5 py-0.5 font-medium text-fg hover:bg-fg/[0.06]"
            >
              Go back and edit
            </button>
            <button type="button" onClick={() => setConfirming(false)} className="rounded-md px-1.5 py-0.5 hover:bg-fg/[0.06] hover:text-fg">
              Keep
            </button>
          </>
        ) : (
          <>
            <time className="mr-1 tabular-nums">
              <LocalTime at={run.requested_at} format={clock} />
            </time>
            {from?.what && (
              <span className="mr-1 max-w-64 truncate" title={`It was told: ${from.name}, ${from.what}`}>
                Knows {from.name}
              </span>
            )}
            {prompt && <CopyButton text={promptWithNames(prompt, run.attachments)} label="Copy the message" />}
            {editFrom && (
              <MetaButton onClick={() => setConfirming(true)} label="Edit from here">
                <Pencil className="size-3.5" />
              </MetaButton>
            )}
          </>
        )}
      </div>
      {steers.length > 0 && (
        <div className="flex w-full flex-col items-end gap-1">
          <Steers steers={steers} />
        </div>
      )}
    </div>
  );
}

/**
 * A run the daemon started with delegated tasks' results (`run.delivers`): T3's "Delegated task
 * finished" notification, not a message from the user. Each task's title and how it ended, from
 * the wake the agent was given (`delegatedTasks`); the whole of it on demand.
 */
function Delivered({ run, actions }: { run: Run; actions: TranscriptActions }) {
  const { client } = useAgents();
  const [open, setOpen] = useState(false);
  const tasks = delegatedTasks(run);
  const failed = tasks.filter((t) => t.status !== "completed").length;
  // Each task's subagent, one click away (its thread, or the provider's subagent).
  const nodes = client.data.nodes.get(run.thread);
  const links = tasks.flatMap((t) => {
    const n = nodes?.get(t.id)?.value;
    const go = n && openSubagent(n, actions);
    return go ? [{ ...t, go }] : [];
  });
  return (
    <div className="pb-1">
      <button
        onClick={() => setOpen((o) => !o)}
        aria-expanded={open}
        className="flex max-w-full items-center gap-2 rounded-md px-1 text-left text-[13px] text-muted transition-colors hover:text-fg"
      >
        <CornerDownRight className={`size-3.5 shrink-0 ${failed ? "text-danger" : "text-accent"}`} strokeWidth={1.5} aria-hidden />
        <span className="truncate">
          <DeliveredText run={run} />
        </span>
        <ChevronRight className={`size-3.5 shrink-0 transition-transform duration-200 motion-reduce:transition-none ${open ? "rotate-90" : ""}`} />
      </button>
      {links.length > 0 && (
        <p className="mt-0.5 ml-6 flex flex-wrap gap-x-3 text-[12px]">
          {links.map((t) => (
            <button key={t.id} type="button" onClick={t.go} className="text-accent hover:underline">
              Open {t.title}
            </button>
          ))}
        </p>
      )}
      <Collapse open={open}>
        <p className="mt-2 ml-6 border-l border-line pl-3 text-[13px] leading-relaxed whitespace-pre-wrap text-muted">{run.prompt}</p>
      </Collapse>
    </div>
  );
}

/** Consecutive subagent nodes go under one "N subagents" row (T3); everything else as it is. */
type Row = { kind: "item"; item: TimelineItem } | { kind: "subagents"; ts: NodeTree[] };

export function groupSubagents(items: readonly TimelineItem[]): Row[] {
  const rows: Row[] = [];
  for (const item of items) {
    const sub = item.kind === "node" && item.t.node.body.type === "subagent";
    const last = rows.at(-1);
    if (sub && last?.kind === "subagents") last.ts.push(item.t);
    else if (sub && last?.kind === "item" && last.item.kind === "node" && last.item.t.node.body.type === "subagent") rows[rows.length - 1] = { kind: "subagents", ts: [last.item.t, item.t] };
    else rows.push({ kind: "item", item });
  }
  return rows;
}

function Items({ items, ctx, live }: { items: TimelineItem[]; ctx: Ctx; live: boolean }) {
  return (
    <>
      {groupSubagents(items).map((row) =>
        row.kind === "subagents" ? (
          <SubagentGroup key={row.ts[0].node.id} nodes={row.ts.map((t) => t.node)} now={ctx.now} open={(n) => openSubagent(n, ctx.actions)} />
        ) : row.item.kind === "work" ? (
          <WorkGroup key={row.item.id} entries={row.item.entries} />
        ) : (
          <NodeView key={row.item.t.node.id} t={row.item.t} requests={ctx.requests} actions={ctx.actions} live={live} now={ctx.now} idle={ctx.idle} />
        ),
      )}
    </>
  );
}

/** A delegated thread opens as itself; a provider's subagent in the subagent view (when there is one). */
function openSubagent(n: Node, actions: TranscriptActions): (() => void) | undefined {
  if (n.body.type !== "subagent") return undefined;
  const child = n.body.child;
  if (child) return () => actions.openThread(child);
  return actions.openSubagent && (() => actions.openSubagent!(n.id));
}

/** Every file the run's steps changed, the last change of each. */
function changedFiles(tree: readonly NodeTree[]): FileChange[] {
  const by = new Map<string, FileChange>();
  const walk = (ts: readonly NodeTree[]) => {
    for (const t of ts) {
      if (t.node.body.type === "tool") for (const f of t.node.body.files) by.set(f.path, f);
      walk(t.children);
    }
  };
  walk(tree);
  return [...by.values()];
}

/**
 * What a finished run changed (T3's changed-files card reads the turn's checkpoint diff): the
 * daemon's per-file stat of the run's checkpoint when it took one, so the card agrees with Open
 * diff and lists files a command changed too; else (no git, an older daemon) what the steps' tools
 * said they edited. `null`: nothing changed.
 */
export function runChanges(run: Run, toolFiles: readonly FileChange[]): { total: DiffStat; rows: ChangedRow[] } | null {
  if (run.stat) {
    if (run.stat.files === 0) return null;
    // An older daemon's run has no per-file stat: the tools' paths, without numbers that could disagree with the total.
    const rows = run.files?.length ? run.files.map(({ path, additions, deletions }) => ({ path, additions, deletions })) : toolRows(toolFiles).map((f) => ({ ...f, counted: false }));
    return { total: run.stat, rows };
  }
  const rows = toolRows(toolFiles);
  if (rows.length === 0) return null;
  return { total: rows.reduce((s, f) => ({ files: s.files + 1, additions: s.additions + f.additions, deletions: s.deletions + f.deletions }), { files: 0, additions: 0, deletions: 0 }), rows };
}

/** A run's changed file as its card lists it. */
export interface ChangedRow {
  path: string;
  additions: number;
  deletions: number;
  /** `false`: its numbers aren't known (left out). */
  counted?: boolean;
}

function toolRows(files: readonly FileChange[]): ChangedRow[] {
  return files.map(toFileDiff).map(({ path, additions, deletions }) => ({ path, additions, deletions }));
}

/** Under a finished run's answer (T3's changed-files card): what changed, and the way to the diff. */
function ChangedFiles({ total, rows, onOpen }: { total: DiffStat; rows: ChangedRow[]; onOpen?: () => void }) {
  if (total.files === 1 && rows.length === 1) {
    return (
      <div aria-label="Changed files" className="px-1 pt-1">
        <button
          onClick={onOpen}
          disabled={!onOpen}
          title={rows[0].path}
          className="flex min-h-8 max-w-full items-center gap-2 rounded-lg border border-line bg-fg/[0.035] px-2.5 text-muted transition-colors enabled:hover:bg-fg/[0.07] enabled:hover:text-fg"
        >
          <DiffIcon className="size-4 shrink-0" />
          <span className="min-w-0 truncate text-left text-[12.5px] text-soft [direction:rtl]"><bdi>{rows[0].path.split("/").pop()}</bdi></span>
          <Stat stat={total} className="ml-1 shrink-0 text-[11.5px]" />
          {onOpen && <><span className="sr-only">Open diff</span><ChevronRight className="size-3.5 shrink-0" /></>}
        </button>
      </div>
    );
  }
  const more = Math.max(total.files, rows.length) - Math.min(rows.length, 8);
  return (
    <div className="rounded-xl border border-line bg-raised" aria-label="Changed files">
      <div className="flex items-center gap-2 px-3 pt-2 pb-1.5 text-[12.5px]">
        <span className="font-medium">
          {total.files} changed file{total.files === 1 ? "" : "s"}
        </span>
        <Stat stat={total} className="text-[11.5px]" />
        {onOpen && (
          <button onClick={onOpen} className="ml-auto inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-[12px] text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg">
            <DiffIcon className="size-3.5" /> Open diff
          </button>
        )}
      </div>
      <ul className="px-1.5 pb-1.5">
        {rows.slice(0, 8).map((f) => (
          <li key={f.path}>
            <button
              onClick={onOpen}
              disabled={!onOpen}
              className="grid h-7 w-full grid-cols-[minmax(0,1fr)_auto] items-center gap-3 rounded-md px-1.5 text-left font-mono text-[12px] text-muted transition-colors enabled:hover:bg-fg/[0.05] enabled:hover:text-fg"
            >
              <span className="truncate">{f.path}</span>
              {f.counted !== false && <Stat stat={{ files: 1, additions: f.additions, deletions: f.deletions }} className="text-[11px]" />}
            </button>
          </li>
        ))}
        {more > 0 && <li className="px-1.5 py-1 text-[11.5px] text-subtle">and {more} more</li>}
      </ul>
    </div>
  );
}

export function NodeView({
  t,
  requests,
  actions,
  live,
  now,
  idle,
}: {
  t: NodeTree;
  requests: ReadonlyMap<string, Request>;
  actions: TranscriptActions;
  live: boolean;
  now: number;
  /** In an idle compaction's run. */
  idle?: boolean;
}) {
  const n = t.node;
  const b = n.body;
  const running = n.status === "running";
  switch (b.type) {
    case "message":
      return (
        <div className="min-w-0 px-1">
          {b.text ? <Markdown source={b.text} className="agent-reply" /> : null}
          {running && <span className="caret inline-block" aria-hidden />}
        </div>
      );
    case "reasoning":
    case "tool":
      return <StepRow node={n} />;
    case "plan":
      return <PlanCard text={b.text} running={running} onSave={actions.savePlan} />;
    case "todos": {
      const done = b.items.filter((i) => i.status === "completed").length;
      const current = b.items.find((i) => i.status === "in_progress");
      return (
        <div className="px-0.5">
          <p className="flex min-h-6 min-w-0 items-center gap-1.5 text-[13px] text-muted">
            <span className="grid w-6 shrink-0 place-items-center">
              <ListTodo className="size-4 opacity-70" strokeWidth={1.5} />
            </span>
            {/* T3's "Tasks 2/3 · current". */}
            <span className="shrink-0 tabular-nums">
              Tasks {done}/{b.items.length}
            </span>
            {current && <span className="min-w-0 truncate text-subtle">· {current.text}</span>}
          </p>
          <ul className="ms-7 space-y-0.5 py-0.5">
            {b.items.map((i, k) => (
              <li key={k} className="flex items-center gap-2 text-[13px]">
                {i.status === "completed" ? (
                  <CircleCheck className="size-3.5 shrink-0 text-ok" strokeWidth={1.75} />
                ) : i.status === "in_progress" ? (
                  <span className="grid size-3.5 shrink-0 place-items-center rounded-full border border-accent">
                    <span className="size-1.5 rounded-full bg-accent" />
                  </span>
                ) : (
                  <CircleDashed className="size-3.5 shrink-0 text-subtle" strokeWidth={1.75} />
                )}
                <span className={i.status === "completed" ? "text-muted line-through decoration-line-2" : i.status === "in_progress" ? "shimmer" : "text-muted"}>{i.text}</span>
              </li>
            ))}
          </ul>
        </div>
      );
    }
    case "subagent":
      return <InlineSubagent t={t} requests={requests} actions={actions} live={live} now={now} />;
    case "compaction":
      return <CompactionRow node={n} idle={idle} />;
    case "request": {
      const q = requests.get(b.request);
      if (!q) return null;
      // A ready plan is carried out from the composer (T3's plan banner); questions are answered
      // in the composer's panel; other approvals right here.
      if (actions.hostsPlan && q.status === "pending" && q.body.type === "approval" && q.body.action === "plan") return <PlanReadyBelow />;
      return <RequestCard request={q} onRespond={actions.respond && ((r) => actions.respond!(q.id, r))} hostedQuestions={!!actions.respond} />;
    }
    case "system":
      return <p className="text-center text-[12px] text-subtle">{b.text}</p>;
  }
}

/**
 * A subagent's row. Where the conversation can open its transcript (or it's a delegated thread)
 * the row opens it; elsewhere (a pinned card) its work opens inline under the row.
 */
function InlineSubagent({ t, requests, actions, live, now }: { t: NodeTree; requests: ReadonlyMap<string, Request>; actions: TranscriptActions; live: boolean; now: number }) {
  const [open, setOpen] = useState(false);
  const opens = openSubagent(t.node, actions);
  const inline = !opens && t.children.length > 0;
  return (
    <div>
      <SubagentRow node={t.node} now={now} onOpen={opens ?? (inline ? () => setOpen((o) => !o) : undefined)} />
      {inline && (
        <Collapse open={open}>
          <div className="ms-3 mt-1 flex flex-col gap-1 border-l border-line pl-3.5">
            <Items items={timelineItems(t.children)} ctx={{ requests, actions, now }} live={live} />
          </div>
        </Collapse>
      )}
    </div>
  );
}

/**
 * The provider compacted the context (T3's `ContextCompactionTimelineRow`): a quiet separator,
 * "Compacting context" while it runs, then "Context compacted 182k → 41k tokens", or why it failed.
 * An idle compaction (`idle`) says so, in T3's words.
 */
export function CompactionRow({ node, idle = false }: { node: Node; idle?: boolean }) {
  if (node.body.type !== "compaction") return null;
  const b = node.body;
  const failed = node.status === "failed";
  const running = node.status === "running";
  const label = failed
    ? "Context compaction failed"
    : node.status === "interrupted"
      ? "Context compaction stopped"
      : running
        ? idle
          ? "Compacting before the cache expires…"
          : "Compacting context"
        : idle
          ? "Context automatically compacted before cache expiry"
          : "Context compacted";
  const counts = !running && !failed && b.before_tokens != null && b.after_tokens != null;
  return (
    <div role="separator" aria-label={label} className="flex items-center gap-3 py-1 text-[12px]">
      <span className="h-px flex-1 bg-line" aria-hidden />
      <span className={`flex max-w-[85%] min-w-0 items-center gap-1.5 ${failed ? "text-danger" : "text-subtle"}`}>
        {failed ? <CircleAlert className="size-3.5 shrink-0" /> : <Minimize2 className="size-3.5 shrink-0" />}
        <span className={running ? "shimmer" : ""}>{label}</span>
        {counts && (
          <span className="flex shrink-0 items-center gap-1 font-mono text-[11px] tabular-nums">
            {formatContextTokens(b.before_tokens!)} <ArrowRight className="size-3" aria-label="to" /> {formatContextTokens(b.after_tokens!)} tokens
          </span>
        )}
        {failed && b.error && <span className="min-w-0 truncate text-muted" title={b.error}>· {b.error}</span>}
      </span>
      <span className="h-px flex-1 bg-line" aria-hidden />
    </div>
  );
}

/** A plan waiting to be carried out, whose buttons are on the composer below. */
function PlanReadyBelow() {
  return (
    <p className="flex min-h-6 items-center gap-1.5 px-0.5 text-[13px] text-muted">
      <span className="grid w-6 place-items-center">
        <ListChecks className="size-4 text-accent" strokeWidth={1.5} />
      </span>
      Plan ready
      <span className="text-subtle">· implement or refine it below</span>
    </p>
  );
}

/**
 * A provider subagent's own transcript (T3 opens it as a thread of its own): what it was asked as
 * the user's turn, then its work and words, then its answer.
 */
export function SubagentTranscript({ t, requests, actions, now }: { t: NodeTree; requests: ReadonlyMap<string, Request>; actions: TranscriptActions; now: number }) {
  if (t.node.body.type !== "subagent") return null;
  const b = t.node.body;
  const live = t.node.status === "running" || t.node.status === "waiting";
  const items = timelineItems(t.children);
  const lastSaid = items.at(-1);
  const answered = lastSaid?.kind === "node" && lastSaid.t.node.body.type === "message" && lastSaid.t.node.body.text.trim() !== "";
  return (
    <section className="flex flex-col gap-3" aria-label={`Subagent ${b.agent}`}>
      <div className="flex flex-col items-end gap-1 pb-1">
        <div className="max-w-[80%] rounded-2xl bg-message px-3.5 py-2.5 text-[14px] leading-relaxed whitespace-pre-wrap text-fg">{b.prompt || b.agent}</div>
      </div>
      <Items items={items} ctx={{ requests, actions, now }} live={live} />
      {live ? (
        <p className="flex h-6 items-center gap-2 px-1 text-[13px] text-muted tabular-nums">
          <span className="pulse-dot size-1.5 rounded-full bg-accent" aria-hidden />
          <span className="shimmer">{b.progress?.trim() || "Working"}</span>
        </p>
      ) : (
        b.result &&
        !answered && (
          <div className="min-w-0 px-1">
            <Markdown source={b.result} className="agent-reply" />
          </div>
        )
      )}
    </section>
  );
}

export function EmptyTranscript({ children }: { children: ReactNode }) {
  return <div className="grid h-full min-h-48 place-items-center text-[13.5px] text-muted">{children}</div>;
}
