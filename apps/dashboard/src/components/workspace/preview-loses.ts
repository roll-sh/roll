import type { Preview, PreviewSettings, SettingsPatch } from "@/lib/previews-api";

const DAY = 86_400_000;
const HOUR = 3_600_000;

/** What the previews have right now, as far as it could be read (`null`: it couldn't). */
export type Has = {
  previews: Pick<Preview, "state" | "last_active_at" | "kept_until" | "baseline">[] | null;
  /** The sessions that would go, and whether there are more than that. */
  sessions: { count: number; more: boolean } | null;
};
export type Loses = { title: string; says: string; action: string; danger: boolean };

/** Which kept sessions a save deletes: all of them, or those from before then. `undefined`: none. */
export function sessionsGone(a: PreviewSettings, patch: SettingsPatch, now: number): { until?: number } | undefined {
  if (!a.sessions?.on || !patch.sessions) return undefined;
  if (!patch.sessions.on) return {};
  return patch.sessions.days < a.sessions.days ? { until: now - patch.sessions.days * DAY } : undefined;
}
/** Whether a save makes previews go sooner. */
export const goSooner = (a: PreviewSettings, patch: SettingsPatch) => patch.ttl_hours != null && patch.ttl_hours < a.ttl_hours;
/** Whether a save ends every private link. */
export const endsLinks = (a: PreviewSettings, patch: SettingsPatch) => a.access === "link" && patch.access != null && patch.access !== "link";

const some = (n: number, one: string, more = false) => `${n.toLocaleString("en-US")}${more ? " or more" : ""} ${one}${n === 1 && !more ? "" : "s"}`;
const lasts = (hours: number) => (hours % 24 === 0 ? (hours === 24 ? "a day" : `${hours / 24} days`) : hours === 1 ? "an hour" : `${hours} hours`);

/** What saving these rules ends or deletes for good. Nothing where nothing does. */
export function losesOf(a: PreviewSettings, patch: SettingsPatch, has: Has, now: number): Loses[] {
  const out: Loses[] = [];
  const there = has.previews?.filter((p) => p.state !== "deleting");
  if (goSooner(a, patch)) {
    const ttl = patch.ttl_hours!;
    // As the server counts it: unused for that long, and never one that's kept.
    const go = there?.filter((p) => !p.baseline && !((p.kept_until ?? 0) > now) && p.last_active_at + ttl * HOUR <= now).length;
    if (go !== 0)
      out.push({
        title: `Delete previews after ${lasts(ttl)}?`,
        says: `${go === undefined ? "Previews" : go === 1 ? "One preview" : `${go} previews`} nobody used for ${lasts(ttl)} ${go === 1 ? "is" : "are"} deleted right away, with what was written to ${go === 1 ? "its" : "their"} data.`,
        action: go === 1 ? "Delete it" : "Delete them",
        danger: true,
      });
  }
  const gone = sessionsGone(a, patch, now);
  if (gone && has.sessions?.count !== 0) {
    const n = has.sessions;
    const older = gone.until !== undefined;
    const which = n ? some(n.count, "kept session", n.more) : older ? "Kept sessions" : "All kept sessions";
    const days = older ? lasts(patch.sessions!.days * 24) : "";
    out.push({
      title: older ? `Keep sessions for ${days}?` : "Stop keeping sessions?",
      says: `${which}${older ? ` older than ${days}` : ""} ${n?.count === 1 && !n.more ? "is" : "are"} deleted, and can't be brought back.`,
      action: older ? "Delete the older ones" : "Delete them",
      danger: true,
    });
  }
  if (endsLinks(a, patch) && there?.length !== 0)
    out.push(
      patch.access === "team"
        ? {
            title: "End every private link?",
            says: "Whoever has a private link but can't open this project is out at once. Share links still work. Going back to private links makes new ones, so the ones in pull requests and chats stay dead.",
            action: "End them",
            danger: false,
          }
        : {
            title: "Let anyone with the URL in?",
            says: "Previews run on branches of real data. Going back to private links makes new ones, so the ones in pull requests and chats stop working then.",
            action: "Let them in",
            danger: false,
          },
    );
  return out;
}

/** One question for all of it. */
export function askedOnce(all: Loses[]): Loses | undefined {
  if (all.length < 2) return all[0];
  return { title: "Save these rules?", says: all.map((l) => l.says).join(" "), action: "Save them", danger: all.some((l) => l.danger) };
}
