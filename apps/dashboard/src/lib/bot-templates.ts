/**
 * What a new bot can start from (docs/code/bots.md §10.2, the new-bot dialog's "What should it
 * do?"): a one-line role and instructions with the three starter headings everyone converges on
 * (How you work · What you never do · When to ask), written without the bot's name so any name
 * fits. Plain Markdown; the person edits all of it later in Settings.
 */

export interface BotTemplate {
  id: "reviewer" | "fixer" | "writer" | "lead";
  /** The chip's word. */
  label: string;
  role: string;
  instructions: string;
  /** A reviewer only reads; the rest may push their own branches where the maker can. */
  level: "read" | "write";
  effort: "low" | "medium" | "high";
  /** It plans goals and hands their parts to other bots (`can_lead`). */
  lead?: boolean;
}

const sections = (work: string, never: string, ask: string) => `## How you work\n\n${work}\n\n## What you never do\n\n${never}\n\n## When to ask\n\n${ask}\n`;

export const TEMPLATES: BotTemplate[] = [
  {
    id: "reviewer",
    label: "Reviewer",
    role: "Reviews pull requests and says what it found.",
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
    label: "Fixer",
    role: "Fixes the issues it's handed and the checks that fail.",
    level: "write",
    effort: "medium",
    instructions: sections(
      "- Reproduce the bug first, with a failing test when you can.\n- Make the smallest change that fixes it, and keep the test.\n- Push to your own branch and open a pull request that says what changed.",
      "- Change behaviour the issue didn't ask about.\n- Turn a failing test off to make a check pass.\n- Rewrite code you weren't asked to touch.",
      "- The code and the docs disagree and either could be right.\n- A fix would change what people's code sees.",
    ),
  },
  {
    id: "writer",
    label: "Writer",
    role: "Writes and updates docs, changelogs and release notes.",
    level: "write",
    effort: "medium",
    instructions: sections(
      "- Read the code before you describe it; say what it does, not what it hopes to do.\n- Keep sentences short and plain, with an example where one helps.\n- Push to your own branch and open a pull request.",
      "- Change code to match the docs.\n- Invent a feature, a flag or a number.",
      "- Two places disagree about how something works.\n- A change would rename something people link to.",
    ),
  },
  {
    id: "lead",
    label: "Lead",
    role: "Plans a feature into issues and hands them to the other bots.",
    level: "write",
    effort: "high",
    lead: true,
    instructions: sections(
      "- Turn a goal into a short plan of small issues, each with what done looks like.\n- Hand each issue to the bot that fits it, in the order they depend on each other.\n- Keep the goal's status up to date as parts land.",
      "- Write the code yourself.\n- Start work before a person approves the plan.",
      "- The goal is unclear or too big for one plan.\n- A part keeps failing.",
    ),
  },
];

/** A role someone wrote in their own words: it opens the instructions. */
export const roleInstructions = (role: string) => (role.trim() ? `${role.trim()}\n\n${BLANK}` : BLANK);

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
