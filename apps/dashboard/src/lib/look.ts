import type { ResourceView } from "./workspace-resources";

/** How a resource stands. Each kind has one function that says it, for its card and for the top of its page, so the two never disagree. */
export type Look = {
  says: string;
  /** The same without a name, for a card: a long one has no room there beside what's to press. */
  short?: string;
  /** `bad` is only what's broken. What somebody should know of and nobody has to do anything about is `quiet`. */
  tone: "good" | "quiet" | "busy" | "bad";
  /** How many it says this of: queues, groups, functions. */
  many?: number;
  /** The place on its page that has them. */
  at?: { place: string; item?: string };
  /** Somewhere else that has what to do next, as a pull request on GitHub. */
  go?: { says: string; href: string };
  /** Why nobody can say whether something is wrong inside. Said when somebody points at it, so grey never has to speak for itself. */
  why?: string;
};
/** Said of one whose own answer got lost, on its card and on its page. */
export const UNCHECKED = "roll couldn't check it";

const tones = { online: "good", idle: "quiet", starting: "busy", failed: "bad", missing: "bad", off: "quiet", closed: "quiet" } as const;
/** Their product's list doesn't say whether something is wrong inside: until that's asked, one that's on isn't called fine. */
const unsaid: ReadonlySet<string> = new Set(["queue", "stream", "sqlite", "mysql", "nosql", "repo", "tasks", "ci"]);

export function toneOf(v: { kind: string } & Pick<ResourceView, "state" | "look" | "over">): Look["tone"] {
  if (v.look) return v.look.tone;
  // One that isn't there may only not be shown to this person, and run on.
  if (v.state === "missing" && !v.over) return "quiet";
  return v.state === "online" && unsaid.has(v.kind) ? "quiet" : tones[v.state];
}
