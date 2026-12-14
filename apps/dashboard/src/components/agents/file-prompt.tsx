import { closeHistory, history, redo, undo } from "prosemirror-history";
import { Schema, type Node } from "prosemirror-model";
import { EditorState, TextSelection, type Transaction } from "prosemirror-state";
import { EditorView } from "prosemirror-view";
import { useLayoutEffect, useRef, useState, type KeyboardEventHandler, type RefObject } from "react";
import { createPortal } from "react-dom";
import { appendDraft, placedFiles, type ComposeDraft } from "@/lib/agents-compose";
import { fileName, FileReference, type DraftFile, type PlacedFile } from "./attachments";

/** Plain prompts use the native textarea. Once a file is inserted, each reference
 * behaves like one character for selection, deletion, line wrapping and undo. */
export type PromptDraft = string | EditorState;

const schema = new Schema({
  nodes: {
    doc: { content: "(text | file)*", marks: "", whitespace: "pre" },
    text: { inline: true },
    file: {
      inline: true,
      selectable: false,
      attrs: { id: {}, file: {} },
      leafText: (node) => fileName(node.attrs.file),
      // Copy as a filename. Only an actual paste/drop of a File can create a new attachment.
      toDOM: (node) => ["span", fileName(node.attrs.file)],
    },
  },
});

// Native File objects have no enumerable fields. Give even identical files distinct identities.
let nextId = 0;
const fileNode = (file: DraftFile) => schema.nodes.file.create({ id: ++nextId, file });

export function readPrompt(draft: PromptDraft, { trim = false } = {}): { text: string; files: PlacedFile[] } {
  const files: PlacedFile[] = [];
  if (typeof draft === "string") return { text: trim ? draft.trim() : draft, files };
  let text = "";
  draft.doc.forEach((node, _, index) => {
    if (!node.isText) {
      files.push({ at: text.length, file: node.attrs.file });
      return;
    }
    // Trim only the outer edges of the whole prompt. In "See [file]" the space is internal.
    let part = node.text!;
    if (trim && index === 0) part = part.trimStart();
    if (trim && index === draft.doc.childCount - 1) part = part.trimEnd();
    text += part;
  });
  return { text, files };
}

function editor(text: string, files: PlacedFile[], start = text.length + files.length, end = start) {
  const nodes: Node[] = [];
  let from = 0;
  for (const { file, at } of files) {
    if (at > from) nodes.push(schema.text(text.slice(from, at)));
    nodes.push(fileNode(file));
    from = at;
  }
  if (text.length > from) nodes.push(schema.text(text.slice(from)));
  const doc = schema.nodes.doc.create(null, nodes);
  return EditorState.create({ doc, selection: TextSelection.create(doc, start, end), plugins: [history({ depth: 50 })] });
}

/** Queue editing and Edit from here use the same positions as a freshly pasted file. */
export function restorePrompt({ text, attachments }: ComposeDraft, before: PromptDraft = ""): PromptDraft {
  const prior = readPrompt(before);
  const prefix = prior.files.length ? prior.text + "\n\n" : appendDraft(prior.text, "");
  const files = placedFiles(text, attachments).map(({ file, at }) => ({ file, at: prefix.length + at }));
  const joined = prefix + text;
  return prior.files.length || files.length ? editor(joined, [...prior.files, ...files]) : joined;
}

// A fast paste can arrive before selectionchange, for example immediately after
// Select All. Use the live range while focused and the saved selection for a file picker.
function atSelection(state: EditorState, view: EditorView | null) {
  if (!view?.hasFocus()) return state;
  const selection = view.dom.ownerDocument.getSelection();
  if (!selection?.rangeCount) return state;
  const range = selection.getRangeAt(0);
  if (!view.dom.contains(range.commonAncestorContainer)) return state;
  const from = view.posAtDOM(range.startContainer, range.startOffset);
  const to = view.posAtDOM(range.endContainer, range.endOffset);
  if (state.selection.from === from && state.selection.to === to) return state;
  return state.apply(state.tr.setSelection(TextSelection.create(state.doc, from, to)));
}

export function insertFiles(draft: PromptDraft, field: HTMLElement | null, view: EditorView | null, files: File[]) {
  const area = field instanceof HTMLTextAreaElement ? field : null;
  const state = typeof draft === "string" ? editor(draft, [], area?.selectionStart, area?.selectionEnd) : atSelection(draft, view);
  const { from, to } = state.selection;
  const tr = state.tr.replaceWith(from, to, files.map(fileNode));
  return fileEdit(state, tr.setSelection(TextSelection.create(tr.doc, from + files.length)));
}

export function removeReference(draft: PromptDraft, pos: number) {
  return typeof draft === "string" ? draft : fileEdit(draft, draft.tr.delete(pos, pos + 1));
}

// Keep the paste separate from typing on either side, even within the usual undo delay.
function fileEdit(state: EditorState, tr: Transaction) {
  const next = state.apply(closeHistory(tr));
  return next.apply(closeHistory(next.tr));
}

function keys(view: EditorView, e: KeyboardEvent) {
  if (e.isComposing || e.keyCode === 229) return false;
  const { state, dispatch } = view;
  const { $head, empty } = state.selection;
  if (e.metaKey || e.ctrlKey) {
    const key = e.key.toLowerCase();
    if (key === "z") return (e.shiftKey ? redo : undo)(state, dispatch);
    if (key === "y") return redo(state, dispatch);
  }
  // The composer's capture handler already handled Enter when it means 'send'.
  if (e.key === "Enter") {
    dispatch(state.tr.insertText("\n").scrollIntoView());
    return true;
  }
  const back = e.key === "Backspace";
  if (empty && (back || e.key === "Delete") && (back ? $head.nodeBefore : $head.nodeAfter)?.type === schema.nodes.file) {
    const at = $head.pos - Number(back);
    // Holding Backspace to clear a prompt stops at a file.
    if (!e.repeat) {
      dispatch(closeHistory(state.tr).delete(at, at + 1));
      dispatch(closeHistory(view.state.tr));
    }
    return true;
  }
  return false;
}

type Mount = { id: number; file: DraftFile; dom: HTMLElement; position: () => number | undefined };

/** The editor owns the text DOM and selection. React renders the same small file
 * labels as the transcript into its uneditable leaves. */
export function FilePrompt({
  state,
  view,
  onChange,
  onRemove,
  area,
  disabled,
  className,
  placeholder,
  onKeyDown,
}: {
  state: EditorState;
  view: RefObject<EditorView | null>;
  onChange: (state: EditorState, changed: boolean) => void;
  onRemove: (position: number) => void;
  area: RefObject<HTMLElement | null>;
  disabled: boolean;
  className: string;
  placeholder: string;
  onKeyDown: KeyboardEventHandler<HTMLElement>;
}) {
  const element = useRef<HTMLDivElement>(null);
  const [mounts, setMounts] = useState<Mount[]>([]);
  useLayoutEffect(() => {
    const root = element.current!;
    const editor = new EditorView({ mount: root }, {
      state,
      editable: () => !disabled,
      nodeViews: {
        file(node, _view, position) {
          const dom = document.createElement("span");
          dom.dataset.fileRef = "";
          const { id, file } = node.attrs;
          setMounts((prev) => [...prev, { id, file, dom, position }]);
          return {
            dom,
            stopEvent: (e) => e.target instanceof Element && !!e.target.closest("button"),
            destroy: () => setMounts((prev) => prev.filter((m) => m.dom !== dom)),
          };
        },
      },
      handleKeyDown: keys,
      handleDOMEvents: {
        paste(view, event) {
          const plain = event.clipboardData?.getData("text/plain");
          if (!plain || !view.editable) return false;
          event.preventDefault();
          view.dispatch(closeHistory(view.state.tr).insertText(plain.replace(/\r\n?/g, "\n")).scrollIntoView());
          return true;
        },
      },
      dispatchTransaction(this: EditorView, tr) {
        const next = this.state.apply(tr);
        this.updateState(next);
        onChange(next, tr.docChanged);
      },
    });
    view.current = editor;
    area.current = root;
    editor.focus();
    return () => {
      editor.destroy();
      view.current = null;
      if (area.current === root) area.current = null;
    };
  }, [area, view, onChange]);

  useLayoutEffect(() => {
    const editor = view.current!;
    if (editor.state !== state || editor.editable === disabled) {
      editor.setProps({ state, editable: () => !disabled });
    }
  }, [state, disabled]);
  // The labels take up space only once React has filled the editor's inline nodes.
  useLayoutEffect(() => {
    const editor = view.current!;
    if (editor.hasFocus() && editor.dom.scrollHeight > editor.dom.clientHeight) {
      editor.dispatch(editor.state.tr.scrollIntoView());
    }
  }, [mounts]);
  return (
    <>
      <div
        ref={element}
        role="textbox"
        tabIndex={disabled ? -1 : 0}
        aria-label="Message"
        aria-multiline
        aria-readonly={disabled}
        data-placeholder={state.doc.content.size === 0 ? placeholder : undefined}
        onKeyDownCapture={onKeyDown}
        className={`agent-file-prompt relative overflow-y-auto overscroll-contain wrap-anywhere whitespace-break-spaces ${className}`}
      />
      {mounts.map(({ dom, id, file, position }) =>
        createPortal(<FileReference file={file} disabled={disabled} remove={() => {
          const at = position();
          if (at !== undefined) onRemove(at);
        }} />, dom, id)
      )}
    </>
  );
}
