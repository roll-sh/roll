import { Database, GitMerge, KeyRound, Rocket, Search, Waves, type LucideIcon } from "lucide-react";
import code from "@/assets/marketing/dash-code.webp";
import postgres from "@/assets/marketing/dash-postgres.webp";
import search from "@/assets/marketing/dash-search.webp";
import secrets from "@/assets/marketing/dash-secrets.webp";
import service from "@/assets/marketing/dash-service.webp";
import streams from "@/assets/marketing/dash-streams.webp";

/** A rectangle of a screenshot, in the page's own pixels (of 1360×850): x, y, width, height. */
export type Focus = [number, number, number, number];

/** One stop of the tour on a page: what to look at, and what it shows. No `focus` is the whole page. */
export type Beat = { title: string; body: string; focus?: Focus };

export type ShotInfo = {
  src: string;
  width: number;
  height: number;
  alt: string;
  /** The tour's tab. */
  label: string;
  icon: LucideIcon;
  /** The tour's stops on this page: the whole page first, then the parts worth a closer look. */
  beats: Beat[];
};

export const SHOT_SIZE = { width: 1360, height: 850 };
const size = SHOT_SIZE;

/**
 * The real dashboard, rendered by scripts/marketing-shots at 1360×850 (3×, so it stays sharp
 * where a narrow window moves in).
 * A beat's `focus` is measured on that render: check it again after rendering a page anew.
 */
export const SHOTS = {
  postgres: {
    src: postgres,
    ...size,
    label: "Postgres",
    icon: Database,
    beats: [
      { title: "Postgres, serverless", body: "Branches of one database, compute that follows the traffic, and what it cost this month." },
      { title: "Compute that keeps up", body: "Up to 1 CU for the evening's orders, down to a quarter overnight. With nobody connected, zero.", focus: [262, 376, 1062, 116] },
      { title: "Branches with their own compute", body: "main, one for a pull request and dev, which is asleep until something connects.", focus: [262, 534, 680, 294] },
    ],
    alt: "A Postgres database on roll: a day of queries, its compute over the same day, three branches and the month's spend",
  },
  streams: {
    src: streams,
    ...size,
    label: "Streams",
    icon: Waves,
    beats: [
      { title: "Kafka topics, live", body: "A day of messages through one stream, reachable from any Kafka client or plain HTTP." },
      { title: "Who's behind", body: "How far the slowest reader is behind, over the same day as the messages.", focus: [262, 378, 1062, 114] },
      { title: "Topics and who reads them", body: "Each topic with the groups that read it, and whether they've caught up.", focus: [262, 536, 680, 188] },
    ],
    alt: "A Kafka stream on roll: a day of messages, how far behind its readers are, its three topics and the month's spend",
  },
  service: {
    src: service,
    ...size,
    label: "Deploys",
    icon: Rocket,
    beats: [
      { title: "An app you can read", body: "Its requests, its instances, every deploy and what it cost, on one page." },
      { title: "Instances follow the traffic", body: "Three for the evening, one through the night. An app nobody visits sleeps.", focus: [262, 314, 1062, 114] },
      { title: "One live, the rest kept", body: "Every deploy is kept. A rollback runs an old image again, without a rebuild.", focus: [262, 464, 544, 378] },
    ],
    alt: "A web app on roll: a day of requests, its instances, its deployments with a button to roll back, and the month's spend",
  },
  code: {
    src: code,
    ...size,
    label: "Merge queue",
    icon: GitMerge,
    beats: [
      { title: "The merge queue", body: "Pull requests tested together on main's tip. Only trees that passed land, and nobody rebases by hand." },
      { title: "A batch in flight", body: "Two pull requests on top of the default branch, tested once, together.", focus: [104, 388, 1206, 182] },
      { title: "The queue at a glance", body: "Who's waiting, what's being tested, and what landed in the last hour.", focus: [104, 264, 1206, 100] },
    ],
    alt: "roll code's merge queue for a repo: a batch of two pull requests being tested, one waiting, and recent landings",
  },
  secrets: {
    src: secrets,
    ...size,
    label: "Secrets",
    icon: KeyRound,
    beats: [
      { title: "One table, every environment", body: "A project's keys across development, staging and production, and who uses each." },
      { title: "Linked, not pasted", body: "These values come from the project's own database, cache, stream, bucket and search, so a rotation reaches every place that uses them.", focus: [244, 248, 738, 188] },
      { title: "Drift, caught", body: "A key that's missing from an environment says so in its row.", focus: [262, 742, 718, 38] },
    ],
    alt: "roll secrets for a project: its keys across development, staging and production, with the one that links to its database open",
  },
  search: {
    src: search,
    ...size,
    label: "Search",
    icon: Search,
    beats: [
      { title: "Search that sleeps", body: "An Elasticsearch-compatible cluster: a day of searches, its indexes and what it cost. Asleep until the next query." },
      { title: "What people didn't find", body: "The searches that came back empty today, the most asked first.", focus: [262, 540, 384, 284] },
      { title: "Every index", body: "How many documents each holds, and the space it takes.", focus: [670, 540, 292, 284] },
    ],
    alt: "A search cluster on roll: a day of searches, the ones that found nothing, its four indexes and the month's spend",
  },
} satisfies Record<string, ShotInfo>;

export type ShotName = keyof typeof SHOTS;

/** The dashboard page that shows a product, where there is one of its own. */
const FOR: Partial<Record<string, ShotName>> = {
  postgres: "postgres",
  search: "search",
  streams: "streams",
  apps: "service",
  code: "code",
  secrets: "secrets",
};

export const shotFor = (slug: string): ShotName | undefined => FOR[slug];
