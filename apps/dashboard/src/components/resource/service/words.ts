import { clockAt, dateAt, lasted } from "../trace";
import { sourceLabel } from "@/lib/apps-services";
import { errorText, inWords } from "@/lib/error-text";
import type { Service } from "@/lib/apps-api";
import type { Deploy } from "./data";

/** The server's words as a sentence. One that starts with an address keeps it as it is. */
export const sentence = (s: string) => (/^(\S+\.\S|roll )/.test(s) ? s : s && s[0].toUpperCase() + s.slice(1));
/** Why a deploy failed, and what to do about it. The list of every file roll looks for is in its build log. */
export function whyFailed({ error, fix, trigger }: Pick<Deploy, "error" | "fix" | "trigger">): { why?: string; fix?: string } {
  if (error && /^couldn't tell how to build this/i.test(error))
    return { why: "roll found nothing in it that it can build", fix: trigger === "upload" ? "Choose the folder the app itself is in, or add a Dockerfile to it." : "Say in Settings which folder the app is in, or add a Dockerfile to it." };
  if (lostLink(error))
    return /made again|still the earlier/.test(error!)
      ? { why: "A bucket it uses was deleted and made again", fix: "Under Variables you can take the new one, or unlink it." }
      : { why: "Something it uses isn't in this project any more", fix: "Unlink it under Variables, or bring it back." };
  return { why: error ? sentence(error) : undefined, fix: fix ? sentence(fix) : undefined };
}
/** A deploy that a link stopped: what it points to is gone, so its variables are too. */
export const lostLink = (error?: string | null) => /^the variables of the link to .+ (are left out|open nothing any more)/.test(error ?? "");
/** Why the server said no, without the name of the field: whoever reads it changed just that. */
export const refusalOf = (e: unknown) => sentence(inWords(errorText(e)).replace(/^(access\.\w+|allow_ips|firewall): /, ""));

const day = (ms: number) => new Date(ms).toDateString();
/** "14:02" today, "Dec 19, 14:02" before that. */
export const stamp = (ms: number) => (day(ms) === day(Date.now()) ? clockAt(ms / 1000) : `${dateAt(ms / 1000)}, ${clockAt(ms / 1000)}`);
export const dayOf = (ms: number) => (day(ms) === day(Date.now()) ? "Today" : day(ms) === day(Date.now() - 86_400_000) ? "Yesterday" : dateAt(ms / 1000));
/** "Today, 07:00", "Tomorrow, 07:00", "Dec 19, 07:00". */
export const dayAt = (ms: number) => `${day(ms) === day(Date.now() + 86_400_000) ? "Tomorrow" : dayOf(ms)}, ${clockAt(ms / 1000)}`;
/** "Live from Dec 20, 14:02 to today, 09:10." Without its end where that isn't known. */
export function lived({ from, to }: { from: number; to: number | null }): string {
  const on = (ms: number) => dayOf(ms).replace(/^(To|Yester)day$/, (d) => d.toLowerCase());
  const at = (ms: number) => clockAt(ms / 1000);
  const began = `${on(from)}, ${at(from)}`;
  if (to === null || to <= from) return `Went live ${began}.`;
  if (day(from) !== day(to)) return `Live from ${began} to ${on(to)}, ${at(to)}.`;
  return at(from) === at(to) ? `Live ${began}, for ${span(to - from)}.` : `Live ${began} to ${at(to)}.`;
}
/** "2h 14m", "41 s". */
export const span = (ms: number) => (ms < 60_000 ? `${Math.max(1, Math.round(ms / 1000))} s` : lasted(ms / 1000));
export const ago = (ms: number) => (Date.now() - ms < 45_000 ? "just now" : `${lasted(Math.max(60, (Date.now() - ms) / 1000)).split(" ")[0]} ago`);
export const sha = (revision: string | null) => (revision && /^[0-9a-f]{7,}$/.test(revision) ? revision.slice(0, 7) : null);

/** What's done, from what's said when it fails: "Couldn't roll back" is "Roll back". The sign-in dialog says what it's for with it. */
export const doing = (failed: string) => sentence(failed.replace(/^Couldn't /, ""));

/** "Production"; one that's named after something, as `pr-1240`, stays as it is. */
export const envName = (name: string) => (/^[a-z]+$/.test(name) ? sentence(name) : name);
export const memory = (mb: number) => (mb < 1024 || mb % 256 ? `${mb} MB` : `${mb / 1024} GB`);
/** Why an instance ended, as the server says it, with a size as the page writes it. */
export const endedFor = (reason: unknown, or = "it ended by itself") => sentence(String(reason || or)).replace(/\b(\d+) MB\b/, (_, mb) => memory(Number(mb)));
/** What the next deploy takes. */
export function newestOf(s: Service, branch: string | null): string {
  switch (s.source.kind) {
    case "repo":
    case "git":
      return branch ? `The newest commit on ${branch}` : "The newest commit";
    case "image":
      return "The image, pulled again";
    case "upload":
      return "The files that were uploaded last";
  }
}
export const from = (s: Service) => (s.source.kind === "upload" ? (s.source.function ? "Written in roll" : "A computer") : sourceLabel(s.source).replace(/^https:\/\//, ""));

const full = new Intl.DateTimeFormat("en-US", { weekday: "short", month: "short", day: "numeric", hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23", timeZoneName: "short" });
export const whole = (ms: number) => full.format(ms);
/** "in 3h 10m". */
export const until = (ms: number) => (ms - Date.now() < 60_000 ? "now" : `in ${span(ms - Date.now())}`);
