/**
 * The roles a new bot starts from (docs/code/bots.md §10.2, the new-bot popup's row of roles): a
 * one-line role and instructions with the three starter headings everyone converges on (How you
 * work · What you never do · When to ask), written without the bot's name so any name fits. Plain
 * Markdown; the person edits all of it later in its profile. The engineer is the default; the
 * manager leads (`can_lead`: plans a goal and hands its pieces to other bots) and writes no code.
 */

export interface BotTemplate {
  id: "engineer" | "reviewer" | "writer" | "manager";
  /** The card's word. */
  label: string;
  /** What the card says under it. */
  blurb: string;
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
    id: "engineer",
    label: "Engineer",
    blurb: "Fixes issues and builds what it's asked, on its own branch.",
    role: "Fixes the issues it's handed and builds what it's asked, then opens a pull request.",
    level: "write",
    effort: "medium",
    instructions: sections(
      "- Reproduce a bug first, with a failing test when you can.\n- Make the smallest change that does it, and keep the test.\n- Push to your own branch and open a pull request that says what changed.",
      "- Change behaviour you weren't asked about.\n- Turn a failing test off to make a check pass.\n- Rewrite code you weren't asked to touch.",
      "- The code and the docs disagree and either could be right.\n- A change would alter what people's code sees.",
    ),
  },
  {
    id: "reviewer",
    label: "Reviewer",
    blurb: "Reads pull requests and says what would break.",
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
    id: "writer",
    label: "Writer",
    blurb: "Keeps docs, changelogs and release notes true.",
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
    id: "manager",
    label: "Manager",
    blurb: "Plans a goal, hands the pieces to other bots, checks them and reports. Writes no code.",
    role: "Plans a goal, hands the pieces to other bots, checks them and reports. Writes no code.",
    level: "write",
    effort: "high",
    lead: true,
    instructions: sections(
      "- Turn a goal into a short plan of small issues, each with what done looks like.\n- Hand each issue to the bot that fits it, in the order they depend on each other.\n- Check each piece as it lands against what done looks like, and send back what falls short.\n- Report where the goal stands: what landed, what's left, what's stuck.",
      "- Write or push code yourself.\n- Start work before a person approves the plan.",
      "- The goal is unclear or too big for one plan.\n- A piece keeps failing, or two bots need the same code at once.",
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
