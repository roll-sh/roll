import type { KeyboardEvent } from "react";

/**
 * The key that opened something, still held, presses nothing in it: as `onKeyDown` of what appears with the keyboard
 * in it. Every dialog has it already (agents/ui/dialog.tsx). Typing goes on, a new line in a longer text too.
 */
export function unlessHeld(e: KeyboardEvent) {
  const at = e.target as Element;
  if (!e.repeat || !(e.key === "Enter" ? !at.closest("textarea, [contenteditable=true]") : e.key === " " && at.closest("button"))) return;
  e.preventDefault();
  e.stopPropagation();
}
