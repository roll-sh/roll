/**
 * The right-click menu: Electron shows none of its own, so text in the app couldn't be copied,
 * pasted or spell-checked with the mouse. A page that has its own menu there (the canvas, the
 * terminals) prevents the event, and this never runs. Pure: the actions are passed in.
 */
import type { ContextMenuParams, MenuItemConstructorOptions } from "electron";

export interface ContextActions {
  copyText(text: string): void;
  openExternal(url: string): void;
  replaceMisspelling(word: string): void;
  learnWord(word: string): void;
}

type Params = Pick<ContextMenuParams, "linkURL" | "selectionText" | "isEditable" | "editFlags" | "misspelledWord" | "dictionarySuggestions">;

export function contextMenu(p: Params, a: ContextActions): MenuItemConstructorOptions[] {
  const groups: MenuItemConstructorOptions[][] = [];
  if (p.isEditable && p.misspelledWord) {
    groups.push([
      ...p.dictionarySuggestions.slice(0, 5).map((word) => ({ label: word, click: () => a.replaceMisspelling(word) })),
      { label: "Add to dictionary", click: () => a.learnWord(p.misspelledWord) },
    ]);
  }
  if (/^https?:/i.test(p.linkURL)) {
    groups.push([
      { label: "Copy link", click: () => a.copyText(p.linkURL) },
      { label: "Open link in browser", click: () => a.openExternal(p.linkURL) },
    ]);
  }
  if (p.isEditable) {
    groups.push([
      { role: "cut", enabled: p.editFlags.canCut },
      { role: "copy", enabled: p.editFlags.canCopy },
      { role: "paste", enabled: p.editFlags.canPaste },
      { role: "selectAll", enabled: p.editFlags.canSelectAll },
    ]);
  } else if (p.selectionText.trim()) groups.push([{ role: "copy" }]);
  return groups.flatMap((g, i) => (i ? [{ type: "separator" as const }, ...g] : g));
}
