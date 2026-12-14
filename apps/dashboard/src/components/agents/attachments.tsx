import { ImageIcon, Paperclip, X } from "lucide-react";
import { Fragment, useEffect, useState } from "react";
import type { Attachment } from "@/lib/agents-api";
import { formatBytes } from "@/lib/roll-api";
import { cn } from "./ui";
import { DialogSheet, useKept } from "./ui/dialog";

/** A new File, or one already sent and brought back for editing. Keep the File until
 * submit so pasting, removing and sending in quick succession keep the user's order. */
export type DraftFile = File | Attachment;

const MAX_FILE = 5 * 1024 * 1024;
const MAX_TOTAL = 10 * 1024 * 1024;

function size(file: DraftFile) {
  if ("size" in file) return file.size;
  return (file.data.length / 4) * 3 - (file.data.endsWith("==") ? 2 : file.data.endsWith("=") ? 1 : 0);
}

function mime(file: DraftFile) {
  if ("mime" in file) return file.mime;
  if (file.type) return file.type;
  // Some clipboard sources supply a name but no media type.
  const ext = file.name.split(".").pop()?.toLowerCase();
  if (ext === "jpg" || ext === "jpeg") return "image/jpeg";
  if (ext && ["png", "gif", "webp"].includes(ext)) return `image/${ext}`;
  if (ext === "pdf") return "application/pdf";
  return "application/octet-stream";
}

export function fileName(file: DraftFile) {
  return file.name || (mime(file).startsWith("image/") ? "pasted.png" : "pasted file");
}

/** DataTransfer is readable only during the paste/drop. Some browsers expose files
 * through items alone, most expose the same files through both lists. */
export function transferredFiles(data: DataTransfer): File[] {
  if (data.files?.length) return Array.from(data.files);
  const files: File[] = [];
  for (const item of Array.from(data.items ?? [])) {
    const file = item.kind === "file" && item.getAsFile();
    if (file) files.push(file);
  }
  return files;
}

export function attachmentError(files: DraftFile[], acceptsFiles: boolean, acceptsImages: boolean) {
  if (files.length > 32) return "Attach up to 32 files at a time.";
  for (const file of files) {
    if (size(file) > MAX_FILE) return `${fileName(file)} is over 5 MB.`;
    if (!acceptsFiles) {
      if (!mime(file).startsWith("image/")) return "Update roll on this machine to attach files other than images.";
      if (!acceptsImages) return "Choose a model that accepts images.";
    }
  }
  if (files.reduce((sum, file) => sum + size(file), 0) > MAX_TOTAL) return "Attachments can total up to 10 MB per message.";
  return null;
}

function readAsAttachment(file: DraftFile): Promise<Attachment> {
  if ("data" in file) return Promise.resolve(file);
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = reader.onabort = () => reject(new Error(`Couldn't read ${fileName(file)}. Try attaching it again.`));
    reader.onload = () => {
      const url = String(reader.result);
      resolve({ name: fileName(file), mime: mime(file), data: url.slice(url.indexOf(",") + 1) });
    };
    reader.readAsDataURL(file);
  });
}

export function isPicture(file: DraftFile) {
  return mime(file).startsWith("image/") && size(file) > 0;
}

/** File positions refer to the text alone, even for adjacent or identically named files. */
export type PlacedFile = { file: DraftFile; at: number };

/** The saved text stays plain. Positions are measured in the submitted text. */
export async function encodeFiles(text: string, files: PlacedFile[]): Promise<Attachment[]> {
  return Promise.all(files.map(async ({ file, at }) => {
    const { name, mime, data } = await readAsAttachment(file);
    return { name, mime, data, ...(text ? { text_offset: at } : {}) };
  }));
}

export function FileReference({ file, remove, disabled }: { file: DraftFile; remove?: () => void; disabled?: boolean }) {
  const title = fileName(file);
  const picture = mime(file).startsWith("image/");
  const Icon = picture ? ImageIcon : Paperclip;
  return (
    <span
      className="group/file inline-flex max-w-[calc(100%-2px)] items-center gap-[0.22em] px-[0.14em] align-[-0.14em] leading-none font-medium tracking-[-0.015em] text-fg"
      title={size(file) ? `${title} · ${formatBytes(size(file))}` : title}
    >
      <Icon aria-hidden className={cn("size-[1em] shrink-0", remove && !isPicture(file) && "hidden pointer-coarse:block")} />
      {remove && !isPicture(file) && (
        <button
          type="button"
          aria-label={`Remove ${title}`}
          title={`Remove ${title}`}
          disabled={disabled}
          onMouseDown={(e) => e.preventDefault()}
          onClick={remove}
          className="grid size-[1.05em] shrink-0 place-items-center rounded hover:bg-fg/[0.08] focus-visible:ring-2 focus-visible:ring-accent/60 pointer-coarse:order-last pointer-coarse:size-5 pointer-coarse:bg-fg/[0.06]"
        >
          <Icon className="size-[1em] group-hover/file:hidden group-focus-within/file:hidden pointer-coarse:hidden" />
          <X className="hidden size-[1em] group-hover/file:block group-focus-within/file:block pointer-coarse:block" />
        </button>
      )}
      <bdi className="max-w-52 truncate">{title}</bdi>
    </span>
  );
}

export function PromptWithFiles({ text, files }: { text: string; files: PlacedFile[] }) {
  return (
    <>
      {files.map(({ file, at }, i) => (
        <Fragment key={i}>
          {text.slice(files[i - 1]?.at ?? 0, at)}
          <FileReference file={file} />
        </Fragment>
      ))}
      {text.slice(files.at(-1)?.at ?? 0)}
    </>
  );
}

export function PicturePreviews({
  files,
  remove,
  disabled,
  className,
}: {
  files: PlacedFile[];
  remove?: (index: number) => void;
  disabled?: boolean;
  className?: string;
}) {
  const [preview, setPreview] = useState<Preview | null>(null);
  const kept = useKept(preview);
  if (!files.some(({ file }) => isPicture(file))) return null;
  return (
    <>
      <ul aria-label="Attachments" className={cn("flex max-w-full items-center gap-2", className)}>
        {files.map(({ file }, i) => isPicture(file) && (
          <li key={`${i}-${fileName(file)}`} className="relative flex max-w-full shrink-0 items-center">
            <AttachmentItem file={file} remove={remove && (() => remove(i))} disabled={disabled} onPreview={setPreview} />
          </li>
        ))}
      </ul>
      {kept.value && (
        <DialogSheet
          open={kept.open}
          onExited={kept.onExited}
          onClose={() => setPreview(null)}
          label={kept.value.title}
          backdropClassName="fixed inset-0 z-[150] bg-(--scrim) backdrop-blur-md"
          viewportClassName="fixed inset-0 z-[150] grid place-items-center p-4"
          className="max-w-full min-w-0 overflow-hidden rounded-xl border border-line-2 bg-sheet shadow-sheet"
        >
          <div className="flex items-center gap-3 py-1.5 pr-1.5 pl-3.5 text-[13px] text-fg">
            <bdi className="min-w-0 flex-1 truncate font-medium">{kept.value.title}</bdi>
            <span className="shrink-0 text-muted">{formatBytes(kept.value.bytes)}</span>
            <button type="button" aria-label="Close preview" onClick={() => setPreview(null)} className="grid size-7 shrink-0 place-items-center rounded-lg text-muted hover:bg-fg/[0.06] hover:text-fg">
              <X className="size-4" />
            </button>
          </div>
          <img src={kept.value.src} alt={kept.value.title} className="mx-auto max-h-[calc(100dvh-5rem)] max-w-full object-contain" />
        </DialogSheet>
      )}
    </>
  );
}

type Preview = { title: string; bytes: number; src: string };

function AttachmentItem({ file, remove, disabled, onPreview }: {
  file: DraftFile;
  remove?: () => void;
  disabled?: boolean;
  onPreview: (preview: Preview) => void;
}) {
  const title = fileName(file);
  const label = `Remove ${title}`;
  const [failed, setFailed] = useState(false);
  const [objectURL, setObjectURL] = useState<string>();
  useEffect(() => {
    setFailed(false);
    if ("data" in file || !URL.createObjectURL) return;
    const url = URL.createObjectURL(file);
    setObjectURL(url);
    return () => URL.revokeObjectURL(url);
  }, [file]);
  const src = "data" in file ? `data:${file.mime};base64,${file.data}` : objectURL;
  return (
    <>
      {failed ? (
        <span title={title} className="grid size-16 place-items-center rounded-lg border border-line-2 bg-fg/[0.04] text-muted">
          <ImageIcon className="size-5" aria-label={title} />
        </span>
      ) : (
        <button type="button" aria-label={`Preview ${title}`} title={title} onClick={() => src && onPreview({ title, bytes: size(file), src })} className="cursor-zoom-in rounded-lg focus-visible:ring-2 focus-visible:ring-accent/60">
          <img src={src} alt={title} onError={() => setFailed(true)} draggable={false} className="size-16 rounded-lg border border-line-2 object-cover" />
        </button>
      )}
      {remove && (
        <button
          type="button"
          aria-label={label}
          title={label}
          onClick={remove}
          disabled={disabled}
          onMouseDown={(e) => e.preventDefault()}
          className="absolute top-1 right-1 grid size-6 place-items-center rounded-lg border border-white/15 bg-black/60 text-white backdrop-blur-md transition-colors hover:bg-black/80 focus-visible:ring-2 focus-visible:ring-accent motion-reduce:transition-none"
        >
          <X className="size-3.5" />
        </button>
      )}
    </>
  );
}
