/** The commands on a machine (terminals on no thread or project), as its card's row and list say them. */

import type { Terminal } from "./agents-api";

/** What a shell only prepares or marks with, before the command it was started for. */
const PREAMBLE = /^(?:echo|printf|cd|set|export|source|\.|true|:|trap|umask|ulimit)(?:\s|$)|^\w+=\S*$/;

/** `bash -c 'cd app && cargo test'` → `cargo test`: what it runs, without the shell around it. */
export function commandName(title: string): string {
  let text = title.trim();
  const shell = /^(?:\S*\/)?(?:env\s+)?(?:\S*\/)?(?:ba|z|da)?sh\s+(?:-\w+\s+)*-\w*c\s+([\s\S]+)$/.exec(text);
  if (shell) {
    text = shell[1].trim();
    const quote = text[0];
    if (quote === "'" || quote === '"') text = text.slice(1, text.endsWith(quote) && text.length > 1 ? -1 : undefined);
  }
  // Its steps, as written; quotes can hold a separator, so what's cut off is only ever a whole preamble.
  const steps = text.split(/\s*(?:&&|;|\n)\s*/).filter(Boolean);
  const from = steps.findIndex((s) => !PREAMBLE.test(s));
  const said = from > 0 ? text.slice(text.indexOf(steps[from])) : text;
  return said.replace(/\s+/g, " ").trim() || title.trim();
}

/** A shell somebody opened, waiting for what they type: open, not at work. */
const isShell = (t: Terminal) => /^-?(?:\S*\/)?(?:ba|z|da|fi)?sh$|^pwsh$/.test(t.title.trim());

export type CommandTone = "running" | "open" | "failed" | "ended";

/** `up`: its machine is; on one that's asleep nothing runs until it wakes. */
export function commandTone(t: Terminal, up = true): CommandTone {
  if (t.status !== "exited") return up && !isShell(t) ? "running" : "open";
  return t.exit_code ? "failed" : "ended";
}

/** How it stands, in a word or two. */
export function commandState(t: Terminal, up = true): string {
  if (t.status !== "exited") return !up ? "paused" : isShell(t) ? "open" : "running";
  return t.exit_code === null ? "ended" : t.exit_code === 0 ? "done" : `exit ${t.exit_code}`;
}

/** The commands still running first, then the newest. */
export function commandOrder(terminals: readonly Terminal[]): Terminal[] {
  const at = (t: Terminal) => Number(commandTone(t) !== "running");
  return [...terminals].sort((a, b) => at(a) - at(b) || b.created_at - a.created_at);
}
