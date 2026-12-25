import { File, FileArchive, FileText, Film, Folder, Image, Music, Table2, type LucideIcon } from "lucide-react";
import type { FileKind } from "@/lib/storage-api";
import type { Item } from "./shelf";

const signs: Record<FileKind, LucideIcon> = { picture: Image, video: Film, sound: Music, document: FileText, data: Table2, archive: FileArchive, other: File };
const words: Record<FileKind, string> = { picture: "Picture", video: "Video", sound: "Sound", document: "Document", data: "Data", archive: "Archive", other: "File" };
/** The server's own list (`s3-store/src/kinds.rs`), so what's found by a kind looks like it. */
export const ENDINGS = {
  picture: "png jpg jpeg webp avif gif svg tif tiff heic ico bmp",
  video: "mp4 mov webm mkv avi m4v",
  sound: "mp3 wav ogg flac m4a",
  document: "pdf txt md doc docx html rtf odt ppt pptx",
  data: "csv tsv json jsonl ndjson parquet xml xls xlsx yaml yml sql avro",
  archive: "zip gz tgz tar zst bz2 7z rar",
};
const endings: Partial<Record<string, FileKind>> = {};
for (const [kind, all] of Object.entries(ENDINGS)) for (const end of all.split(" ")) endings[end] = kind as FileKind;

export const endOf = (name: string) => (name.lastIndexOf(".") > 0 ? name.slice(name.lastIndexOf(".") + 1).toLowerCase() : "");
/** By what it was stored as, and by its name where that says nothing. */
export function kindOf({ name, type }: Pick<Item, "name" | "type">): FileKind {
  const t = type ?? "";
  if (t.startsWith("image/")) return "picture";
  if (t.startsWith("video/")) return "video";
  if (t.startsWith("audio/")) return "sound";
  return endings[endOf(name)] ?? (t.startsWith("text/") ? "document" : "other");
}
export const kindWord = (i: Pick<Item, "name" | "type">) => words[kindOf(i)];

export function Sign({ of }: { of: Item }) {
  const Icon = of.dir ? Folder : signs[kindOf(of)];
  return <Icon className="bx-sign" data-dir={of.dir || undefined} />;
}
/** What was looked for, marked in a name or a path. */
export function Marked({ text, find, from = 0, to = text.length }: { text: string; find: string; from?: number; to?: number }) {
  const at = find ? text.toLowerCase().indexOf(find.toLowerCase()) : -1;
  const [a, b] = [Math.max(at, from), Math.min(at + find.length, to)];
  if (at < 0 || a >= b) return text.slice(from, to);
  return (
    <>
      {text.slice(from, a)}
      <mark>{text.slice(a, b)}</mark>
      {text.slice(b, to)}
    </>
  );
}
/** A name whose end is always there: what tells `-cut-1.mp4` from `-cut-2.mp4`. */
export function Name({ text, find }: { text: string; find: string }) {
  const cut = Math.max(0, text.length - 11);
  return (
    <span className="bx-cut" title={text}>
      <span>
        <Marked text={text} find={find} to={cut} />
      </span>
      <span>
        <Marked text={text} find={find} from={cut} />
      </span>
    </span>
  );
}
