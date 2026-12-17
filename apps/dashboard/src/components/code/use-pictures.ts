import { useEffect, useReducer, useRef, useState, type ClipboardEvent, type DragEvent, type RefObject } from "react";
import { inFlight, refusal, uploadPicture, uploadingText } from "@/lib/comment-pictures";

/** A comment box's pictures: what its textarea binds and what its frame shows. */
export interface Pictures {
  onPaste: (e: ClipboardEvent<HTMLTextAreaElement>) => void;
  onDrop: (e: DragEvent<HTMLTextAreaElement>) => void;
  onDragOver: (e: DragEvent<HTMLTextAreaElement>) => void;
  /** Files picked with the box's button. */
  add: (files: Iterable<File>) => void;
  /** Why the last one didn't go (shown until the next try). */
  note: string | null;
}

let counter = 0;
// Uploads outlive the box that started them (a review box goes while its Preview shows): each one
// that ended waits here, by its placeholder, for a box holding that placeholder to take it (its
// markdown, or "" when it failed).
const ended = new Map<string, string>();
const boxes = new Set<() => void>();

/** `text` with the ended uploads' placeholders it holds taken out: their markdown, or nothing. */
function settle(text: string): string {
  let out = text;
  for (const [holder, markdown] of ended) {
    if (!out.includes(holder)) continue;
    // A function, so a `$` in a file's name is only a character.
    out = markdown ? out.replace(holder, () => markdown) : out.replace(`${holder}\n`, "").replace(holder, "");
    ended.delete(holder);
  }
  return out;
}

/**
 * Pictures pasted, dropped or picked into a comment box (GitHub's): each goes up to `repo` while
 * the text holds GitHub's "Uploading…" line at the caret, which its `![name](url)` then takes the
 * place of (or nothing, when it failed; the note says why). Typing goes on meanwhile; sending waits
 * (`uploading` in lib/comment-pictures.ts).
 */
export function usePictures(repo: string, value: string, onValue: (v: string) => void, ref: RefObject<HTMLTextAreaElement | null>): Pictures {
  const [note, setNote] = useState<string | null>(null);
  const [, wake] = useReducer((n: number) => n + 1, 0);
  // What the box holds by now (the person kept typing since the last render).
  const latest = useRef(value);
  latest.current = value;
  const put = (v: string) => {
    latest.current = v;
    onValue(v);
  };

  useEffect(() => {
    boxes.add(wake);
    return () => void boxes.delete(wake);
  }, []);
  // An upload that ended (here, or in this box before it was shown again): its place taken.
  useEffect(() => {
    const settled = settle(value);
    if (settled !== value) put(settled);
  });

  const add = (files: Iterable<File>) => {
    setNote(null);
    // At the caret, each on a line of its own, in the order they came.
    let at = ref.current?.selectionEnd ?? latest.current.length;
    for (const file of files) {
      const why = refusal(file);
      if (why) {
        setNote(why);
        continue;
      }
      const holder = uploadingText(file.name, ++counter);
      const text = latest.current;
      const before = text.slice(0, at);
      const line = `${before && !before.endsWith("\n") ? "\n" : ""}${holder}\n`;
      put(before + line + text.slice(at));
      at += line.length;
      inFlight.add(holder);
      uploadPicture(repo, file)
        .then(
          (p) => ended.set(holder, p.markdown),
          (e: unknown) => {
            ended.set(holder, "");
            setNote(`${file.name || "The picture"} didn't upload: ${e instanceof Error ? e.message : String(e)}`);
          },
        )
        .finally(() => {
          inFlight.delete(holder);
          boxes.forEach((b) => b());
        });
    }
    const caret = at;
    requestAnimationFrame(() => ref.current?.setSelectionRange(caret, caret));
  };

  const pictures = (items: DataTransferItemList | undefined) =>
    [...(items ?? [])].filter((i) => i.kind === "file" && i.type.startsWith("image/")).map((i) => i.getAsFile()).filter((f): f is File => !!f);

  return {
    add,
    note,
    onPaste: (e) => {
      const files = pictures(e.clipboardData?.items);
      if (!files.length) return;
      e.preventDefault();
      add(files);
    },
    onDragOver: (e) => {
      if ([...(e.dataTransfer?.types ?? [])].includes("Files")) e.preventDefault();
    },
    onDrop: (e) => {
      const files = [...(e.dataTransfer?.files ?? [])];
      if (!files.length) return;
      e.preventDefault();
      add(files);
    },
  };
}
