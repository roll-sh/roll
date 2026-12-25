import type { Link } from "@/lib/secrets-api";
import type { Connection } from "./connections";
import { many } from "./words";

/** When a key roll makes itself is made anew. The server keeps it in the link's options. */
export type Plan = { /** null: only by hand. */ days: number | null; /** null: at any time. */ window: Window | null; /** Minutes the old one still works. */ grace: number };
/** Days from Monday, 0 to 6, and the time in UTC. One that ends before it starts ends the next day. */
export type Window = { days: number[]; from: string; to: string };

export const DAY_NAMES = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const every = [0, 1, 2, 3, 4, 5, 6];
const minutes = (t: string) => Number(t.slice(0, 2)) * 60 + Number(t.slice(3));

/** `sun 02:00-04:00`, `mon,thu 22:00-01:00`, `daily 03:00-05:00` (window.rs). */
export function readWindow(said: string | null | undefined): Window | null {
  const m = /^(\S+) (\d\d:\d\d)-(\d\d:\d\d)$/.exec(said?.trim().toLowerCase() ?? "");
  return m && { days: m[1] === "daily" ? every : m[1].split(",").map((d) => DAY_NAMES.findIndex((n) => n.toLowerCase() === d)).filter((d) => d >= 0), from: m[2], to: m[3] };
}
export const writeWindow = ({ days, from, to }: Window) => `${days.length === 7 ? "daily" : days.map((d) => DAY_NAMES[d].toLowerCase()).join(",")} ${from}-${to}`;
export function windowWrong({ days, from, to }: Window) {
  if (!days.length) return "Pick a day";
  if (!from || !to) return "Say from when until when";
  return (minutes(to) - minutes(from) + 1440) % 1440 < 60 ? "It has to be an hour at least" : undefined;
}
/** The same hours on this person's clock; nothing where that's UTC. */
export function onYourClock({ from, to }: Window, now = new Date()) {
  const local = (t: string) => new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate(), 0, minutes(t)));
  const [a, b] = [local(from), local(to)];
  if (!from || !to || !a.getTimezoneOffset()) return undefined;
  const says = (d: Date) => `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
  const off = a.getDay() - a.getUTCDay();
  return `${says(a)} to ${says(b)} where you are${off ? `, the day ${off === 1 || off === -6 ? "after" : "before"}` : ""}`;
}
export const sayWindow = (w: Window) => `${w.days.length === 7 ? "" : `${w.days.map((d) => DAY_NAMES[d]).join(", ")}, `}${w.from} to ${w.to} UTC`;

export const sayEvery = (days: number) => (days === 1 ? "every day" : days === 7 ? "every week" : days === 365 ? "every year" : `every ${days} days`);
export const sayLong = (min: number) => (min % 1440 === 0 ? many(min / 1440, "day") : min % 60 === 0 ? many(min / 60, "hour") : many(min, "minute"));

/** The link with another plan. What else it says about the key stays as it was. */
export function planned(link: Link, { days, window, grace }: Plan): Link {
  const { rotate_days: _, rotate_window: __, ...rest } = link.options ?? {};
  return { ...link, options: { ...rest, grace_minutes: grace, ...(days && { rotate_days: days, ...(window && { rotate_window: writeWindow(window) }) }) } };
}

/** Minutes the old one still works after a new one is made. Some places have room for one only, whatever the link says. */
export function overlap(link: Pick<Link, "mode" | "options">, from?: Connection) {
  const one = from && (from.raw.vendor === "auth0" || (from.raw.managed_accounts as string[] | undefined)?.length === 1 || (from.kind.at === "snowflake-accounts" && from.raw.auth === "password"));
  return link.mode === "live" || one ? 0 : Number(link.options?.grace_minutes ?? 60);
}
/** What making a new one does to whatever has the old one. */
export const sayOverlap = (min: number) => (min ? `The old one works for another ${sayLong(min).replace(/^1 /, "")}` : "The old one stops at once, so whatever still has it fails until it gets the new one");
/** How long the old one can work: Paddle keeps it a day at most, and Atlas needs a few minutes to take a new one. */
export const graces = (kind: string, vendor?: unknown) => [0, 5, 15, 60, 360, 1440, 4320, 10080].filter((m) => (vendor !== "paddle" || m <= 1440) && (kind !== "mongodb_atlas" || m >= 5));
