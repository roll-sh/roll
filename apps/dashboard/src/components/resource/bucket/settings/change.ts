import { saving } from "@/lib/known";
import { inTurn, onlyMine } from "@/lib/only-mine";
import { NO_BLOCK, notificationInput, replicationInput, storageApi, type BucketPatch, type PublicAccessBlock } from "@/lib/storage-api";
import type { Refusal, useKept } from "../../settings";
import { asked, heard, pathOf, rulesOf, setBucket, tookThem, useHere, type Known } from "../data";

export type Kept = ReturnType<typeof useKept>;
/** What a change looks like before the server says so. What it checks elsewhere first, as where events go, waits for it. */
function shown(b: Known, { folders, notifications: _n, replication: _r, website: _w, policy: _p, file_size_limit, ...same }: BucketPatch): Known {
  const next = { ...b, ...same, cdn: same.cdn === null ? { enabled: false, mode: "mutable" } : (same.cdn ?? b.cdn) } as Known;
  if (typeof file_size_limit !== "string" && file_size_limit !== undefined) next.file_size_limit = file_size_limit;
  if (folders) next.folders = Object.fromEntries(Object.entries({ ...rulesOf(b), ...folders }).filter((f): f is [string, "public" | "private"] => f[1] !== null));
  return next;
}
/** What's in `b` of what `to` changes, as it's written. */
function written(b: Known, to: BucketPatch): BucketPatch {
  const was: BucketPatch = {};
  for (const key of Object.keys(to) as (keyof BucketPatch)[]) {
    if (key === "folders") was.folders = Object.fromEntries(Object.keys(to.folders!).map((f) => [f, rulesOf(b)[f] ?? null]));
    // What was there was checked when it was added.
    else if (key === "notifications") {
      const { configurations, event_bridge } = b.notifications;
      was.notifications = { ...(to.notifications!.configurations && { configurations: configurations.map(notificationInput) }), ...(to.notifications!.event_bridge !== undefined && { event_bridge }), skip_destination_validation: true };
    }
    else if (key === "replication") was.replication = b.replication && { rules: b.replication.rules.map(replicationInput) };
    else if (key === "website") was.website = b.website && { index_document: b.website.index_document!, error_document: b.website.error_document };
    else if (key === "cdn") was.cdn = b.cdn?.enabled ? b.cdn : null;
    else Object.assign(was, { [key]: b[key] });
  }
  return was;
}
/** The way back from it, where there is one. Versions can be paused and never taken back, a redirect is only set through S3, and what can't be read can't be put back. */
const wayBack = (b: Known, to: BucketPatch): BucketPatch | undefined =>
  (to.versioning && !b.versioning) || (to.folders && b.folders === null) || (to.website !== undefined && b.website && !b.website.index_document) ? undefined : written(b, to);

const listed = ["lifecycle", "cors", "allowed_mime_types", "tags", "replication", "notifications", "public_access_block"] as const;
/** What a rule, a tag or a switch is called, where it has a name. */
const named = (x: unknown) => (Array.isArray(x) ? String(x[0]) : (x as { id?: string }).id);
/** A bucket's lists are saved whole: what others changed since this page read them stays. */
export function onlyIts(was: BucketPatch, mine: BucketPatch, now: BucketPatch): BucketPatch {
  const of = <T>(list: (p: BucketPatch) => readonly T[] | null | undefined) => onlyMine(list(was) ?? [], list(mine) ?? [], list(now) ?? [], named);
  const to = { ...mine };
  if (mine.lifecycle) to.lifecycle = of((p) => p.lifecycle);
  if (mine.cors) to.cors = of((p) => p.cors);
  if (mine.tags) to.tags = Object.fromEntries(of((p) => p.tags && Object.entries(p.tags)));
  if (mine.notifications?.configurations) to.notifications = { ...mine.notifications, configurations: of((p) => p.notifications?.configurations) };
  if (mine.allowed_mime_types !== undefined) {
    const types = of((p) => p.allowed_mime_types);
    to.allowed_mime_types = types.length ? types : null;
  }
  if (mine.replication !== undefined) {
    const rules = of((p) => p.replication?.rules);
    to.replication = rules.length ? { rules } : null;
  }
  if (mine.public_access_block !== undefined) {
    const block = Object.fromEntries(of((p) => Object.entries(p.public_access_block ?? NO_BLOCK))) as unknown as PublicAccessBlock;
    to.public_access_block = Object.values(block).some(Boolean) ? block : null;
  }
  return to;
}

/** Changes the open bucket. */
export function useChange(kept: Kept) {
  const { bucket: b } = useHere();
  /** Sends what was changed since `from` was read, and says what was there right before and what's there now. */
  const send = (to: BucketPatch, from: Known = b) =>
    inTurn(pathOf(b.name), async () => {
      const before = listed.some((k) => to[k] !== undefined) ? await asked(storageApi.bucket(b.name)) : from;
      const after = await saving(pathOf(b.name), () => asked(storageApi.updateBucket(b.name, onlyIts(written(from, to), to, written(before, to)))));
      heard(after);
      if (to.folders) tookThem(after, to.folders);
      return { before, after };
    });
  const show = (to: BucketPatch) => setBucket(b.name, (now) => shown(now, to));
  /** Takes back only what was sent. */
  const back = (to: BucketPatch, { before, after }: Awaited<ReturnType<typeof send>>) => {
    const was = written(before, to);
    show(was);
    return send(was, after);
  };
  return {
    send,
    /** Shown at once, sent, and back to what it was when that's refused. `final`: what it takes doesn't come back, so there's no Undo. */
    change: (to: BucketPatch, say: string, refused?: (it: Refusal) => boolean, final = false) => {
      const was = wayBack(b, to);
      let sent: Awaited<ReturnType<typeof send>>;
      return kept.save(async () => (show(to), (sent = await send(to))), { say, undo: was && !final ? () => back(to, sent) : undefined, back: () => was && show(was), refused });
    },
    /** Sent first, for what the server checks elsewhere: throws what it says, where somebody typed it. */
    put: async (to: BucketPatch, say: string, final = false) => {
      const undo = !final && wayBack(b, to);
      const sent = await send(to);
      kept.keep(say, undo ? () => void kept.save(() => back(to, sent), { say: "Undone" }) : undefined);
    },
  };
}
