import { describe, expect, it, vi } from "vitest";
import { contextMenu } from "./context-menu.ts";

const flags = { canUndo: true, canRedo: true, canCut: true, canCopy: true, canPaste: true, canDelete: true, canSelectAll: true, canEditRichly: false };
const at = (p: Partial<Parameters<typeof contextMenu>[0]>) => ({ linkURL: "", selectionText: "", isEditable: false, editFlags: flags, misspelledWord: "", dictionarySuggestions: [], ...p });
const actions = () => ({ copyText: vi.fn(), openExternal: vi.fn(), replaceMisspelling: vi.fn(), learnWord: vi.fn() });
const names = (items: ReturnType<typeof contextMenu>) => items.map((i) => i.label ?? i.role ?? i.type);

describe("the right-click menu", () => {
  it("has nothing for a bare page, copy for a selection, editing for a field", () => {
    expect(contextMenu(at({}), actions())).toEqual([]);
    expect(names(contextMenu(at({ selectionText: "roll" }), actions()))).toEqual(["copy"]);
    expect(names(contextMenu(at({ isEditable: true }), actions()))).toEqual(["cut", "copy", "paste", "selectAll"]);
  });

  it("offers spelling in a field and a web link's address, never another scheme's", () => {
    const a = actions();
    const spelling = contextMenu(at({ isEditable: true, misspelledWord: "deplpy", dictionarySuggestions: ["deploy"] }), a);
    expect(names(spelling).slice(0, 3)).toEqual(["deploy", "Add to dictionary", "separator"]);
    (spelling[0].click as () => void)();
    expect(a.replaceMisspelling).toHaveBeenCalledWith("deploy");
    const link = contextMenu(at({ linkURL: "https://roll.sh/ada/site" }), a);
    expect(names(link)).toEqual(["Copy link", "Open link in browser"]);
    expect(contextMenu(at({ linkURL: "javascript:alert(1)" }), a)).toEqual([]);
  });
});
