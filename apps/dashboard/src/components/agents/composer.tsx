import { ArrowUp, Check, ChevronLeft, CirclePlus, CornerDownLeft, CornerUpRight, GitBranch, ListPlus, Paperclip, SlidersHorizontal, Terminal, X } from "lucide-react";
import type { EditorView } from "prosemirror-view";
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import type {
  Attachment,
  Command,
  InteractionMode,
  Machine,
  ModelOptions,
  ProviderInfo,
  Project,
  Question,
  QueuedMessage,
  RuntimeMode,
  SendMode,
  Thread,
} from "@/lib/agents-api";
import { coming, idleCompactionOf, machineState, reachable } from "@/lib/agents-api";
import { readyPlan } from "@/lib/agents-plan";
import { gatewayEndpoint } from "./gateway/shared";
import { AccountNeeded } from "./model-access";
import { attachmentError, encodeFiles, isPicture, PicturePreviews, transferredFiles } from "./attachments";
import { FilePrompt, insertFiles, readPrompt, removeReference, restorePrompt, type PromptDraft } from "./file-prompt";
import { useLauncherWidth } from "./launcher-width";
import { ContextMeter } from "./context-meter";
import { compactsOnReturn, formatContextTokens } from "@/lib/agents-context";
import { runsOf } from "@/lib/agents-store";
import { DEFAULT_RUNTIME_MODE, ModelPicker, modelsLabel, PermissionsMenu, resolveModel, runtimeModes, sameModel, type FinalFocus, type ModelChoice } from "./model-picker";
import { ImplementButton, PlanBanner, usePlanActions } from "./plan";
import { QueuedMessages } from "./queue";
import { pickByDigit, pill, QuestionsPanel, quiet, useQuestionFlow } from "./request-card";
import { newThreadSettings } from "./new-thread";
import { Pop } from "./pop";
import { cn, Popover, PopoverPopup, PopoverTrigger, Segmented, Switch } from "./ui";
import { useAgents, usePrefs } from "./use-agents";
import { draftText, onCompose, saveDraftText } from "@/lib/agents-compose";

/** What a new thread starts with (the `thread.create` fields the composer picks). */
export interface NewThreadFields {
  provider: string;
  model?: string;
  effort?: string;
  options?: ModelOptions;
  runtime_mode: RuntimeMode;
  interaction_mode: InteractionMode;
  worktree: boolean;
  prompt: string;
  attachments?: Attachment[];
}

export type ComposerMode = { kind: "new"; project: Project; machine: Machine } | { kind: "thread"; thread: Thread; machine: Machine | undefined };

/** ⌘ or Ctrl held (T3's `useShortcutModifierState`): the send button shows what a click would do. */
function useModifierHeld(): boolean {
  const [held, setHeld] = useState(false);
  useEffect(() => {
    const on = (e: KeyboardEvent) => setHeld(e.metaKey || e.ctrlKey);
    const off = () => setHeld(false);
    window.addEventListener("keydown", on);
    window.addEventListener("keyup", on);
    window.addEventListener("blur", off);
    return () => {
      window.removeEventListener("keydown", on);
      window.removeEventListener("keyup", on);
      window.removeEventListener("blur", off);
    };
  }, []);
  return held;
}

const NO_QUESTIONS: Question[] = [];
/** How long a touch holds the send button for the other of queue and steer. */
const HOLD_MS = 450;

/** One of the composer's slash commands (T3's `/plan`, `/default`, and the providers' `/compact`). */
export interface SlashCommand {
  name: "compact" | "plan" | "default";
  description: string;
}

/** The commands this composer offers: `/compact` on a thread whose provider compacts, plan mode where it has one. */
export function slashCommands(caps: ProviderInfo["capabilities"] | undefined, onThread: boolean): SlashCommand[] {
  const out: SlashCommand[] = [];
  if (onThread && caps?.compact) out.push({ name: "compact", description: "Summarize the conversation and reduce context usage" });
  if (caps?.plan_mode ?? true) {
    out.push({ name: "plan", description: "Switch this thread into plan mode" });
    out.push({ name: "default", description: "Switch this thread back to build mode" });
  }
  return out;
}

/** The commands a draft that is a bare `/word` could be (none for anything else). */
export function matchSlash(text: string, commands: readonly SlashCommand[]): SlashCommand[] {
  const m = /^\/([a-z-]*)$/i.exec(text.trim());
  return m ? commands.filter((c) => c.name.startsWith(m[1].toLowerCase())) : [];
}

/**
 * The composer, T3 Code's `ChatComposer` (MIT). A short follow-up shares a line with
 * the controls. Wider drafts, files and questions get a full row for the message.
 * Enter sends, Shift+Enter breaks the line, Shift+Tab toggles plan mode, files paste or drop in.
 * While a run is going a message steers it (T3's default follow-up); ⌘/Ctrl (Enter or a click)
 * queues it for after the run instead, and the send button shows which. With nothing typed the
 * button stops the run. Questions the agent asked sit on top of the card (T3's user-input panel):
 * 1–9 pick, what's typed here is the custom answer, and the button goes to the next question or
 * submits. On a thread, changing the pickers reconfigures its next runs.
 *
 * Also T3's: the queued messages sit on top of the card (`queue.tsx`; ⌥↑ edits the last one in
 * the composer, ⌘⇧Enter sends the first into the running turn, and a stopped thread's button
 * resumes its queue); a ready plan says so there too, and the button becomes Implement (with
 * "Implement in a new thread") or, once something is typed, Refine (`plan.tsx`); `/compact`,
 * `/plan` and `/default` are commands, offered as you type `/`; and the context meter compacts.
 */
export function Composer({
  mode,
  onSubmit,
  onCancel,
  autoFocus = true,
  target,
  renderContext,
}: {
  mode: ComposerMode;
  /**
   * New-thread mode: create it, and open it unless `open` is false (several models at once: the
   * composer opens the first once they all started). Answers the new thread's id.
   */
  onSubmit?: (fields: NewThreadFields, opts?: { open?: boolean }) => Promise<unknown>;
  onCancel?: () => void;
  autoFocus?: boolean;
  /** The project and machine pickers for a new agent. */
  target?: ReactNode;
  /** Conversations keep the meter with the thread totals. Pinned cards have no strip. */
  renderContext?: (meter: ReactNode) => ReactNode;
}) {
  const { client, openThread, phone } = useAgents();
  const prefs = usePrefs();
  const launcher = mode.kind === "new";
  const singleLine = launcher && prefs.launcher_layout === "single_line";
  const bar = useRef<HTMLDivElement>(null);
  const providers = useMemo(() => (mode.machine?.info?.providers ?? []).filter((p) => p.installed), [mode.machine]);
  const thread = mode.kind === "thread" ? mode.thread : null;
  const key = thread ? thread.id : `new:${mode.kind === "new" ? mode.project.id : ""}`;

  // The composer is keyed by project or thread, so read its draft once on mount.
  const [draft, setDraft] = useState<PromptDraft>(() => draftText(key));
  const { text, files: references } = useMemo(() => readPrompt(draft), [draft]);
  const draftFiles = references.map((ref) => ref.file);
  // A new thread starts from the same defaults as every other way to start one (`new-thread.ts`).
  const start = mode.kind === "new" ? newThreadSettings(mode.project, mode.machine, prefs.defaults) : undefined;
  const [provider, setProvider] = useState<string>(() => thread?.provider ?? start?.provider ?? "");
  const [model, setModel] = useState<string | null>(thread?.model ?? start?.model ?? null);
  const [effort, setEffort] = useState<string | null>(thread?.effort ?? start?.effort ?? null);
  const [options, setOptions] = useState<ModelOptions>(thread?.options ?? start?.options ?? {});
  const [runtime, setRuntime] = useState<RuntimeMode>(thread?.runtime_mode ?? start?.runtime_mode ?? DEFAULT_RUNTIME_MODE);
  const [plan, setPlan] = useState<InteractionMode>(thread?.interaction_mode ?? start?.interaction_mode ?? "default");
  const [worktreeChoice, setWorktree] = useState(start?.worktree ?? false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [dragging, setDragging] = useState(false);
  // Several models at once, one thread each in its own worktree (T3's multi-model fan-out on a
  // new draft in a git project): null while one model is picked.
  const [fanout, setFanout] = useState<ModelChoice[] | null>(null);
  const canFanOut = mode.kind === "new" && !!mode.project.git;
  const fanning = canFanOut && (fanout?.length ?? 0) > 1;
  const worktree = fanning || worktreeChoice;
  const area = useRef<HTMLElement | null>(null);
  const editor = useRef<EditorView | null>(null);
  const bindText = useCallback((el: HTMLTextAreaElement | null) => {
    area.current = el;
    // Sending a prompt with files remounts the textarea. Keep keyboard input in the
    // conversation unless the user moved to a different control while it was sending.
    if (el && autoFocus && document.activeElement === document.body) el.focus({ preventScroll: true });
  }, [autoFocus]);
  // A pick in a toolbar picker sends focus back to the text, so typing goes on (T3's
  // `scheduleComposerFocus`); closing one without a pick (Escape) leaves it on the picker.
  const picked = useRef(false);
  const backToText = useCallback<FinalFocus>(() => {
    if (!picked.current) return true;
    picked.current = false;
    return area.current ?? true;
  }, []);
  const files = useRef<HTMLInputElement>(null);
  const held = useModifierHeld();
  // A queued message being edited here (T3's "Edit in the composer"), and the draft it pushed aside.
  const [editing, setEditing] = useState<QueuedMessage | null>(null);
  const stash = useRef<PromptDraft>("");
  const [slashAt, setSlashAt] = useState(0);
  const [slashClosed, setSlashClosed] = useState(false);

  // What the agent is waiting on in this thread: questions are answered here, an approval above.
  const pending = thread ? [...client.data.requests.values()].map((r) => r.value).filter((r) => r.thread === thread.id && r.status === "pending") : [];
  const asked = pending.find((r) => r.body.type === "questions");
  const approvalWaiting = pending.some((r) => r.body.type === "approval");
  const flow = useQuestionFlow(asked?.body.type === "questions" ? asked.body.questions : NO_QUESTIONS, asked?.id);

  // Follow the thread's own settings when they change elsewhere.
  useEffect(() => {
    if (!thread) return;
    setProvider(thread.provider);
    setModel(thread.model);
    setEffort(thread.effort);
    setOptions(thread.options ?? {});
    setRuntime(thread.runtime_mode);
    setPlan(thread.interaction_mode);
  }, [thread?.provider, thread?.model, thread?.effort, thread?.options, thread?.runtime_mode, thread?.interaction_mode, thread]);

  // The launcher's exit is shorter than the debounce. Flush an unsent edit on close
  // and clear successful submissions even when the thread opens immediately.
  const pendingDraft = useRef<string | null>(null);
  const flushDraft = useCallback(() => {
    if (pendingDraft.current !== null) saveDraftText(key, pendingDraft.current);
    pendingDraft.current = null;
  }, [key]);
  useEffect(() => flushDraft, [flushDraft]);
  useEffect(() => {
    // A queued message being edited isn't the draft.
    if (editing) return;
    pendingDraft.current = text;
    const t = setTimeout(flushDraft, 300);
    return () => clearTimeout(t);
  }, [text, editing, flushDraft]);

  const clearDraft = () => {
    pendingDraft.current = "";
    flushDraft();
    setDraft("");
  };

  useEffect(() => {
    if (autoFocus) area.current?.focus({ preventScroll: true });
  }, [autoFocus]);

  // T3's "Edit from here": the message comes back appended to what's typed, its files too.
  useEffect(() => {
    if (!thread) return;
    return onCompose(thread.id, (d) => {
      setDraft((current) => restorePrompt(d, current));
      area.current?.focus();
    });
  }, [thread]);

  const info = providers.find((p) => p.id === provider);
  const modelInfo = resolveModel(info, model);
  const running = !!thread && (thread.status === "starting" || thread.status === "running" || thread.status === "waiting");
  const caps = info?.capabilities;
  // An asleep (or stopped) sandbox takes messages: sending wakes it.
  const machineOnline = reachable(mode.machine);
  const state = mode.machine ? machineState(mode.machine) : "offline";
  const loggedOut = info && info.auth === "missing";
  // A follow-up while running steers; with ⌘/Ctrl it queues (the owner's "While a run is going" can
  // swap the two). Waiting on an approval, it always steers (redirects).
  const queues = (mod: boolean) => running && !approvalWaiting && (prefs.follow_up === "queue" ? !mod : mod);
  // The queue waits on a stopped thread (T3's held runs): its button sends it on.
  const queueHeld = !!thread && !running && thread.queued.length > 0;
  // A plan ready to carry out (T3's plan follow-up), unless the agent is asking something else.
  const ready = thread && !asked ? readyPlan(client.data, thread) : null;
  const planActive = !!ready && !editing;
  const planActions = usePlanActions(thread, mode.machine, ready);
  const commands = slashCommands(caps, !!thread);
  const slash = slashClosed || editing || asked || draftFiles.length ? [] : matchSlash(text, commands);

  const configure = (patch: Partial<Pick<Thread, "provider" | "model" | "effort" | "options" | "runtime_mode" | "interaction_mode">>) => {
    if (!thread || !mode.machine) return;
    const clean = Object.fromEntries(Object.entries(patch).filter(([, v]) => v !== null && v !== undefined));
    client.run(mode.machine.id, { type: "thread.configure", thread: thread.id, ...clean }).catch((e: Error) => setError(e.message));
  };

  // The picker keeps what still applies to a new model; the thread follows.
  const pick = (next: ModelChoice) => {
    const patch: Partial<Pick<Thread, "provider" | "model" | "effort" | "options">> = {};
    if (next.provider !== provider) patch.provider = next.provider;
    const nextModel = resolveModel(providers.find((p) => p.id === next.provider), next.model)?.id ?? null;
    if (nextModel && (nextModel !== modelInfo?.id || patch.provider)) patch.model = nextModel;
    if (next.effort && next.effort !== effort) patch.effort = next.effort;
    if (JSON.stringify(next.options) !== JSON.stringify(options)) patch.options = next.options;
    setProvider(next.provider);
    setModel(nextModel);
    setEffort(next.effort);
    setOptions(next.options);
    if (Object.keys(patch).length) configure(patch);
  };

  // T3's `onToggleModel`: from the model picked, add or remove one; one left is one model again.
  const toggleModel = (c: ModelChoice) => {
    const current: ModelChoice = { provider, model: modelInfo?.id ?? model, effort, options };
    const from = fanout ?? [current];
    const next = from.some((x) => sameModel(x, c)) ? from.filter((x) => !sameModel(x, c)) : [...from, c];
    if (next.length > 1) return setFanout(next);
    setFanout(null);
    if (next[0]) pick(next[0]);
  };
  // A plain pick is one model again; changing the shown model's options keeps the set.
  const choose = (c: ModelChoice) => {
    if (fanout?.some((x) => sameModel(x, c))) setFanout(fanout.map((x) => (sameModel(x, c) ? c : x)));
    else setFanout(null);
    pick(c);
  };

  const acceptsFiles = !!mode.machine?.info?.file_attachments;
  const acceptsImages = (fanout ?? [{ provider, model }]).every((c) => {
    const p = providers.find((p) => p.id === c.provider);
    return p?.capabilities.images !== false && resolveModel(p, c.model)?.images !== false;
  });
  const textOnly = !!asked || !!(planActive && ready?.approval);
  const updateEditor = useCallback((next: PromptDraft, changed: boolean) => {
    setDraft(next);
    if (changed) setError(null);
  }, []);
  const addFiles = (list: File[]) => {
    if (!list.length || textOnly || busy) return;
    const invalid = attachmentError(list, acceptsFiles, acceptsImages);
    if (invalid) setError(invalid);
    else {
      const next = insertFiles(draft, area.current, editor.current, list);
      const problem = attachmentError(readPrompt(next).files.map((ref) => ref.file), acceptsFiles, acceptsImages);
      setError(problem);
      if (!problem) setDraft(next);
    }
    area.current?.focus({ preventScroll: true });
  };
  const removeFile = (position: number) => {
    setDraft((current) => removeReference(current, position));
    setError(null);
    area.current?.focus({ preventScroll: true });
  };

  const submit = async (mod = false) => {
    if (busy || !machineOnline) return;
    const { text: prompt, files: placed } = readPrompt(draft, { trim: true });
    const problem = attachmentError(draftFiles, acceptsFiles, acceptsImages);
    if (!textOnly && problem) return setError(problem);
    // `/plan` and `/default` switch the mode here and send nothing (T3's composer commands).
    if (!draftFiles.length && (prompt === "/plan" || prompt === "/default") && (caps?.plan_mode ?? true)) {
      const next: InteractionMode = prompt === "/plan" ? "plan" : "default";
      setPlan(next);
      configure({ interaction_mode: next });
      setDraft("");
      return;
    }
    if (editing) return void act(async () => {
      await command({ type: "message.edit", thread: thread!.id, message: editing.id, text: prompt, attachments: await encodeFiles(prompt, placed) });
      leaveEditing();
    });
    // A ready plan: typed words refine it, nothing typed carries it out (T3's plan follow-up).
    if (planActive && !prompt && (textOnly || !draftFiles.length)) return void act(planActions.implement);
    if (planActive && ready?.approval) return void act(async () => {
      await planActions.refine(prompt);
      setDraft("");
    });
    // A held queue with nothing typed: send it on (T3's "Resume thread").
    if (queueHeld && !prompt && !draftFiles.length) return void act(() => promote(thread!.queued[0]));
    if (!prompt && !draftFiles.length) return;
    if (mode.kind === "new" && (!provider || loggedOut)) return;
    setBusy(true);
    setError(null);
    try {
      const attachments = await encodeFiles(prompt, placed);
      if (mode.kind === "new" && fanning && fanout) {
        await startMany(fanout, prompt, attachments);
        return;
      }
      if (mode.kind === "new") {
        await onSubmit?.({
          provider,
          ...(modelInfo ? { model: modelInfo.id } : {}),
          ...(effort ? { effort } : {}),
          ...(Object.keys(options).length ? { options } : {}),
          runtime_mode: runtime,
          interaction_mode: plan,
          worktree,
          prompt,
          ...(attachments.length ? { attachments } : {}),
        });
      } else {
        // A compaction can't steer a run: it waits behind it.
        const m: SendMode = queues(mod) || prompt === "/compact" ? "queue" : "steer";
        // Compact and send: the compaction runs first, and the message waits behind it.
        if (compactFirst && prompt !== "/compact") {
          await client.run(mode.machine!.id, { type: "message.send", thread: mode.thread.id, text: "/compact" });
          await client.run(mode.machine!.id, { type: "message.send", thread: mode.thread.id, text: prompt, ...(attachments.length ? { attachments } : {}), mode: "queue" });
          clearDraft();
          return;
        }
        await client.run(mode.machine!.id, {
          type: "message.send",
          thread: mode.thread.id,
          text: prompt,
          ...(attachments.length ? { attachments } : {}),
          ...(running ? { mode: m } : {}),
        });
      }
      clearDraft();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  /**
   * One thread per model from one prompt, each in its own worktree (T3's `useMultipleModelSend`).
   * All started: open the first. Some failed: those stay picked with the prompt, and it says why.
   */
  const startMany = async (models: readonly ModelChoice[], prompt: string, attachments: Attachment[]) => {
    if (mode.kind !== "new" || !mode.project.git) throw new Error("Multiple models need a new thread in a Git project. Each gets its own worktree.");
    const started: string[] = [];
    const failed: { choice: ModelChoice; why: string }[] = [];
    for (const c of models) {
      const m = resolveModel(providers.find((p) => p.id === c.provider), c.model);
      try {
        const id = await onSubmit?.(
          {
            provider: c.provider,
            ...(m ? { model: m.id } : {}),
            ...(c.effort ? { effort: c.effort } : {}),
            ...(Object.keys(c.options).length ? { options: c.options } : {}),
            runtime_mode: runtime,
            interaction_mode: plan,
            worktree: true,
            prompt,
            ...(attachments.length ? { attachments } : {}),
          },
          { open: false },
        );
        if (typeof id === "string") started.push(id);
      } catch (e) {
        failed.push({ choice: c, why: e instanceof Error ? e.message : String(e) });
      }
    }
    if (failed.length === 0) {
      clearDraft();
      setFanout(null);
      if (started[0]) openThread(started[0]);
      return;
    }
    if (failed.length > 1) setFanout(failed.map((f) => f.choice));
    else {
      setFanout(null);
      pick(failed[0].choice);
    }
    const why = failed.map((f) => `${modelsLabel([f.choice], providers)}: ${f.why}`).join("; ");
    setError(started.length ? `Started ${started.length} of ${models.length} threads. Couldn't start ${why}` : `Couldn't start ${why}`);
  };

  /** Run something with the button busy and its error shown. */
  const act = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await fn();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const command = (c: Command) => client.run(mode.machine!.id, c);

  // The queue (T3's queued runs).
  const promote = (q: QueuedMessage) => command({ type: "message.promote", thread: thread!.id, message: q.id });
  const startEditing = (q: QueuedMessage) => {
    if (!editing) stash.current = draft;
    setEditing(q);
    setDraft(restorePrompt(q));
    requestAnimationFrame(() => area.current?.focus());
  };
  const leaveEditing = () => {
    setEditing(null);
    setDraft(stash.current);
    stash.current = "";
  };
  const queueActions = {
    sendNow: (q: QueuedMessage) => void act(() => promote(q)),
    edit: startEditing,
    remove: (q: QueuedMessage) => {
      if (editing?.id === q.id) leaveEditing();
      void act(() => command({ type: "message.unqueue", thread: thread!.id, message: q.id }));
    },
    move: (q: QueuedMessage, before: QueuedMessage | null) => void act(() => command({ type: "message.reorder", thread: thread!.id, message: q.id, ...(before ? { before: before.id } : {}) })),
  };
  // A message edited here that went meanwhile (sent, or removed elsewhere): what's typed stays as a draft.
  useEffect(() => {
    if (editing && thread && !thread.queued.some((q) => q.id === editing.id)) {
      setEditing(null);
      stash.current = "";
    }
  }, [editing, thread]);

  // T3's idle compaction "When you return": back to a big conversation whose prompt cache has
  // expired, the button compacts first, then sends ("Compact and send").
  const lastEnded = thread && !running ? runsOf(client.data, thread.id).at(-1)?.completed_at : null;
  const compactFirst =
    !!thread &&
    !running &&
    !editing &&
    compactsOnReturn({
      provider: thread.provider,
      context: thread.context,
      idleSince: lastEnded,
      now: Date.now(),
      mode: idleCompactionOf(mode.machine?.info?.settings?.set, thread.provider),
      canCompact: !!caps?.compact,
    });

  const compactAction =
    thread && caps?.compact
      ? {
          onCompact: () => void act(() => command({ type: "message.send", thread: thread.id, text: "/compact" })),
          disabled: !machineOnline ? "The machine is offline" : running ? "Compacting waits for the agent to finish" : undefined,
        }
      : undefined;

  // The questions: the button goes on to the next one, and answers on the last.
  const answer = async () => {
    if (!asked || busy || !machineOnline) return;
    if (!flow.last) {
      if (flow.answered) flow.next();
      return;
    }
    if (!flow.complete) return;
    setBusy(true);
    setError(null);
    try {
      await client.run(mode.machine!.id, { type: "request.respond", request: asked.id, response: { type: "answers", answers: flow.answers() } });
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const interrupt = () => {
    if (!thread || !mode.machine) return;
    client.run(mode.machine.id, { type: "run.interrupt", thread: thread.id }).catch((e: Error) => setError(e.message));
  };

  const changePlan = (next: InteractionMode) => {
    setPlan(next);
    configure({ interaction_mode: next });
  };

  /** Run a slash command: `/plan` and `/default` switch the mode, `/compact` compacts (after the run, if one is going). */
  const runSlash = (c: SlashCommand) => {
    setDraft("");
    setSlashAt(0);
    if (c.name === "compact") {
      if (thread) void act(() => command({ type: "message.send", thread: thread.id, text: "/compact", ...(running ? { mode: "queue" as const } : {}) }));
      return;
    }
    changePlan(c.name === "plan" ? "plan" : "default");
  };

  const question = asked ? flow.question : null;
  const placeholder = !machineOnline
    ? mode.machine
      ? `${mode.machine.name} is offline: run roll agent up there to go on`
      : "Its machine is gone"
    : mode.kind === "new"
      ? singleLine ? "Ask an agent…" : "Give roll a task…"
      : state === "asleep"
        ? "The sandbox is asleep; sending wakes it"
        : state === "stopped"
          ? "The sandbox is stopped; sending starts it"
          : coming(state)
            ? "Waking the sandbox; this goes once it's up"
            : question
              ? question.options.length
                ? "Type your own answer, or pick one above"
                : "Type your answer"
              : editing
                ? "Edit the queued message. Esc stops editing."
                : planActive
                  ? "Implement the plan, or say what to change"
                  : approvalWaiting
                    ? "Send a message to redirect the agent"
                    : "Ask a follow-up…";
  const value = question ? flow.custom(question) : text;
  const setValue = question ? flow.setCustom : setDraft;
  const hasFiles = !textOnly && draftFiles.length > 0;
  const hasText = !!text.trim() || hasFiles;
  const queuing = queues(held);
  // A touch screen has no ⌘: holding the send button while the agent works does what ⌘-click
  // does (queue instead of steer, or the other way round); the click that ends the hold is spent.
  const hold = useRef<{ timer: number; fired: boolean } | null>(null);
  const holdStart = (e: React.PointerEvent) => {
    if (e.pointerType !== "touch" || !running || approvalWaiting) return;
    const h = { fired: false, timer: 0 };
    h.timer = window.setTimeout(() => {
      h.fired = true;
      void submit(true);
    }, HOLD_MS);
    hold.current = h;
  };
  const holdEnd = () => {
    if (hold.current && !hold.current.fired) {
      clearTimeout(hold.current.timer);
      hold.current = null;
    }
  };

  const wake = state === "asleep" || state === "stopped" ? "The sandbox starts with the agent" : coming(state) ? "Waiting for the sandbox" : undefined;
  const handleKey: React.KeyboardEventHandler<HTMLElement> = (e) => {
    if (e.target !== e.currentTarget || e.nativeEvent.isComposing || e.keyCode === 229) return;
    if (question && pickByDigit(flow, e, value !== "")) return;
    if (slash.length && !question) {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        const n = slash.length;
        setSlashAt((i) => (Math.min(i, n - 1) + (e.key === "ArrowDown" ? 1 : n - 1)) % n);
        return;
      }
      if ((e.key === "Enter" && !e.shiftKey) || e.key === "Tab") {
        e.preventDefault();
        runSlash(slash[Math.min(slashAt, slash.length - 1)]);
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        setSlashClosed(true);
        return;
      }
    }
    // The owner's send key (T3's `sendShortcut`): Enter, or ⌘/Ctrl+Enter (then Enter breaks the line).
    const mod = e.metaKey || e.ctrlKey;
    if (e.key === "Enter" && e.shiftKey && mod && !question) {
      // T3: ⌘⇧Enter sends the first queued message into the running turn; with ⌘Enter to
      // send, it does the opposite of what ⌘Enter does for one message.
      e.preventDefault();
      if (prefs.send !== "enter") void submit(true);
      else if (running && thread && thread.queued.length > 0 && !hasText) void act(() => promote(thread.queued[0]));
      return;
    }
    if (e.key === "Enter" && !e.shiftKey && !e.altKey && (prefs.send === "enter" || mod || question)) {
      e.preventDefault();
      if (question) void answer();
      else void submit(prefs.send === "enter" && mod);
    } else if (e.key === "Tab" && e.shiftKey && (caps?.plan_mode ?? true)) {
      e.preventDefault();
      changePlan(plan === "plan" ? "default" : "plan");
    } else if (e.key === "ArrowUp" && e.altKey && thread && thread.queued.length > 0 && !question) {
      // T3's "Edit last queued message".
      e.preventDefault();
      startEditing(thread.queued[thread.queued.length - 1]);
    } else if (e.key === "Escape" && editing) {
      e.preventDefault();
      e.stopPropagation();
      leaveEditing();
    } else if (e.key === "Escape" && onCancel) {
      onCancel();
    }
  };
  const inline = !textOnly && typeof draft !== "string";
  const meter = thread?.context && <ContextMeter context={thread.context} size={renderContext ? 15 : 18} compact={compactAction} />;
  const sizing = useLauncherWidth(bar, area, value, references, inline, singleLine);
  const hasPictures = hasFiles && draftFiles.some(isPicture);
  const ownLine = hasFiles || !!question || planActive || !!editing || (compactFirst && hasText) || value.includes("\n");
  // Limit a draft to part of the chat's own height, even above a software keyboard
  // or in a small pin. The 4rem thumbnails and their top padding share that space.
  const promptClass = cn(
    "block min-w-0 resize-none bg-transparent outline-none",
    launcher
      ? "max-h-52 max-w-full flex-1 text-[16px] leading-6 tracking-[-0.015em] caret-accent placeholder:text-muted"
      : "min-h-8 max-w-full grow-[1000] px-1 py-1 text-[14px] leading-6 tracking-[-0.005em] caret-accent placeholder:text-subtle pointer-coarse:text-[16px]",
    !launcher && (ownLine ? "basis-full" : "@max-[31rem]/composer:basis-full"),
    !launcher && (hasPictures ? "max-h-[min(13rem,40cqh-4.75rem)]" : question ? "max-h-[min(13rem,22cqh)]" : "max-h-[min(13rem,40cqh)]"),
  );
  const prompt = inline ? (
    <FilePrompt
      area={area}
      view={editor}
      state={draft}
      onChange={updateEditor}
      onRemove={removeFile}
      onKeyDown={handleKey}
      disabled={!machineOnline || busy}
      placeholder={placeholder}
      className={promptClass}
    />
  ) : (
    <textarea
      ref={bindText}
      rows={1}
      value={value}
      disabled={!machineOnline}
      readOnly={busy}
      onChange={(e) => {
        setValue(e.target.value);
        if (!e.target.value.startsWith("/")) setSlashClosed(false);
        setSlashAt(0);
      }}
      onKeyDown={handleKey}
      placeholder={placeholder}
      aria-description={launcher ? wake : undefined}
      aria-label="Message"
      title={!launcher && commands.length ? "Type / for commands" : undefined}
      className={promptClass}
      style={{ fieldSizing: "content" } as React.CSSProperties}
    />
  );
  const suggestions = (
    <Pop
      open={slash.length > 0}
      as="ul"
      from={launcher ? "down" : "up"}
      role="listbox"
      aria-label="Commands"
      className={cn("agent-picker rounded-lg p-1", launcher ? "mt-2" : "absolute bottom-full left-0 z-30 mb-2 w-full max-w-[26rem]")}
    >
      {slash.map((c, i) => (
        <li key={c.name} role="option" aria-selected={i === Math.min(slashAt, slash.length - 1)}>
          <button
            type="button"
            onMouseDown={(e) => e.preventDefault()}
            onClick={() => runSlash(c)}
            className={`flex w-full items-baseline gap-2 rounded-md px-2 py-1.5 text-left text-[12.5px] ${i === Math.min(slashAt, slash.length - 1) ? "bg-fg/[0.06]" : "hover:bg-fg/[0.04]"}`}
          >
            <span className="font-mono text-fg">/{c.name}</span>
            <span className="min-w-0 truncate text-muted">{c.description}</span>
          </button>
        </li>
      ))}
    </Pop>
  );
  const pictures = hasPictures && (
    <PicturePreviews
      files={references}
      remove={(index) => removeFile(references[index].at + index)}
      disabled={busy}
      className={cn("overflow-x-auto overscroll-contain", launcher && !singleLine ? "px-[18px] pt-4" : "px-4 pt-3")}
    />
  );
  const attachLabel = acceptsFiles ? "Attach files" : "Attach images";
  const attach = !textOnly && (acceptsFiles || acceptsImages) && (
    <>
      <button
        type="button"
        onClick={() => files.current?.click()}
        disabled={busy}
        className="grid size-8 shrink-0 place-items-center rounded-lg text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/60"
        title={`${attachLabel} · Paste with ${MOD === "⌘" ? "⌘V" : "Ctrl+V"} or drop here · 5 MB per file`}
        aria-label={attachLabel}
      >
        {singleLine || !launcher ? <CirclePlus className="size-5" /> : <Paperclip className="size-4" />}
      </button>
      <input
        ref={files}
        type="file"
        accept={acceptsFiles ? undefined : "image/*"}
        multiple
        hidden
        onChange={(e) => {
          addFiles(Array.from(e.target.files ?? []));
          e.target.value = "";
        }}
      />
    </>
  );
  const permissions = (
    <PermissionsMenu
      value={runtime}
      onChange={(id) => {
        setRuntime(id);
        configure({ runtime_mode: id });
      }}
    />
  );
  const models = (
    <ModelPicker
      providers={mode.machine?.info?.providers ?? providers}
      value={{ provider, model: modelInfo?.id ?? model, effort, options }}
      onChange={(c) => {
        picked.current = true;
        choose(c);
      }}
      finalFocus={backToText}
      multi={
        canFanOut
          ? {
              selected: fanout,
              onToggle: toggleModel,
              onSingle: (c) => {
                picked.current = true;
                setFanout(null);
                pick(c);
              },
            }
          : undefined
      }
      side={launcher ? "bottom" : "top"}
      composer={{ anchor: bar, phone, launcher: launcher ? { permissions, singleLine } : undefined }}
      shortcuts
    />
  );

  const startLabel = fanning ? `Start ${fanout!.length} threads` : "Start thread";
  const sendKey = prefs.send === "enter" ? "Enter" : `${MOD}+Enter`;
  const startButton = launcher && (
    <button
      type="button"
      onClick={() => void submit()}
      disabled={busy || !machineOnline || !hasText || !provider || !!loggedOut}
      aria-label={startLabel}
      title={`${startLabel} (${sendKey}) · Shift+Enter for a new line`}
      className={cn(
        "flex shrink-0 items-center justify-center gap-0.5 transition-colors focus-visible:ring-2 focus-visible:ring-accent/60 disabled:cursor-default",
        singleLine
          ? "size-8 rounded-full bg-fg text-bg hover:enabled:bg-fg/90 disabled:opacity-70"
          : "h-7 min-w-8 self-end rounded-[7px] border border-line-2 bg-fg px-1.5 text-bg hover:enabled:bg-fg/90 disabled:bg-fg/[0.045] disabled:text-muted",
      )}
    >
      {busy ? (
        <span className="size-3.5 animate-spin rounded-full border-2 border-current border-t-transparent motion-reduce:animate-none" />
      ) : singleLine ? (
        <ArrowUp className="size-4.5" />
      ) : (
        <>
          {prefs.send !== "enter" && <span className="text-[12px]">{MOD}</span>}
          <CornerDownLeft className="size-4" />
        </>
      )}
    </button>
  );
  const worktreeHint = fanning
    ? "Each model starts in its own worktree"
    : worktree
      ? "Worktree on · Start on a new branch in a separate folder"
      : "Worktree off · Work in the current checkout";
  const destination = launcher && (
    <div
      className={cn(
        "flex min-w-0 items-center gap-0.5",
        singleLine ? "mx-auto mb-2 w-fit max-w-full rounded-full bg-(--launcher)/65 px-1 backdrop-blur-md" : "@max-[31rem]/composer:justify-between",
      )}
    >
      {target}
      <button
        type="button"
        aria-label="Worktree"
        aria-pressed={worktree}
        aria-description={worktreeHint}
        title={worktreeHint}
        disabled={fanning || busy}
        onClick={() => setWorktree(!worktree)}
        className="inline-flex h-7 shrink-0 items-center gap-1.5 rounded-md px-1.5 text-[12px] text-muted outline-none transition-colors enabled:hover:bg-fg/[0.06] enabled:hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/60 disabled:cursor-default aria-pressed:text-accent"
      >
        <GitBranch aria-hidden className="size-3.5" />
        Worktree {worktree ? "on" : "off"}
      </button>
    </div>
  );
  const settings = (
    <Popover>
      <PopoverTrigger
        aria-label="Run settings"
        title={`Run settings · ${plan === "plan" ? "Plan" : "Build"} · ${runtimeModes.find((item) => item.id === runtime)?.label}`}
        className={cn(CONTROL, "data-popup-open:bg-fg/[0.07]", plan === "plan" ? "text-accent" : "text-muted")}
      >
        <SlidersHorizontal className="size-4" />
        {plan === "plan" && <span className="@max-[26rem]/composer:hidden">Plan</span>}
      </PopoverTrigger>
      <PopoverPopup aria-label="Run settings" anchor={bar} side={launcher ? "bottom" : "top"} align="end" sideOffset={8} className="agent-picker w-64 flex-col gap-1 overflow-y-auto p-2 text-[13px]">
        <div className="flex min-h-9 items-center justify-between pl-2">
          Permissions
          {permissions}
        </div>
        {(caps?.plan_mode ?? true) && (
          <div className="flex min-h-9 items-center justify-between px-2">
            Mode
            <Segmented
              label="Mode"
              value={plan}
              onChange={changePlan}
              options={[{ value: "default", label: "Build" }, { value: "plan", label: "Plan" }]}
            />
          </div>
        )}
        {launcher && (
          <label className="flex min-h-9 cursor-pointer items-center justify-between gap-2 px-2" title={worktreeHint}>
            Worktree
            <Switch checked={worktree} disabled={fanning} aria-disabled={fanning || undefined} aria-label="Worktree" onCheckedChange={setWorktree} />
          </label>
        )}
      </PopoverPopup>
    </Popover>
  );

  return (
    <div
      className={cn("relative", launcher && "max-w-full transition-[width] duration-200 ease-out motion-reduce:transition-none")}
      style={launcher ? { width: sizing.width } : undefined}
      onPasteCapture={(e) => {
        // React portals bubble through the composer too. Leave the model search and other
        // fields alone, and let the browser insert ordinary text at the current selection.
        if (textOnly || e.defaultPrevented || !(e.target instanceof Element) || !e.currentTarget.contains(e.target)) return;
        if (!area.current?.contains(e.target) && e.target.closest("input,textarea,[contenteditable]")) return;
        const pasted = transferredFiles(e.clipboardData);
        if (!pasted.length) return;
        e.preventDefault();
        addFiles(pasted);
      }}
      onDragOver={(e) => {
        if (textOnly || !e.dataTransfer.types.includes("Files")) return;
        e.preventDefault();
        setDragging(true);
      }}
      onDragLeave={() => setDragging(false)}
      onDropCapture={(e) => {
        setDragging(false);
        const dropped = transferredFiles(e.dataTransfer);
        if (!dropped.length) return;
        e.preventDefault();
        addFiles(dropped);
      }}
      data-nodrag
    >
      {launcher ? (
        <>
          {sizing.measure}
          {gatewayEndpoint(mode.machine) && <AccountNeeded machine={mode.machine} provider={provider} />}
          {singleLine && destination}
          <div
            ref={bar}
            data-launch-bar={prefs.launcher_layout}
            className={cn("agent-launcher @container/composer", singleLine && !pictures ? "rounded-[27px]" : "rounded-[15px]", dragging && "ring-1 ring-accent/50 ring-inset")}
          >
            {pictures}
            {singleLine ? (
              <div className="flex min-w-0 items-center gap-1.5 p-2.5 @max-[22rem]/composer:gap-0.5 @max-[22rem]/composer:p-2">
                {attach}
                {prompt}
                {models}
                {settings}
                {startButton}
              </div>
            ) : (
              <>
                <div className="flex min-w-0 items-center gap-3 p-4 pl-[18px]">
                  {!hasFiles && <Terminal aria-hidden className="mt-1 size-5 shrink-0 self-start text-muted" />}
                  {prompt}
                  {startButton}
                </div>
                <div className="flex min-w-0 items-center gap-0.5 border-t border-line px-2.5 py-1.5 @max-[31rem]/composer:flex-col @max-[31rem]/composer:items-stretch">
                  {destination}
                  <div className="ml-auto flex min-w-0 items-center gap-0.5 @max-[31rem]/composer:ml-0">
                    {models}
                    <div className="ml-auto flex shrink-0 items-center gap-0.5">
                      {attach}
                      {settings}
                    </div>
                  </div>
                </div>
              </>
            )}
          </div>
          {suggestions}
        </>
      ) : (
        <>
          {asked ? (
            <div className="mx-3 rounded-t-xl border border-b-0 border-outline bg-raised py-2 transition-opacity duration-150 starting:opacity-0 motion-reduce:transition-none">
              <div className="max-h-[min(24rem,36cqh)] overflow-y-auto overscroll-contain px-3.5 pb-1" data-scroll>
                <QuestionsPanel flow={flow} />
              </div>
            </div>
          ) : (
            (planActive || (thread && thread.queued.length > 0)) && (
              <div className="mx-3 space-y-1 rounded-t-xl border border-b-0 border-outline bg-raised py-1.5 transition-opacity duration-150 starting:opacity-0 motion-reduce:transition-none">
                {thread && thread.queued.length > 0 && (
                  <div className="max-h-[min(14rem,24cqh)] overflow-y-auto overscroll-contain" data-scroll>
                    <QueuedMessages queued={thread.queued} held={queueHeld} running={running} editing={editing?.id ?? null} actions={queueActions} onResume={() => void act(() => promote(thread.queued[0]))} />
                  </div>
                )}
                {planActive && <PlanBanner ready={ready!} />}
              </div>
            )
          )}
          {suggestions}
          <div
            ref={bar}
            className={cn(
              "@container/composer relative z-10 rounded-[15px] border bg-fg/[0.04] shadow-float inset-shadow-highlight transition-colors duration-200 motion-reduce:transition-none",
              dragging ? "border-accent/60 ring-1 ring-accent/40 ring-inset" : "border-outline focus-within:border-line-3",
            )}
          >
            {pictures}
            {/* The prompt takes the spare space until the controls wrap. Then the
                controls fill their own row with Attach on the left and Send on the right. */}
            <div className="flex flex-wrap items-center gap-x-1.5 gap-y-2.5 p-2.5 @max-[24rem]/composer:gap-x-1 @max-[24rem]/composer:p-2" data-composer-actions>
              {prompt}
              <div className="flex min-w-0 max-w-full grow items-center gap-1">
                {attach}
                {models}
                {settings}
                {!renderContext && meter}
                {onCancel && (
                  <button type="button" onClick={onCancel} className={quiet}>
                    Cancel
                  </button>
                )}
                {editing && !question && (
                  <button type="button" onClick={leaveEditing} className={quiet} title="Stop editing (Esc)">
                    Cancel
                  </button>
                )}
                {question ? (
                  <span className="flex shrink-0 items-center gap-1">
                    {flow.index > 0 && (
                      <button type="button" onClick={flow.back} className={cn(quiet, "@max-[28rem]/composer:px-1.5")} aria-label="Previous">
                        <ChevronLeft className="hidden size-4 @max-[28rem]/composer:block" />
                        <span className="@max-[28rem]/composer:hidden">Previous</span>
                      </button>
                    )}
                    <button
                      type="button"
                      onClick={() => void answer()}
                      disabled={busy || !machineOnline || (flow.last ? !flow.complete : !flow.answered)}
                      aria-label={flow.last && !busy ? (flow.questions.length === 1 ? "Submit answer" : "Submit answers") : undefined}
                      className={pill}
                    >
                      {busy ? (
                        <span className="shimmer">Sending…</span>
                      ) : flow.last ? (
                        <span>Submit<span className="@max-[24rem]/composer:hidden">{flow.questions.length === 1 ? " answer" : " answers"}</span></span>
                      ) : (
                        <span>
                          Next<span className="@max-[28rem]/composer:hidden"> question</span>
                        </span>
                      )}
                    </button>
                  </span>
                ) : editing ? (
                  <button
                    type="button"
                    onClick={() => void submit()}
                    disabled={busy || !machineOnline || !hasText}
                    aria-label="Update queued message"
                    title="Update queued message"
                    className={sendControl}
                  >
                    <Check className="size-4" />
                  </button>
                ) : planActive && (!running || ready?.approval) ? (
                  hasText ? (
                    <button type="button" onClick={() => void submit()} disabled={busy || !machineOnline} className={pill} title="Send this to change the plan; it stays in plan mode">
                      {busy ? <span className="shimmer">Sending…</span> : "Refine"}
                    </button>
                  ) : (
                    <ImplementButton busy={busy} disabled={busy || !machineOnline} onImplement={() => void act(planActions.implement)} onNewThread={() => void act(planActions.implementInNewThread)} />
                  )
                ) : compactFirst && hasText && thread?.context ? (
                  <button
                    type="button"
                    onClick={() => void submit()}
                    disabled={busy || !machineOnline}
                    className={pill}
                    title={`Summarize ${formatContextTokens(thread.context.used_tokens)} tokens of history, then send`}
                  >
                    {busy ? <span className="shimmer">Compacting…</span> : "Compact and send"}
                  </button>
                ) : running && !hasText ? (
                  <button
                    type="button"
                    onClick={interrupt}
                    aria-label="Stop generation"
                    title="Interrupt"
                    className="grid size-8 shrink-0 place-items-center rounded-full bg-danger/90 text-white shadow-xs transition-colors duration-150 hover:bg-danger"
                  >
                    <svg width="12" height="12" viewBox="0 0 12 12" fill="currentColor" aria-hidden>
                      <rect x="2" y="2" width="8" height="8" rx="1.5" />
                    </svg>
                  </button>
                ) : (
                  <button
                    type="button"
                    onClick={(e) => {
                      if (hold.current?.fired) {
                        hold.current = null;
                        return;
                      }
                      void submit(e.metaKey || e.ctrlKey);
                    }}
                    onPointerDown={holdStart}
                    onPointerUp={holdEnd}
                    onPointerCancel={holdEnd}
                    onPointerLeave={holdEnd}
                    onContextMenu={(e) => running && e.preventDefault()}
                    disabled={busy || !machineOnline || (!hasText && !queueHeld)}
                    aria-label={
                      running ? (queuing ? "Queue message" : "Steer message") : queueHeld && !hasText ? "Resume thread" : "Send"
                    }
                    title={
                      running
                        ? approvalWaiting
                          ? "Send to redirect the agent"
                          : `Click to ${queuing ? "queue" : "steer"}, ${MOD}-click or hold to ${queuing ? "steer" : "queue"}`
                        : queueHeld && !hasText
                          ? "Send the queued messages"
                          : `Send (${sendKey}) · Shift+Enter for a new line`
                    }
                    className={sendControl}
                  >
                    {busy ? (
                      <span className="size-3.5 animate-spin rounded-full border-2 border-current border-t-transparent motion-reduce:animate-none" aria-hidden />
                    ) : running ? (
                      queuing ? (
                        <ListPlus className="size-4" />
                      ) : (
                        <CornerUpRight className="size-4" />
                      )
                    ) : (
                      <ArrowUp className="size-4.5" aria-hidden />
                    )}
                  </button>
                )}
              </div>
            </div>
          </div>
          {renderContext?.(meter)}
        </>
      )}
      {(error || loggedOut) && (
        <p className={cn("px-3 pt-2 text-[12px] wrap-anywhere text-danger", launcher && "agent-launcher mt-2 rounded-xl pb-2")} role="alert">
          {error ?? `${info!.name} isn't logged in on this machine. Use "Log in" on the machine.`}
        </p>
      )}
    </div>
  );
}

/** A footer control: one height, padding, weight and icon size for every chip (T3's `ComposerControl`). */
const CONTROL =
  "inline-flex h-7 shrink-0 items-center gap-1.5 rounded-md px-2 text-[12px] font-medium outline-none transition-colors hover:bg-fg/[0.06] hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/60";

const sendControl =
  "grid size-8 shrink-0 place-items-center rounded-full bg-fg text-bg transition-[scale,background-color] duration-150 enabled:hover:bg-fg/90 enabled:active:scale-[0.97] disabled:bg-fg/[0.09] disabled:text-muted motion-reduce:transition-none";

const MOD = typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.platform) ? "⌘" : "Ctrl";
