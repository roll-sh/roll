import { confirmAction } from "@/components/confirm-dialog";
import { formatBytes } from "@/lib/roll-api";
import { lifecycleExtras, storageApi, type Bucket, type LifecycleRule } from "@/lib/storage-api";
import { asked, isOlder } from "../data";
import { find } from "../older";
import { some } from "../files/words";
import { startSaid } from "./parts";

/**
 * What a change to the trash or to a rule takes of what's there already. The server goes by the new number for
 * everything (the trash each hour, rules once a day), so it's counted and asked about before it's saved. Names
 * are read to count, and none is kept.
 */
const DAY = 86_400_000;
/** The server ends an unfinished upload after this long whatever the rules say (s3-store's `upload_expiry_days`). */
export const UPLOADS_END = 7;
/** Looks at most, a thousand names each. */
const LOOKS = 12;

const size = (n: number) => formatBytes(n).replace(" ", "\u00a0");
const days = (n: number) => some(n, "day");

type Count = {
  files: number;
  bytes: number;
  /** It stopped counting: there are more. */
  more: boolean;
  /** Some are private, and whoever asks isn't told which. */
  unseen: boolean;
};
const none = (): Count => ({ files: 0, bytes: 0, more: false, unseen: false });

/** What a shorter time in the trash takes at the next sweep. */
type Trashed = { goes: Count; /** All that's in it. */ there: number; /** The most that can go. */ most: { files: number; bytes: number } };
async function trashed(b: Bucket, keep: number): Promise<Trashed> {
  const all: { at: number; until: number; size: number }[] = [];
  let hidden = 0;
  let cursor: string | null = null;
  let look = 0;
  do {
    const p: Awaited<ReturnType<typeof storageApi.trash>> = await asked(storageApi.trash(b.name, { limit: 1000, cursor }));
    all.push(...p.objects.map((o) => ({ at: o.deleted_at, until: o.expires_at, size: o.size })));
    hidden += p.hidden.objects;
    cursor = p.next_cursor;
  } while (cursor && ++look < LOOKS);
  // As long as the server keeps them now. One that stays longer is locked until then.
  const now = all.reduce((least, t) => Math.min(least, t.until - t.at), Infinity);
  const gone = all.filter((t) => (!keep || t.at < Date.now() - keep * DAY) && !(t.until - t.at > now && t.until > Date.now()));
  const add = (of: { size: number }[]) => of.reduce((n, t) => n + t.size, 0);
  return {
    goes: { files: gone.length, bytes: add(gone), more: cursor !== null, unseen: hidden > 0 },
    there: all.length + hidden,
    most: { files: gone.length + hidden, bytes: Math.max(add(gone), b.trash_bytes - (add(all) - add(gone))) },
  };
}

/** The question before the trash keeps things for a shorter time. `got`: `null` when it couldn't be counted. */
function shorter(b: Bucket, keep: number, got: Trashed | null) {
  const title = keep ? `Keep deleted files for ${days(keep)}?` : "Turn the trash off?";
  const which = keep ? `What was deleted more than ${days(keep)} ago goes` : "Everything in it goes";
  const says = [];
  if (!got || got.goes.more) says.push(`${which} for good within the hour, ${size(b.trash_bytes)} at most.`);
  else if (got.most.files) says.push(`${which} for good within the hour: ${got.goes.unseen ? "at most " : ""}${some(got.most.files, "file")}, ${size(got.most.bytes)}.`);
  else if (got.there) says.push(keep ? `Nothing in it is older than that. ${got.there === 1 ? "The file in it goes" : `The ${some(got.there, "file")} in it go`} ${days(keep)} after being deleted.` : "What's in it is locked, and goes when its lock ends.");
  if (!keep) says.push(b.versioning === "Enabled" ? "A version that's deleted after this is gone at once." : "A file that's deleted or replaced after this is gone at once.");
  else if (got && !got.goes.more && got.most.files && got.there > got.most.files) says.push(`The rest goes ${days(keep)} after it was deleted.`);
  return `${title} ${says.join(" ")}`;
}

/** Asks before the trash keeps things for a shorter time. `null`: leave it. Else whether something goes. */
export async function mayShorten(b: Bucket, keep: number): Promise<boolean | null> {
  const got = await trashed(b, keep).catch(() => null);
  const empty = got?.there === 0;
  if (empty && (keep || b.versioning === "Enabled")) return false;
  const yes = await confirmAction(shorter(b, keep, got), { action: keep ? "Shorten it" : "Turn the trash off", keep: `Leave it at ${days(b.recover_days)}`, danger: true });
  return yes ? !empty : null;
}

/** Asks before older versions aren't kept any more and there's no trash either. */
export async function mayPause(b: Bucket): Promise<boolean> {
  if (b.versioning !== "Enabled" || b.recover_days) return true;
  return confirmAction("Pause older versions? The trash is off, so from now on a replaced or deleted file is gone at once. Versions already kept stay.", { action: "Pause them", keep: "Keep them", danger: true });
}

/** What a rule would delete of the files there are. */
async function files(b: Bucket, prefix: string, before: number): Promise<Count> {
  const out = none();
  let cursor: string | null = null;
  for (let look = 0; look < LOOKS; look++) {
    const p: Awaited<ReturnType<typeof find>> = await find(b.name, { prefix: prefix || undefined, deep: true, only: { before }, limit: 1000, cursor });
    out.files += p.objects.length;
    out.bytes += p.objects.reduce((n, o) => n + o.size, 0);
    out.unseen ||= p.without_private;
    cursor = p.next_cursor;
    if (!cursor) return out;
  }
  return { ...out, more: true };
}

/** What it would delete of their older versions. One is older since the next one of its name was made. */
async function versions(b: Bucket, prefix: string, before: number, keep: number): Promise<Count> {
  const out = none();
  let cursor: string | null = null;
  let [key, since, nth] = ["", Infinity, 0];
  for (let look = 0; look < LOOKS; look++) {
    const p: Awaited<ReturnType<typeof storageApi.versions>> = await asked(storageApi.versions(b.name, { prefix: prefix || undefined, limit: 1000, cursor }));
    for (const v of p.versions) {
      if (v.key !== key) [key, since, nth] = [v.key, Infinity, 0];
      if (!v.is_latest && nth++ >= keep && since < before && !v.delete_marker) {
        out.files++;
        out.bytes += v.size;
      }
      since = v.last_modified;
    }
    out.unseen ||= p.hidden.objects > 0;
    cursor = p.next_cursor;
    if (!cursor) return out;
  }
  return { ...out, more: true };
}

/**
 * Asks before a rule that takes something right away: more than it took as it `was`. `null`: don't save it. Else
 * whether something goes.
 */
export async function sure(b: Bucket, r: LifecycleRule, was?: LifecycleRule): Promise<boolean | null> {
  if (!r.enabled) return false;
  const covered = was?.enabled && r.prefix.startsWith(was.prefix);
  const sooner = (now: number | null | undefined, then: number | null | undefined) => now != null && !(covered && then != null && then <= now);
  const now = Date.now();
  const passed = r.expire_days == null && r.expire_at != null && r.expire_at <= now && !covered;
  const count = (it: false | Promise<Count>) => (it ? it.catch(() => null) : none());
  const [old, older] = await Promise.all([
    count((passed || sooner(r.expire_days, was?.expire_days)) && files(b, r.prefix, now - (r.expire_days ?? 0) * DAY)),
    count(b.versioning !== null && sooner(r.noncurrent_days, was?.noncurrent_days) && versions(b, r.prefix, now - r.noncurrent_days! * DAY, r.newer_noncurrent_versions ?? 0)),
  ]);
  const uploads = sooner(r.abort_multipart_days, was?.abort_multipart_days) && r.abort_multipart_days! < UPLOADS_END;
  const takes = (c: Count | null) => !c || c.files > 0 || c.unseen || c.more;
  if (!takes(old) && !takes(older) && !uploads) return false;

  // One that only takes some of them, by tag or size, takes at most these.
  const partly = lifecycleExtras(r).some((e) => /^(tag|size)/.test(e));
  const where = `in ${startSaid(r.prefix) || b.name}`;
  const counted: string[] = [];
  const says: string[] = [];
  const part = (c: Count | null, one: string, age: string, after: string) => {
    if (!takes(c)) return;
    if (!c) says.push(`How many ${one}s ${where} are ${age} couldn't be counted.`);
    if (c?.files) {
      counted.push(`${c.more ? "more than " : partly ? "up to " : ""}${some(c.files, one)}`);
      says.push(`The ${one}${c.files === 1 ? " is" : "s are"} ${where} and ${age}, ${c.more ? "more than " : ""}${size(c.bytes)}.`);
    }
    if (c?.unseen) says.push(`Private ${one}s you can't open go too, and aren't counted.`);
    says.push(after);
  };
  const trash = b.recover_days ? `They stay in the trash for ${days(b.recover_days)}.` : "They can't be brought back.";
  const kept = `What they were stays among the older versions${r.noncurrent_days != null ? ` for ${days(r.noncurrent_days)}` : ""}.`;
  part(old, "file", passed ? "there already" : `older than ${days(r.expire_days ?? 0)}`, b.versioning === "Enabled" ? kept : trash);
  part(older, "older version", `out of use for more than ${days(r.noncurrent_days ?? 0)}`, trash);
  if (uploads) says.push(`Uploads ${where} that began more than ${days(r.abort_multipart_days!)} ago and aren't finished end within the hour. roll can't say how many there are.`);
  // A server from before looks a day after it was started, which can be later.
  const soon = isOlder() ? "" : " within a day";
  const title = counted.length ? `Delete ${counted.join(" and ")}${soon}?` : takes(old) || takes(older) ? `Delete what's old already${soon}?` : "End unfinished uploads?";
  return (await confirmAction(`${title} ${says.join(" ")}`, { action: "Save the rule", keep: "Go back", danger: true })) || null;
}
