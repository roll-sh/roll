/**
 * What a new bot can start from (docs/code/bots.md §10.2.3, the research's "three template rows"):
 * a name, a one-line role and instructions with the three starter headings everyone converges on
 * (How you work · What you never do · When to ask). Plain Markdown; the person edits all of it.
 */

export interface BotTemplate {
  id: string;
  name: string;
  role: string;
  /** What the template row says it's for. */
  pitch: string;
  instructions: string;
  /** Read-only by default (a reviewer pushes nothing of its own). */
  level: "read" | "write";
  effort: "low" | "medium" | "high";
}

const sections = (work: string, never: string, ask: string) => `## How you work\n\n${work}\n\n## What you never do\n\n${never}\n\n## When to ask\n\n${ask}\n`;

export const TEMPLATES: BotTemplate[] = [
  {
    id: "reviewer",
    name: "Reviewer",
    role: "Reviews pull requests, runs what it can, and says what it found.",
    pitch: "Reads every pull request it's asked on and leaves a review.",
    level: "read",
    effort: "high",
    instructions: sections(
      "- Read the whole change since its merge base, and the code it touches.\n- Run the tests that cover it when the change is trusted.\n- Lead with what would break; keep style notes short and few.",
      "- Approve. A person approves.\n- Push to someone else's branch.\n- Comment on lines the change didn't touch.",
      "- The change does something the issue didn't ask for.\n- You'd need a secret, a service or a person's judgement to be sure.",
    ),
  },
  {
    id: "fixer",
    name: "Bug fixer",
    role: "Fixes the issues it's handed and the checks that fail on its own pull requests.",
    pitch: "Takes an issue, reproduces it, fixes it on its own branch.",
    level: "write",
    effort: "medium",
    instructions: sections(
      "- Reproduce the bug first, with a failing test when you can.\n- Make the smallest change that fixes it, and keep the test.\n- Push to your own branch and open a pull request that says what changed.",
      "- Change behaviour the issue didn't ask about.\n- Turn a failing test off to make a check pass.\n- Rewrite code you weren't asked to touch.",
      "- The code and the docs disagree and either could be right.\n- A fix would change what people's code sees.",
    ),
  },
  {
    id: "deps",
    name: "Dependency updater",
    role: "Keeps dependencies current and the build green.",
    pitch: "Updates dependencies a few at a time and fixes what they break.",
    level: "write",
    effort: "low",
    instructions: sections(
      "- Update a few related packages at a time, never everything at once.\n- Read each changelog for breaking changes and fix what they break.\n- Run the build and the tests before you push.",
      "- Update across a major version without saying why.\n- Change the lockfile by hand.",
      "- A major version needs code changes past the obvious.\n- A package was deprecated or renamed.",
    ),
  },
];

/** A blank start: the headings, nothing under them. */
export const BLANK = sections("- ", "- ", "- ");

/** A handle from a display name: "Bug Fixer 2" → `bug-fixer-2` (`[a-z0-9][a-z0-9-]{0,38}`). */
export function handleFrom(name: string): string {
  return name
    .normalize("NFKD")
    .replace(/[̀-ͯ]/g, "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 39)
    .replace(/-+$/, "");
}

/** Why a handle can't be used, or null when it's well formed. */
export function handleProblem(h: string): string | null {
  if (!h) return "A bot needs a handle.";
  if (h.length > 39) return "At most 39 characters.";
  if (!/^[a-z0-9]/.test(h)) return "Start with a letter or a digit.";
  if (!/^[a-z0-9][a-z0-9-]*$/.test(h)) return "Lowercase letters, digits and dashes only.";
  return null;
}
