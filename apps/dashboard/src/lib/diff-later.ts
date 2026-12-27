/**
 * What a large diff's page leaves for later (GitHub's commit page does the same): it's drawn whole
 * up to `DRAWN_WHOLE` rows, and past that its first files are, the others when they come near the
 * screen; and it's sent with its first files' patches, the browser reading the rest after it
 * (`components/code/diff-rest.ts`). Every file is there from the start, with its name, its counts
 * and as many rows as it will have.
 */

import type { FileDiff } from "./code-api";
import { FOLD_ROWS, patchRows, type PatchRows } from "./diff";
import { diffPrint } from "./diff-viewed";

/** A file's rows and its Viewed fingerprint, for one whose patch comes after the page. */
export type Later = PatchRows & { print: string };
export type DiffFile = FileDiff & { later?: Later };

/** Up to this many rows a diff is drawn whole: the browser's own find, selecting and printing see all
 *  of it. A folded file has none, and a file's header weighs four. */
export const DRAWN_WHOLE = 2_000;
/** The rows drawn at first of a larger one: a few screens. */
const DRAWN_FIRST = 300;
/** What a file draws before the browser says what's near (`useRowWindow`'s first blocks). */
const FILE_ROWS = 128;
const HEADER_ROWS = 4;

/** Up to this much patch text (characters) a diff is sent whole: it isn't worth a second read. */
const SENT_WHOLE = 256 * 1024;
/** What's sent of a larger one that isn't drawn whole. */
const SENT_FIRST = 100 * 1024;

const NONE: PatchRows = { unified: 0, split: 0, more: false };

/** A file's rows, whether its patch is here or comes later. */
export const fileRowCount = (f: DiffFile): PatchRows => f.later ?? (f.patch ? patchRows(f.patch) : NONE);

/** Whether a file starts folded: only its header, until it's opened. */
export const startsFolded = (f: DiffFile) => fileRowCount(f).unified > FOLD_ROWS;

/**
 * How much of a diff is drawn at once: `first`, how many of its files (all of them up to `DRAWN_WHOLE`
 * rows, else the first few), and `whole`, whether every row of them stays drawn wherever it scrolls.
 */
export function drawing(files: readonly DiffFile[]): { first: number; whole: boolean } {
  let [atFirst, all, first] = [0, 0, 0];
  for (const f of files) {
    const rows = startsFolded(f) ? 0 : fileRowCount(f).unified;
    if (atFirst < DRAWN_FIRST) first++;
    atFirst += HEADER_ROWS + Math.min(rows, FILE_ROWS);
    all += HEADER_ROWS + rows;
    if (atFirst > DRAWN_WHOLE) return { first, whole: false };
  }
  return { first: files.length, whole: all <= DRAWN_WHOLE };
}

/**
 * The files as a page sends them. A small diff as it is; of a larger one the files that start folded
 * go without their patches, and unless it's drawn whole so do those past the first `SENT_FIRST`.
 */
export function withFirst(files: FileDiff[]): DiffFile[] {
  if (files.reduce((n, f) => n + (f.patch?.length ?? 0), 0) <= SENT_WHOLE) return files;
  let room = drawing(files).first === files.length ? Infinity : SENT_FIRST;
  return files.map((f) => {
    if (!f.patch) return f;
    if (!startsFolded(f) && f.patch.length <= room) {
      room -= f.patch.length;
      return f;
    }
    return { ...f, patch: null, later: { ...patchRows(f.patch), print: diffPrint(f) } };
  });
}

/** A read diff as its page sends it (`withFirst`). */
export const firstOf = <T extends { files: FileDiff[] }>(d: T | null) => d && { ...d, files: withFirst(d.files) };
