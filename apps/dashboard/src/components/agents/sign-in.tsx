/**
 * Signing a provider in on a machine, in the card (lib/agents-login.ts): the provider's own login
 * runs in a terminal nobody has to look at, the card shows its link (and Codex's one-time code),
 * takes the code Claude's page gives and types it back. The terminal is still there behind "Show
 * terminal" when something goes wrong. Started from the machine card, the launcher or machine
 * settings: one sign-in per machine and provider, shown wherever its panel is.
 */

import { Check, ClipboardCopy, ExternalLink, LogIn, SquareTerminal, X } from "lucide-react";
import { useMemo, useState, useSyncExternalStore } from "react";
import type { AgentsClient } from "@/lib/agents-client";
import type { Machine, ProviderInfo } from "@/lib/agents-api";
import { readLogin, signInCommand, tail } from "@/lib/agents-login";
import { input, primary } from "../ui";
import { ProviderLogo } from "./provider-logo";
import { copyPlain } from "@/lib/clipboard";

type Phase = "starting" | "open" | "sent" | "done" | "failed";

export interface SignIn {
  key: string;
  machine: string;
  provider: { id: string; name: string };
  terminal: string | null;
  /** What the login printed (raw, the tail kept). */
  raw: string;
  phase: Phase;
  error: string | null;
  /** The person asked to see its terminal on the canvas. */
  shown: boolean;
}

const KEEP = 64 * 1024;
const DONE_MS = 2500;
const signIns = new Map<string, SignIn>();
const listeners = new Set<() => void>();
let snapshot: readonly SignIn[] = [];
const cleanups = new Map<string, () => void>();

function publish() {
  snapshot = [...signIns.values()];
  for (const l of listeners) l();
}

function update(key: string, change: Partial<SignIn>) {
  const s = signIns.get(key);
  if (!s) return;
  const next = { ...s, ...change };
  signIns.set(key, next);
  publish();
  // A clean finish shows for a moment, then the sign-in (and its terminal's hiding) goes, whether
  // or not a card is showing it.
  if (next.phase === "done" && s.phase !== "done") setTimeout(() => signIns.get(key) === next && forget(key), DONE_MS);
}

function forget(key: string) {
  cleanups.get(key)?.();
  cleanups.delete(key);
  if (signIns.delete(key)) publish();
}

/** Forgets every sign-in (a test's next case starts with none). */
export function resetSignIns() {
  for (const key of [...signIns.keys()]) forget(key);
}

const subscribe = (fn: () => void) => {
  listeners.add(fn);
  return () => void listeners.delete(fn);
};

/** Every sign-in under way (or just ended). */
export function useSignIns(): readonly SignIn[] {
  return useSyncExternalStore(subscribe, () => snapshot, () => snapshot);
}

/** The terminals the canvas leaves out: sign-ins nobody asked to see. */
export function useSignInTerminals(): ReadonlySet<string> {
  // Keyed by the ids, so output arriving (a new snapshot) doesn't redraw the canvas.
  const ids = useSignIns()
    .flatMap((s) => (s.terminal && !s.shown ? [s.terminal] : []))
    .join(" ");
  return useMemo(() => new Set(ids ? ids.split(" ") : []), [ids]);
}

const keyOf = (machine: string, provider: string) => `${machine}:${provider}`;

function decode(b64: string): Uint8Array {
  try {
    const bin = atob(b64);
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
  } catch {
    return new Uint8Array();
  }
}

function encode(text: string): string {
  let bin = "";
  for (const b of new TextEncoder().encode(text)) bin += String.fromCharCode(b);
  return btoa(bin);
}

/** Starts signing `p` in on `machine` (or keeps the one already under way). */
export async function startSignIn(client: AgentsClient, machine: Machine, p: Pick<ProviderInfo, "id" | "name">) {
  const key = keyOf(machine.id, p.id);
  const was = signIns.get(key);
  if (was && (was.phase === "starting" || was.phase === "open" || was.phase === "sent")) return;
  forget(key);
  signIns.set(key, { key, machine: machine.id, provider: { id: p.id, name: p.name }, terminal: null, raw: "", phase: "starting", error: null, shown: false });
  publish();
  let id: string;
  try {
    const r = await client.run<{ type: "created"; id: string }>(machine.id, { type: "terminal.open", command: signInCommand(p, !!machine.sandbox), cols: 100, rows: 26 }, "created");
    id = r.id;
  } catch (e) {
    update(key, { phase: "failed", error: e instanceof Error ? e.message : String(e) });
    return;
  }
  if (!signIns.has(key)) {
    // Cancelled while it opened.
    client.run(machine.id, { type: "terminal.close", terminal: id }).catch(() => {});
    return;
  }
  const text = new TextDecoder();
  const take = (b64: string) => {
    const s = signIns.get(key);
    if (!s) return;
    let raw = s.raw + text.decode(decode(b64), { stream: true });
    if (raw.length > KEEP) raw = raw.slice(-KEEP);
    const view = readLogin(p.id, raw);
    update(key, { raw, phase: s.phase === "starting" && (view.url || view.code) ? "open" : s.phase });
  };
  const sub = client.onTerminal(id, take);
  for (const b of sub.backlog) take(b);
  // How it ended: the terminal's record (a clean exit is a sign-in; the daemon checks its providers then).
  const offData = client.subscribe(() => {
    const s = signIns.get(key);
    if (!s) return;
    const rec = client.data.terminals.get(id)?.value;
    const provider = client.data.machines.get(machine.id)?.value.info?.providers.find((x) => x.id === p.id);
    if (provider && provider.auth !== "missing" && s.phase !== "done" && s.phase !== "starting") {
      update(key, { phase: "done", error: null });
      return;
    }
    if (!rec || rec.status !== "exited" || s.phase === "done" || s.phase === "failed") return;
    if (rec.exit_code === 0) update(key, { phase: "done", error: null });
    else update(key, { phase: "failed", error: readLogin(p.id, s.raw).error ?? (tail(s.raw) || `The login exited with ${rec.exit_code ?? "an error"}.`) });
  });
  cleanups.set(key, () => {
    sub.off();
    offData();
  });
  update(key, { terminal: id });
}

/** Types the code Claude's page gave into the login. */
export function sendCode(client: AgentsClient, s: SignIn, code: string) {
  if (!s.terminal) return Promise.resolve();
  update(s.key, { phase: "sent", error: null });
  return client.run(s.machine, { type: "terminal.input", terminal: s.terminal, data: encode(`${code.trim()}\r`) }).then(
    () => {},
    (e: Error) => update(s.key, { phase: "open", error: e.message }),
  );
}

/** Stops a sign-in: its terminal closes. */
export function cancelSignIn(client: AgentsClient, s: SignIn) {
  forget(s.key);
  if (s.terminal) client.run(s.machine, { type: "terminal.close", terminal: s.terminal }).catch(() => {});
}

/** The sign-in of `provider` on `machine`, if one is under way or just ended. */
export function useSignIn(machine: string, provider: string): SignIn | undefined {
  return useSignIns().find((s) => s.key === keyOf(machine, provider));
}

const quiet = "inline-flex items-center gap-1 text-[11.5px] text-muted underline-offset-2 hover:text-fg hover:underline";

/**
 * One sign-in's steps: open the provider's page (and, for Codex, the code to enter there), then
 * paste back what Claude's page shows. Ends on "Signed in", or on why not with a way to retry.
 */
export function SignInPanel({ s, client, focus }: { s: SignIn; client: AgentsClient; focus: (key: string) => void }) {
  const view = readLogin(s.provider.id, s.raw);
  const [code, setCode] = useState("");
  const [copied, setCopied] = useState(false);
  const showTerminal = () => {
    if (!s.terminal) return;
    update(s.key, { shown: true });
    focus(`x:${s.terminal}`);
  };
  const machine = client.data.machines.get(s.machine)?.value;
  const retry = () => {
    cancelSignIn(client, s);
    if (machine) void startSignIn(client, machine, s.provider);
  };

  return (
    <div data-nodrag role="group" aria-label={`Sign in to ${s.provider.name}`} className="space-y-2.5 rounded-lg border border-line-2 bg-panel px-3 py-2.5">
      <div className="flex items-center gap-2">
        <ProviderLogo provider={{ id: s.provider.id, name: s.provider.name }} className="size-4" />
        <span className="min-w-0 flex-1 truncate text-[12.5px] font-medium">Sign in to {s.provider.name}</span>
        {s.phase !== "done" && (
          <button type="button" aria-label="Cancel sign-in" title="Cancel" onClick={() => cancelSignIn(client, s)} className="grid size-5 place-items-center rounded-md text-subtle transition-colors hover:bg-fg/[0.06] hover:text-fg">
            <X className="size-3.5" />
          </button>
        )}
      </div>

      {s.phase === "starting" || (s.phase === "open" && !view.url && !view.code) ? (
        <p className="shimmer text-[12px] text-muted">Starting the sign-in on {machine?.name ?? "the machine"}…</p>
      ) : s.phase === "done" ? (
        <p role="status" className="flex items-center gap-1.5 text-[12px] text-ok">
          <Check className="size-3.5" /> Signed in. Agents on {machine?.name ?? "this machine"} can use {s.provider.name} now.
        </p>
      ) : s.phase === "failed" ? (
        <>
          <p role="alert" className="text-[12px] whitespace-pre-wrap text-danger">
            {s.error ?? "The sign-in didn't finish."}
          </p>
          {s.provider.id === "codex" && /device/i.test(s.error ?? "") && (
            <p className="text-[11.5px] text-muted">Codex's device sign-in has to be turned on first: ChatGPT, Settings, Security, then try again.</p>
          )}
          <div className="flex flex-wrap items-center gap-3">
            <button type="button" onClick={retry} className={primary}>
              <LogIn className="size-3.5" /> Try again
            </button>
            {s.terminal && (
              <button type="button" onClick={showTerminal} className={quiet}>
                <SquareTerminal className="size-3.5" /> Show terminal
              </button>
            )}
          </div>
        </>
      ) : (
        <>
          <ol className="space-y-2.5 text-[12px]">
            <li className="flex gap-2">
              <Step n={1} />
              <div className="min-w-0 flex-1 space-y-1.5">
                <p className="text-muted">{view.code ? "Open OpenAI's sign-in page and enter this code:" : `Sign in on ${s.provider.id === "claude" ? "Anthropic's" : s.provider.id === "codex" ? "OpenAI's" : `${s.provider.name}'s`} page.`}</p>
                {view.code && (
                  <div className="flex items-center gap-2">
                    <code className="rounded-md border border-line-2 bg-bg px-2 py-1 font-mono text-[14px] tracking-[0.08em] text-fg">{view.code}</code>
                    <button
                      type="button"
                      onClick={() => copyPlain(view.code!).then(() => setCopied(true), () => {})}
                      className={quiet}
                    >
                      {copied ? <Check className="size-3.5" /> : <ClipboardCopy className="size-3.5" />} {copied ? "Copied" : "Copy"}
                    </button>
                  </div>
                )}
                {view.url && (
                  <a href={view.url} target="_blank" rel="noopener noreferrer" className={`${primary} max-w-full`}>
                    <ExternalLink className="size-3.5" /> Open {s.provider.id === "codex" ? "OpenAI" : s.provider.id === "claude" ? "Anthropic" : s.provider.name} sign-in
                  </a>
                )}
              </div>
            </li>
            {s.provider.id === "codex" ? (
              <li className="flex gap-2">
                <Step n={2} />
                <p className="shimmer min-w-0 flex-1 text-muted">Waiting for you to finish on OpenAI's page…</p>
              </li>
            ) : view.wantsCode || s.provider.id === "claude" ? (
              <li className="flex gap-2">
                <Step n={2} />
                <form
                  className="min-w-0 flex-1 space-y-1.5"
                  onSubmit={(e) => {
                    e.preventDefault();
                    if (code.trim()) void sendCode(client, s, code).then(() => setCode(""));
                  }}
                >
                  <p className="text-muted">Paste the code the page shows{view.wantsCode ? "." : ", if it shows one."}</p>
                  <div className="flex gap-1.5">
                    <input
                      value={code}
                      onChange={(e) => setCode(e.target.value)}
                      placeholder="Code"
                      aria-label="Sign-in code"
                      autoComplete="off"
                      spellCheck={false}
                      disabled={s.phase === "sent"}
                      className={`${input} min-w-0 flex-1 font-mono text-[12px]`}
                    />
                    <button type="submit" disabled={!code.trim() || s.phase === "sent"} className={primary}>
                      {s.phase === "sent" ? <span className="shimmer">Checking…</span> : "Sign in"}
                    </button>
                  </div>
                  {s.error && (
                    <p role="alert" className="text-[11.5px] text-danger">
                      {s.error}
                    </p>
                  )}
                </form>
              </li>
            ) : null}
          </ol>
          <p className="text-[11px] text-subtle">
            Your login is kept on {machine?.name ?? "the machine"}, never by roll.{" "}
            {s.terminal && (
              <button type="button" onClick={showTerminal} className={quiet}>
                Show terminal
              </button>
            )}
          </p>
        </>
      )}
    </div>
  );
}

function Step({ n }: { n: number }) {
  return <span className="mt-px grid size-4 shrink-0 place-items-center rounded-full border border-line-3 font-mono text-[10px] text-subtle">{n}</span>;
}
