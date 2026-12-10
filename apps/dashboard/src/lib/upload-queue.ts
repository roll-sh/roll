/**
 * A bucket's uploads, kept outside the page that started them (the S3 and R2 consoles' uploads
 * tray): a tab change or another bucket's page doesn't drop the files that haven't started, each
 * can be cancelled or tried again, and the browser asks before the tab closes while any is going.
 */

import { useSyncExternalStore } from "react";
import { uploadObject } from "./storage-api";

export const UPLOAD_CONCURRENCY = 3;

export interface Upload {
  id: number;
  bucket: string;
  key: string;
  file: File;
  loaded: number;
  total: number;
  state: "queued" | "uploading" | "done" | "error" | "cancelled";
  error?: string;
}

let uploads: Upload[] = [];
let nextId = 1;
const aborts = new Map<number, AbortController>();
const listeners = new Set<() => void>();

const going = (u: Upload) => u.state === "queued" || u.state === "uploading";

function set(next: Upload[]) {
  uploads = next;
  pump();
  listeners.forEach((l) => l());
  guardLeaving();
}

const patch = (id: number, p: Partial<Upload>) => set(uploads.map((u) => (u.id === id ? { ...u, ...p } : u)));

/** Start what's queued, a few at a time across every bucket. */
function pump() {
  let free = UPLOAD_CONCURRENCY - uploads.filter((u) => u.state === "uploading").length;
  const start: Upload[] = [];
  uploads = uploads.map((u) => {
    if (free <= 0 || u.state !== "queued") return u;
    free--;
    const up = { ...u, state: "uploading" as const };
    start.push(up);
    return up;
  });
  for (const up of start) {
    const abort = new AbortController();
    aborts.set(up.id, abort);
    uploadObject(up.bucket, up.key, up.file, (loaded, total) => patch(up.id, { loaded, total }), abort.signal).then(
      () => {
        aborts.delete(up.id);
        patch(up.id, { state: "done", loaded: up.total });
      },
      (e: unknown) => {
        aborts.delete(up.id);
        // A cancel already said so.
        if (uploads.find((u) => u.id === up.id)?.state === "cancelled") return;
        patch(up.id, { state: "error", error: e instanceof Error ? e.message : String(e) });
      },
    );
  }
}

/** Files to put under their keys in a bucket; the finished ones of that bucket leave the list. */
export function enqueue(bucket: string, files: { file: File; key: string }[]) {
  if (!files.length) return;
  set([...uploads.filter((u) => u.bucket !== bucket || u.state !== "done"), ...files.map(({ file, key }) => ({ id: nextId++, bucket, key, file, loaded: 0, total: file.size, state: "queued" as const }))]);
}

/** Stop one: a queued one never starts, a running one is aborted. */
export function cancelUpload(id: number) {
  aborts.get(id)?.abort();
  patch(id, { state: "cancelled", loaded: 0 });
}

/** A failed or cancelled one, again. */
export function retryUpload(id: number) {
  patch(id, { state: "queued", loaded: 0, error: undefined });
}

/** Drop a bucket's finished, failed and cancelled rows. */
export function clearUploads(bucket: string) {
  set(uploads.filter((u) => u.bucket !== bucket || going(u)));
}

// While anything is going, closing or reloading the tab asks first (the browser's own words).
let guarding = false;
const ask = (e: BeforeUnloadEvent) => {
  e.preventDefault();
};
function guardLeaving() {
  if (typeof window === "undefined") return;
  const want = uploads.some(going);
  if (want === guarding) return;
  guarding = want;
  if (want) window.addEventListener("beforeunload", ask);
  else window.removeEventListener("beforeunload", ask);
}

const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => listeners.delete(l);
};
const NONE: Upload[] = [];
let cache: { all: Upload[]; bucket: string; mine: Upload[] } | null = null;

/** A bucket's uploads, oldest first. */
export function useUploads(bucket: string): Upload[] {
  return useSyncExternalStore(
    subscribe,
    () => {
      if (cache?.all !== uploads || cache.bucket !== bucket) cache = { all: uploads, bucket, mine: uploads.filter((u) => u.bucket === bucket) };
      return cache.mine;
    },
    () => NONE,
  );
}

/** For tests. */
export function resetUploads() {
  for (const a of aborts.values()) a.abort();
  aborts.clear();
  set([]);
}
