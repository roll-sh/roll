import { useRef, useState, type ClipboardEvent, type DragEvent, type RefObject } from "react";
import { refusal, uploadPicture, uploadingText } from "@/lib/comment-pictures";

/** A comment box's pictures: what its textarea binds and what its frame shows. */
export interface Pictures {
  onPaste: (e: ClipboardEvent<HTMLTextAreaElement>) => void;
  onDrop: (e: DragEvent<HTMLTextAreaElement>) => void;
  onDragOver: (e: DragEvent<HTMLTextAreaElement>) => void;
  /** Files picked with the box's button. */
  add: (files: Iterable<File>) => void;
  /** How many are going up now. */
  busy: number;
  /** Why the last one didn't go (shown until the next try). */
  note: string | null;
}

let counter = 0;

/**
 * Pictures pasted, dropped or picked into a comment box (GitHub's): each goes up to `repo` while
 * the text holds GitHub's "Uploading…" line at the caret, which its `![name](url)` then takes the
 * place of (or nothing, when it failed; the note says why). Typing goes on meanwhile.
 */
export function usePictures(repo: string, value: string, onValue: (v: string) => void, ref: RefObject<HTMLTextAreaElement | null>): Pictures {
  const [busy, setBusy] = useState(0);
  const [note, setNote] = useState<string | null>(null);
  // What the box holds by the time an upload ends (the person kept typing).
  const latest = useRef(value);
  latest.current = value;
  const put = (v: string) => {
    latest.current = v;
    onValue(v);
  };

  const add = (files: Iterable<File>) => {
    const list = [...files];
    if (!list.length) return;
    setNote(null);
    for (const file of list) {
      const why = refusal(file);
      if (why) {
        setNote(why);
        continue;
      }
      const holder = uploadingText(file.name, ++counter);
      // At the caret, on a line of its own.
      const text = latest.current;
      const at = ref.current?.selectionEnd ?? text.length;
      const before = text.slice(0, at);
      const lead = before && !before.endsWith("\n") ? "\n" : "";
      put(`${before}${lead}${holder}\n${text.slice(at)}`);
      setBusy((n) => n + 1);
      uploadPicture(repo, file).then(
        (p) => put(latest.current.replace(holder, p.markdown)),
        (e: unknown) => {
          put(latest.current.replace(`${holder}\n`, "").replace(holder, ""));
          setNote(`${file.name || "The picture"} didn't upload: ${e instanceof Error ? e.message : String(e)}`);
        },
      ).finally(() => setBusy((n) => n - 1));
    }
  };

  const pictures = (items: DataTransferItemList | undefined) => [...(items ?? [])].filter((i) => i.kind === "file" && i.type.startsWith("image/")).map((i) => i.getAsFile()).filter((f): f is File => !!f);

  return {
    add,
    busy,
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
