/**
 * Signing a provider in on a machine without showing its terminal (docs/code/agents.md, "Logging
 * providers in"): the provider's own login runs in a terminal on the machine, and the card reads
 * the link (and Codex's one-time code) from what it prints, then types back the code Claude's page
 * gives. The login completes through the provider's own flow and its credential stays on the
 * machine: roll never sees it, only the one-time code the person pastes into that terminal.
 */

import type { ProviderInfo } from "./agents-api";

/** The command a machine runs to sign `p` in: a plain login, never Claude Code's full-screen first run. */
export function signInCommand(p: Pick<ProviderInfo, "id">, sandbox = false): string {
  // `claude auth login` prints its link and asks for the code, without the theme picker and
  // onboarding `claude /login` opens with on a fresh machine.
  if (p.id === "claude") return "claude auth login";
  // A sandbox has no browser to come back to: the device code works from any browser.
  if (p.id === "codex") return sandbox ? "codex login --device-auth" : "codex login";
  if (p.id.startsWith("acp:")) return `${p.id.slice(4)} auth login`;
  return `${p.id} login`;
}

/** What a login has printed so far, as a person needs it. */
export interface LoginView {
  /** The page to sign in on. */
  url: string | null;
  /** A one-time code to enter on that page (Codex's device code). */
  code: string | null;
  /** The login waits for a code from the page to be pasted back (Claude). */
  wantsCode: boolean;
  /** Why it failed, in the provider's words, when it says so. */
  error: string | null;
}

/** Terminal output as text: escapes dropped (a hyperlink keeps its visible text), carriage returns as line breaks. */
export function plainText(raw: string): string {
  return (
    raw
      // OSC (hyperlinks, titles), ended by BEL or ST.
      .replace(/\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)/g, "")
      // CSI (colours, cursor moves).
      .replace(/\x1b\[[0-9;?]*[ -/]*[@-~]/g, "")
      // Any other two-byte escape.
      .replace(/\x1b[@-Z\\-_]/g, "")
      .replace(/\r\n/g, "\n")
      .replace(/\r/g, "\n")
  );
}

const URL_RE = /https:\/\/[^\s"'<>]+/g;

/** Reads a login's output (raw, escapes and all). Unknown providers get the first link they print. */
export function readLogin(provider: string, raw: string): LoginView {
  const text = plainText(raw);
  const urls = text.match(URL_RE) ?? [];
  const view: LoginView = { url: null, code: null, wantsCode: false, error: null };
  if (provider === "claude") {
    view.url = urls.find((u) => u.includes("/oauth/authorize")) ?? urls[0] ?? null;
    view.wantsCode = /paste code here/i.test(text);
    view.error = lastLine(text, /\b(error|failed|invalid|expired)\b/i);
  } else if (provider === "codex") {
    view.url = urls.find((u) => u.includes("auth.openai.com")) ?? urls[0] ?? null;
    view.code = text.match(/\b[A-Z0-9]{4}-[A-Z0-9]{4,6}\b/)?.[0] ?? null;
    view.error = lastLine(text, /\berror\b/i);
  } else {
    view.url = urls[0] ?? null;
    view.error = lastLine(text, /\b(error|failed)\b/i);
  }
  return view;
}

/** The last line matching `re`, trimmed and bounded. */
function lastLine(text: string, re: RegExp): string | null {
  const lines = text.split("\n").map((l) => l.trim()).filter((l) => l && re.test(l));
  const line = lines.at(-1);
  return line ? (line.length > 240 ? `${line.slice(0, 239)}…` : line) : null;
}

/** The last few lines a login printed: what a failure shows when the provider named no error. */
export function tail(raw: string, lines = 3): string {
  return plainText(raw)
    .split("\n")
    .map((l) => l.trimEnd())
    .filter((l) => l.trim())
    .slice(-lines)
    .join("\n");
}
