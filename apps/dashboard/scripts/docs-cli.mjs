// Writes the command line's reference at /docs/cli from the help of the `roll` that's installed, one
// page for each group below, in src/content/docs/cli. Run it after a release of the command line:
//
//   node apps/dashboard/scripts/docs-cli.mjs            (ROLL_BIN=<path> for another build)
//
// It only asks for help, so it needs no sign-in and changes nothing on roll. What a customer on
// roll.sh can't use is left out: products that aren't open, and what only the operator of a server of
// their own needs. Then run src/lib/docs.test.ts: it finds the commands and options in the guides that
// are gone.

import { execFile } from "node:child_process";
import { readdirSync, rmSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

const ROLL = process.env.ROLL_BIN ?? "roll";
const OUT = fileURLToPath(new URL("../src/content/docs/cli/", import.meta.url));
const run = promisify(execFile);

/** The parts of `roll secrets` that have a page of their own. */
const ROTATION = "rotate rotations rotators leases databases atlas snowflake saas aws-roles aws-users clouds github-apps kubernetes kubernetes-clusters directories gateways cas public-certs ssh-cas transit totp syncs sinks backup backup-schedule keygen restore".split(" ");

/** A page: its name in the address, its title, what it's about, and the commands on it (with all below them). */
const PAGES = [
  {
    slug: "basics",
    title: "roll: install, sign in and help",
    description: "The options every roll command takes, and the commands that sign you in, set up your agents and complete commands in your shell.",
    commands: ["login", "logout", "connect", "skill", "completions"],
  },
  {
    slug: "apps",
    title: "roll up, roll logs and roll apps",
    description: "Every command for apps: deploying, logs, domains, variables, scaling, older versions, jobs and usage.",
    commands: ["up", "deploy", "logs", "domains", "apps"],
  },
  {
    slug: "sandboxes",
    title: "roll sandbox and roll agent",
    description: "Every command for sandboxes, for the agents on your own computer and for automations.",
    commands: ["sandbox", "agent"],
  },
  { slug: "redis", title: "roll redis", description: "Every command for Redis databases: create, connect, copy, go back in time and delete.", commands: ["redis"] },
  { slug: "search", title: "roll search", description: "Every command for search clusters, indexes, keys, crawlers and moving in from another search engine.", commands: ["search"] },
  {
    slug: "secrets",
    title: "roll run and roll secrets",
    description: "The commands for secrets and environments: set, read, compare, promote, import, share, tokens and history.",
    commands: ["run", "secrets"],
    but: ROTATION,
  },
  {
    slug: "secrets-rotation",
    title: "roll secrets: rotation, syncs, backups",
    description: "The roll secrets commands for credentials of other services, certificates, syncs to other platforms, leases and backups.",
    commands: ["ssh", ...ROTATION.map((c) => `secrets ${c}`)],
  },
  { slug: "previews", title: "roll preview", description: "Every command for preview environments: make one, open it, share it, read its logs and delete it.", commands: ["preview"] },
  {
    slug: "code",
    title: "roll clone, push, land and roll code",
    description: "Every command for repositories on roll: working in a checkout, changes, the merge queue, reviews, releases and bots.",
    commands: ["clone", "status", "commit", "push", "pull", "land", "log", "show", "diff", "change", "code"],
  },
  { slug: "ci", title: "roll ci", description: "Every command for CI: runs, logs, usage, GitHub Actions on roll's machines and runners of your own.", commands: ["ci"] },
  {
    slug: "access",
    title: "roll token, roll mcp and roll access",
    description: "Every command for tokens, the MCP server, approvals, and who may do what.",
    commands: ["token", "mcp", "access"],
  },
  { slug: "projects", title: "roll projects, org and invites", description: "Every command for the members of a project, organisations and invites.", commands: ["projects", "org", "invites"] },
];

/** Commands left out with all below them. */
const LEFT_OUT = [
  // Needs a shell, a disk or a network that apps on roll.sh don't have.
  /^apps (ssh|ssh-key-sign|ssh-keyscan|cp|sandbox|backups|private-network|preview-domain|proxy|data|health|function|functions|rotate-password|github|signing)\b/,
  /^preview (shell|cp|forward)\b/,
  // The same as `roll ci`.
  /^code ci\b/,
  // The operator's, or an admin's over everybody.
  /^secrets (issuer|policy|unseal|key|kms|bind|unbind|placeholders|breakglass|allow-use|decoy)\b/,
  /^access (audit|people|policy|sinks|simulate)\b/,
  /^token (enterprise|approve|deny|sponsor|confirm|client)\b/,
  /^mcp (upstream|apply|plan|export|policy|adopt)\b/,
];
/** Options that need what apps on roll.sh don't have: disks, and the databases that run as an app with one. */
const NOT_THERE = new Set(["--template", "--volume", "--as-file", "--not-file"]);
/** What a command does, where its help is about more than that. */
const SAYS = {
  "apps create": "Make an app from a repository on roll (`--repo owner/name`), a Git URL (`--git https://github.com/owner/name`, a private one with `--git-username` and its token on stdin) or an image (`--image`).",
  "apps link": "Link a Redis database (`redis <db>`) or a search cluster (`search <cluster>`) to an app: its connection variables go in, a cluster's with an API key of the link's own.",
};
/** Options of every command, said once on the first page. */
const EVERYWHERE = new Set(["--api", "--insecure-http", "--tasks-url", "--token", "--json", "--api-key", "--admin-token", "--roll-token", "--help", "--version"]);

const help = async (path) => (await run(ROLL, [...path, "-h"], { env: { ...process.env, COLUMNS: "4000" }, maxBuffer: 1 << 24 })).stdout;

/** Words for a reader on roll.sh: the first sentences, without what points into the repository or is about a server of one's own. */
function plain(text, most = 240) {
  const cleaned = text
    .replace(/\s*\[env: [^\]]*\]/g, "")
    .replace(/\s*\((?:[^()]*?)(?:docs\/[\w/.-]+\.md)(?:[^()]*)\)/g, "")
    .replace(/;? ?docs\/[\w/.-]+\.md(?:, "[^"]*")?/g, "")
    .replace(/\s*\(§[\d.]+\)/g, "")
    .replace(/\brolld\b/g, "roll")
    .replace(/ ?— ?/g, ", ")
    .replace(/[“”]/g, '"')
    .replace(/’/g, "'")
    .replace(/\s+/g, " ")
    .trim();
  // A sentence ends at a stop before a capital or a backtick, outside code and parentheses.
  const sentences = [];
  let from = 0;
  let code = false;
  let deep = 0;
  for (let i = 0; i < cleaned.length; i++) {
    const c = cleaned[i];
    if (c === "`") code = !code;
    else if (!code && "([".includes(c)) deep++;
    else if (!code && ")]".includes(c)) deep--;
    else if (!code && deep <= 0 && c === "." && /^\. [A-Z`-]/.test(cleaned.slice(i, i + 3))) {
      sentences.push(cleaned.slice(from, i + 1));
      from = i + 2;
    }
  }
  sentences.push(cleaned.slice(from));
  let out = "";
  for (const s of sentences) {
    if (/\b(operator('s)?|FIPS|fleet|ROLL_ADMIN_TOKEN|ROLL_SECRET_KEY|this server)\b/i.test(s) && out) continue;
    if (out && out.length + s.length > most) break;
    out += (out ? " " : "") + s;
  }
  return out;
}

/** The command's own options and arguments, from its help. */
function parse(text) {
  const lines = text.split("\n");
  const about = lines[0].startsWith("Usage:") ? "" : lines[0];
  const usage = lines.find((l) => l.startsWith("Usage:"))?.replace("Usage: ", "").trim() ?? "";
  const subs = [];
  const args = [];
  const options = [];
  let under = "";
  let item;
  for (const line of lines.slice(1)) {
    const heading = /^([A-Z][^:]*):$/.exec(line);
    if (heading) {
      under = heading[1];
      item = undefined;
      continue;
    }
    if (!line.trim() || !under) continue;
    if (under === "Options" || under === "Arguments") {
      const m = /^ {2,6}((?:-\w, )?--?[\w-]+(?:\.\.\.)?(?: <[^>]+>(?:\.\.\.)?| \[<[^>]+>\](?:\.\.\.)?|\[=<[^>]+>\])*|[<[][^\s]+(?:\.\.\.)?)(?:\s{2,}(.*))?$/.exec(line);
      if (m) {
        item = { name: m[1], text: (m[2] ?? "").trim() };
        (under === "Options" ? options : args).push(item);
      } else if (item) item.text += `${item.text ? " " : ""}${line.trim()}`;
    } else {
      const m = /^ {2}([a-z][\w-]*)(?:\s{2,}|$)/.exec(line);
      if (m && m[1] !== "help") subs.push(m[1]);
    }
  }
  return { about, usage, subs, args, options: options.filter((o) => ![EVERYWHERE, NOT_THERE].some((left) => left.has(/--[\w-]+/.exec(o.name)?.[0]))) };
}

/** A command and all below it, in the order its help lists them. */
async function walk(path, but = []) {
  if (LEFT_OUT.some((r) => r.test(path.join(" "))) || but.includes(path[1])) return [];
  const command = { path, ...parse(await help(path)) };
  const below = await Promise.all(command.subs.map((s) => walk([...path, s], but)));
  // One that only holds others is no command by itself.
  return [...(/<COMMAND>$/.test(command.usage) && command.subs.length ? [] : [command]), ...below.flat()];
}

const say = (name, text) => `- \`${name}\`${text ? `: ${text}` : ""}`;
function section({ path, about, usage, args, options }) {
  return [
    `## roll ${path.join(" ")}`,
    plain(SAYS[path.join(" ")] ?? about, 320).replace(/([^.!?:])$/, "$1."),
    `\`\`\`text\n${usage}\n\`\`\``,
    [...args.filter((a) => a.text), ...options].map((o) => say(o.name, plain(o.text))).join("\n"),
  ]
    .filter(Boolean)
    .join("\n\n");
}

const BASICS = `Install the command line with \`curl -fsSL https://roll.sh/install.sh | sh\` on macOS and Linux, or \`irm https://roll.sh/install.ps1 | iex\` in PowerShell on Windows. Then run \`roll login https://api.roll.sh\`. [Set up by hand](/docs/start/by-hand) has the steps.

Add \`--help\` to any command for everything it can do. These pages are made from that help, and leave out products that aren't open yet.

## Options of every command

- \`--json\`: print the answer as JSON, for a script or an agent
- \`--api <API>\`: the address of roll's API. Without it a command uses your login's, which is \`https://api.roll.sh\`. The variable \`ROLL_API_URL\` does the same
- \`--roll-token <ROLL_TOKEN>\`: use this token and not your login. The variable \`ROLL_TOKEN\` does the same, and keeps the token out of the list of running programs
- \`--help\`: what the command does and all its options`;

const { stdout: version } = await run(ROLL, ["--version"]);
for (const f of readdirSync(OUT, { withFileTypes: true })) if (f.name.endsWith(".md")) rmSync(OUT + f.name);
let count = 0;
for (const page of PAGES) {
  const commands = (await Promise.all(page.commands.map((c) => walk(c.split(" "), page.but)))).flat();
  count += commands.length;
  const text = [
    `---\ntitle: "${page.title}"\ndescription: "${page.description}"\n---`,
    ...(page.slug === "basics" ? [BASICS] : [`The ${commands.length} commands here are in version ${version.trim().split(" ").pop()} of the command line. [Options of every command](/docs/cli/basics#options-of-every-command), such as \`--json\`, aren't repeated.`]),
    ...commands.map(section),
  ].join("\n\n");
  writeFileSync(`${OUT}${page.slug}.md`, `${text}\n`);
  console.log(`${page.slug}: ${commands.length} commands, ${(text.length / 1024).toFixed(0)} KB`);
}
console.log(`${count} commands in all`);
