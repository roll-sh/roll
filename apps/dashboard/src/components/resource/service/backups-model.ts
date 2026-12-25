import type { AppEvent, Backup, VolumeWork } from "@/lib/apps-api";
import { dayAt, dayOf, envName } from "./words";

const HOUR = 3_600_000;
/** What a disk is backed up like when nobody said. */
export const USUAL = { every_hours: 24, keep: 7 };

/** Why a backup is there: somebody asked for it, or it was made before other files came. Neither: it's one of those roll makes by itself. */
export type Why = { by: string | null } | { before: string; from?: string; by: string | null };
/** Read from who did what, which names a backup by its id. */
export function whysOf(events: readonly AppEvent[], env: string): Map<string, Why> {
  const all = new Map<string, Why>();
  for (const e of events) {
    if (e.environment !== env) continue;
    const { backup, before, from, actor } = e.data as { backup: string; before?: string | null; from?: string | null; actor?: string | null };
    const by = actor ?? null;
    if (e.kind === "audit.volume.backed_up") all.set(backup, { by });
    if (e.kind === "audit.volume.restored" && before) all.set(before, { before: backup, from: from ?? undefined, by });
  }
  return all;
}

/** What's done with a disk now, or nothing. */
export const goingOn = (work: VolumeWork | undefined) => (work && !work.finished_at ? work.kind : undefined);
/** A restore that can't put its files in place: roll goes on by itself, and there's nothing for anybody to press. */
export const heldUp = (since: number) => `Since ${dayAt(since).replace(/^[TY]/, (c) => c.toLowerCase())}. roll keeps trying, and nothing runs until they're all there.`;
/** A restore that ended a while ago at most: what it came to is said to whoever looks, with the way back. */
export const justEnded = (work: VolumeWork | undefined, now: number) => (work?.kind === "restore" && work.finished_at && now - work.finished_at < HOUR ? work : undefined);

/**
 * A restore that was all done by the time it was answered. What was there until then is the newest backup, made right
 * before the files were replaced: one that's older by whoever's clock isn't it, as a preview's database keeps none.
 */
export function endedAs(begun: VolumeWork, there: readonly Backup[], now: number): VolumeWork {
  const [newest] = there;
  const before = newest && newest.id !== begun.backup && newest.at > begun.started_at - 5 * 60_000 ? newest.id : undefined;
  return { ...begun, finished_at: now, ...(before && { before }) };
}

/** The last one that couldn't be made, when none was made since. roll says so each time its own fails, which is every hour until it works; `work`: one somebody asked for. */
export function failedOf(events: readonly AppEvent[], env: string, newest = 0, work?: VolumeWork): { at: number; why: string } | undefined {
  const all = events.filter((e) => e.kind === "volume.backup_failed" && e.environment === env).map((e) => ({ at: e.at, why: String(e.data.error ?? "") }));
  if (work?.kind === "backup" && work.error && work.finished_at) all.push({ at: work.finished_at, why: work.error });
  const last = all.sort((a, b) => b.at - a.at)[0];
  return last?.at > newest ? last : undefined;
}
/** The same without the list: past two hours without another try that failed, one worked. */
export function failsNow(events: readonly AppEvent[], env: string, now: number) {
  const last = failedOf(events, env);
  return last && now - last.at < 2 * HOUR ? last : undefined;
}

/** When roll makes the next one, asked once an hour. Nothing when it's only made by hand. */
export const nextOf = (newest: number | undefined, every_hours: number, now: number) => (every_hours ? Math.max(now, (newest ?? 0) + every_hours * HOUR) : undefined);
/** Which one goes when another is made. */
export const goesOf = (backups: readonly Backup[], keep: number) => (backups.length >= keep ? backups[keep - 1] : undefined);
/**
 * What's asked before fewer are kept, or before they come so much sooner after each other that the same number reaches
 * less far back. Nothing when none that's there goes. `there` is undefined where it couldn't be read.
 */
export function goingSaid(there: readonly { env: string; backups?: readonly Backup[] }[], { every_hours, keep }: typeof USUAL, fewer: boolean, now: number): string | null {
  const goes = there.flatMap(({ env, backups }) => {
    const old = backups?.filter((b, i) => (fewer ? i >= keep : now - b.at > keep * every_hours * HOUR)) ?? [];
    return old.length ? [`${old.length} in ${envName(env)}, the oldest from ${within(dayOf(old.at(-1)!.at))}`] : [];
  });
  const unread = there.filter((t) => !t.backups).map((t) => envName(t.env));
  if (!goes.length && !unread.length) return null;
  const what = [goes.length && `${goes.join("; ")}.`, unread.length && `What ${unread.join(" and ")} has couldn't be read.`].filter(Boolean).join(" ");
  const ask = fewer ? `Keep only the newest ${keep === 1 ? "backup" : `${keep} backups`}? The older ones are deleted with the next backup, and nobody can bring them back` : `Back up ${often(every_hours)}? ${keep} are kept, so they reach back ${span(keep * every_hours)}. Older ones are deleted as new ones come, and nobody can bring them back`;
  return `${ask}: ${what}`;
}
const span = (hours: number) => (hours < 48 ? `${hours} hours` : `${Math.round(hours / 24)} days`);
/** "every day", "every 6 hours". */
export const often = (hours: number) => (hours === 1 ? "every hour" : hours === 24 ? "every day" : hours === 168 ? "every week" : hours % 24 ? `every ${hours} hours` : `every ${hours / 24} days`);
/** In the middle of a sentence: "today, 04:12". */
export const within = (when: string) => when.replace(/^(Today|Yesterday|Tomorrow)/, (d) => d.toLowerCase());
