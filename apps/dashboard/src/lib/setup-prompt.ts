/**
 * The setup prompt Home copies: one message a person pastes into their coding agent (Claude Code,
 * Codex, Cursor, anything with a terminal), which then installs the roll CLI, signs it in and adds
 * roll's MCP server to itself, with no browser step. It carries a scoped token made for it
 * (docs/permissions.md), so everything here is about where that token may and may not go.
 *
 * Every command is `roll-cli`'s own and every variable is one it reads (`ROLL_API_URL`,
 * `ROLL_TOKEN`). The one thing this file makes up is where the agent keeps them: `agent.env`
 * beside `roll login`'s own `logins.json`.
 */

import { mcpUrl, withToolsets } from "./access-api";

export interface SetupInput {
  /** The web app: it serves `/install.sh` and `/install.ps1`. */
  origin: string;
  /** rolld's API, as the CLI is pointed at it. */
  api: string;
  /** The scoped token (`rlt_…`), in the clear: it's shown this once. */
  token: string;
  /** The grant it is (`/dashboard/access/tokens/<id>`). */
  grant: { id: string; name: string; expires_at: number | null; pending?: boolean };
  /** What it may do, in a sentence (its preset's description). */
  allows: string;
  /** Whether the agent asks its person before roll deletes or deploys anything; not with full access. */
  asks?: boolean;
}

/** Where the agent keeps the CLI's two variables: readable by its user only. */
export const ENV_FILE = "~/.config/roll/agent.env";

const trim = (url: string) => url.replace(/\/+$/, "");

export function setupPrompt({ origin, api, token, grant, allows, asks = true }: SetupInput): string {
  const web = trim(origin);
  const base = trim(api);
  // Search mode (docs/mcp.md, "Toolsets"): a few tools that find and run the rest, instead of
  // several hundred definitions in the agent's context and past its client's tool limit.
  const mcp = withToolsets(mcpUrl(base), [], { search: true });
  const ends = grant.expires_at ? `it stops working on ${new Date(grant.expires_at).toISOString()}` : "it doesn't expire";
  return `Set up roll for this agent: the roll CLI and roll's MCP server, both signed in with the token below. Finish it here, without a browser sign-in and without asking me to copy anything again. You have my OK to install or update the roll CLI and to add roll to this agent's own MCP settings. Leave every other setting, server and file as it is.

roll: ${web}
API: ${base}
MCP server: ${mcp}
Token: ${token}
Token id: ${grant.id} ("${grant.name}"; ${ends})

The token is a private credential I'm handing you on purpose. Never repeat it in a reply. Never put it in a URL, a log, a commit, a memory or skill file, or a shell command (arguments stay in history and other programs can read them): write it with your file tool. The one exception is your own MCP client's add command, if that client has no config file to edit.
${grant.pending ? "\nThe token waits for an admin's approval and is refused until then. Do the steps anyway; if a check answers that it's pending, say so and stop there.\n" : ""}
1. The CLI. If \`roll --version\` already works, keep it. Otherwise save ${web}/install.sh to a file, read it, and run it with sh (${web}/install.ps1 with PowerShell on Windows). It needs nothing else installed, checks what it downloads against the release's checksums, and prints where it put \`roll\`: use that path until a new shell has it on PATH.

2. Sign the CLI in. If \`roll token whoami\` already names ${base}, keep that sign-in and skip this step. Otherwise write this file with your file tool, then make it readable by me only (chmod 600, its folder 700):

   ${ENV_FILE}
   ROLL_API_URL=${base}
   ROLL_TOKEN=<the token above>

   The CLI reads both from the environment. Load the file in the same command as each roll command (\`set -a; . ${ENV_FILE}; set +a; roll …\`), and don't add it to my shell profile.

3. The MCP server. Add a server named \`roll\` to this agent, for my user rather than one project, the way this agent documents for a streamable HTTP server with a header:

   URL: ${mcp}
   Header: Authorization: Bearer <the token above>

   Keep \`?tools=search\` on the URL: it's roll's search mode, where a few tools (\`roll_find_tools\`, \`roll_run_read\`, \`roll_run\`, \`roll_run_destructive\`, \`roll_find\`) find and run any of roll's hundreds, so they neither fill your context nor pass your client's tool limit. ${asks ? "If you are Claude Code, also add `mcp__roll__roll_run_destructive` to `permissions.ask` in ~/.claude/settings.json, keeping every rule already there, so you ask me before roll deletes or deploys anything. " : ""}Prefer editing the agent's config file over a command that takes the token as an argument. If a server named roll is already there and answers, leave it. Don't start a browser authorization: the token is the sign-in.

4. Check it, changing nothing. Run \`roll token whoami\`: it should say the credential is ROLL_TOKEN and what it may do. Then, if roll's tools are loaded in this session, read the \`using-roll\` skill the server offers (skill://roll/using-roll/SKILL.md) and call \`roll_find\` once, which only reads. If the tools aren't loaded yet, say that this agent needs a restart to see them and carry on with the CLI.

What the token may do, as roll put it to me: "${allows}" An action that waits for approval is asked of me in roll: tell me it's waiting, and never look for another way around it. I can revoke the token at ${web}/dashboard/access/tokens/${grant.id}.

Then carry on with the task I gave you, if any. If I gave none, report in a few lines: the CLI (installed, signed in), the MCP server (added to the config, and whether its tools are loaded in this session, as two separate facts), and what you can now do in roll for me. roll's agents can also run on this computer (\`roll agent login\`, then \`roll agent up\`); that's a separate step with a code I approve, so only do it when I ask.`;
}

/** The same prompt with the token hidden, to show what was copied. */
export const maskToken = (prompt: string, token: string) => prompt.split(token).join(`${token.slice(0, 4)}${"•".repeat(12)}`);
