/**
 * Client for roll's notifications (`crates/roll-notify/src/api.rs`, docs/notifications.md, "API"):
 * what's wrong in an account (a person's own, or an org's), and where it's told. Change both together.
 */

import { call } from "./roll-api";

/** Whose: the signed-in person's own account, or an org's. */
export type NotifyOwner = "me" | { org: string };

export const PLACE_KINDS = ["email", "slack", "discord", "teams", "googlechat", "pagerduty", "opsgenie", "webhook"] as const;
export type PlaceKind = (typeof PLACE_KINDS)[number];
/** What a place hears: what goes wrong, everything, or these topics. */
export type Follows = "usual" | "all" | string[];
/** Whom an email place mails: whoever it's about (the owners and admins when that's nobody), or a role. */
export type EmailTo = "involved" | "admins" | "members";

export interface Delivery {
  id: string;
  topic: string;
  title: string;
  /** It told that the problem is over. */
  over: boolean;
  status: "pending" | "delivered" | "failed";
  attempts: number;
  code: number | null;
  error: string | null;
  at: number;
}

export interface NotifyPlace {
  id: string;
  kind: PlaceKind;
  /** What its people call it; empty without a name. */
  name: string;
  /** Its address's host. The address itself is never given back. */
  host: string;
  follows: Follows;
  to?: EmailTo;
  created_at: number;
  /** What it was sent last. */
  last?: Delivery | null;
}

export interface Topic {
  id: string;
  group: string;
  name: string;
  severity: "critical" | "error" | "warning" | "info";
  usual: boolean;
}

export interface Problem {
  id: string;
  topic: string;
  severity: Topic["severity"];
  title: string;
  text: string;
  /** The dashboard's page where it's dealt with. */
  path: string;
  opened_at: number;
  closed_at: number | null;
}
/** One that's open and that the signed-in person can do something about. */
export type MyProblem = Problem & { account: string; /** The org's name; null for their own account. */ org: string | null };

export interface NotificationsView {
  account: string;
  places: NotifyPlace[];
  /** The open ones first, then the latest that are over (30 days). */
  problems: Problem[];
  topics: Topic[];
  /** Whether roll sends email here at all. */
  mail: boolean;
  /** Whether the signed-in person gets any of the account's email; null for a token. */
  my_email: boolean | null;
}

export interface NewPlace {
  kind: PlaceKind;
  name?: string;
  url?: string;
  key?: string;
  region?: "us" | "eu";
  follows?: Follows;
  to?: EmailTo;
}

export const notificationsPath = (o: NotifyOwner) => (o === "me" ? "/v1/notifications/me" : `/v1/orgs/${encodeURIComponent(o.org)}/notifications`);
/** The dashboard's page of an account's notifications. */
export const notificationsPage = (o: NotifyOwner) => (o === "me" ? "/dashboard/settings/notifications" : `/dashboard/orgs/${encodeURIComponent(o.org)}/notifications`);
export const MY_PROBLEMS = "/v1/notifications/me/problems";

const place = (o: NotifyOwner, id: string) => `${notificationsPath(o)}/places/${encodeURIComponent(id)}`;

export const notificationsApi = {
  /** A webhook's signing secret is in this answer alone. */
  add: (o: NotifyOwner, body: NewPlace) => call<NotifyPlace & { secret?: string }>("POST", `${notificationsPath(o)}/places`, body),
  change: (o: NotifyOwner, id: string, body: Partial<Pick<NotifyPlace, "name" | "follows" | "to">>) => call<NotifyPlace>("PATCH", place(o, id), body),
  remove: (o: NotifyOwner, id: string) => call<void>("DELETE", place(o, id)),
  test: (o: NotifyOwner, id: string) => call<{ ok: boolean; code: number | null; error: string | null }>("POST", `${place(o, id)}/test`, {}),
  deliveriesPath: (o: NotifyOwner, id: string) => `${place(o, id)}/deliveries`,
  myEmail: (o: NotifyOwner, on: boolean) => call<{ my_email: boolean }>("PUT", `${notificationsPath(o)}/email`, { on }),
};
