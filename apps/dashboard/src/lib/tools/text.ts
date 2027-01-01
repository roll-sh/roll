import { MCP_URL } from "../marketing";
import { SITE } from "../site-family";
import { EXAMPLE_WORKFLOW, exampleJobs, MACHINES, onGitHub, usd } from "./actions";
import { CRAWLERS, EXAMPLE_ROBOTS, writeRobots } from "./crawlers";
import { cronWords, nextRuns, parseCron, stamp, type Cron } from "./cron";
import { asText, defaults, dockerfile, dockerignore, STACKS, type Stack } from "./dockerfile";
import { checkEnv, EXAMPLE_ENV } from "./env";
import { EXAMPLE_LLMS, writeLlms } from "./llms";
import { clientOf, CLIENTS, writeFor, type McpServer } from "./mcp";
import { bytes, EXAMPLE_SHAPE, memory, type Shape } from "./memory";
import { bits, inTerminal, strength, type Recipe } from "./secret";
import { toolHref, TOOLS, TOOLS_INTRO, type ToolSlug } from "./tools";
import { words as aiCrawlers } from "./words/ai-crawlers";
import { words as cron } from "./words/cron";
import { words as docker } from "./words/dockerfile";
import { words as envChecker } from "./words/env-checker";
import { words as actionsCost } from "./words/github-actions-cost";
import { words as jwtDecoder } from "./words/jwt-decoder";
import { words as llmsTxt } from "./words/llms-txt";
import { words as mcpConfig } from "./words/mcp-config";
import { words as redisMemory } from "./words/redis-memory";
import { words as secretGenerator } from "./words/secret-generator";
import { READ, type Table, type Words } from "./words/type";

/**
 * The tools' pages as Markdown (lib/site-text.ts): what the page says, and the tool's answer to its
 * example. Only the server loads it. The same every time: what depends on the day takes `DAY`.
 */
const DAY = Date.UTC(2027, 0, 1);

const table = (head: readonly string[], rows: readonly (readonly (string | number)[])[]) =>
  [head, head.map(() => "---"), ...rows].map((r) => `| ${r.map((c) => String(c).replace(/\|/g, "\\|")).join(" | ")} |`).join("\n");
const facts = (t: Table) => `${t.caption}:\n\n${table(t.head, t.rows)}`;
const code = (text: string, lang = "") => `\`\`\`${lang}\n${text.trimEnd()}\n\`\`\``;

function cronExample() {
  const c = parseCron("30 8 * * 1-5") as Cron;
  const runs = nextRuns(c, "UTC", DAY, 5).map((r) => stamp(r.at, "UTC"));
  return `\`30 8 * * 1-5\` says: ${cronWords(c)} After 1 January 2027, 00:00 UTC, it runs at:\n\n${runs.map((s) => `- ${s.day} ${s.year}, ${s.time}`).join("\n")}`;
}
function costExample() {
  const bill = onGitHub(exampleJobs(DAY), 400, "free", false);
  return [
    "This workflow, run 400 times in a month in a private repository on GitHub Free:",
    code(EXAMPLE_WORKFLOW, "yaml"),
    table(["Job", "Copies", "Minutes, rounded up", "GitHub’s price a minute", "Sum"], bill.lines.map((l) => [l.job.name, l.job.copies, l.minutes.toLocaleString("en-US"), `$${MACHINES[l.job.machine].rate.toFixed(3)}`, usd(l.usd)])),
    `The plan’s included usage takes off ${usd(bill.included)}, so the month costs ${usd(bill.total)}.`,
  ].join("\n\n");
}
const envExample = () => `In an example file with ${EXAMPLE_ENV.trimEnd().split("\n").length} lines it finds:\n\n${checkEnv(EXAMPLE_ENV, "").findings.map((f) => `- Line ${f.line}: ${f.text}`).join("\n")}`;
function secretExample() {
  const recipes: [string, Recipe][] = [
    ["Password, 24 characters", { kind: "password", size: 24, symbols: false, clear: false }],
    ["Key of 32 bytes, hex", { kind: "hex", size: 32, symbols: false, clear: false }],
    ["Key of 32 bytes, base64", { kind: "base64", size: 32, symbols: false, clear: false }],
    ["UUID v4", { kind: "uuid4", size: 16, symbols: false, clear: false }],
    ["UUID v7", { kind: "uuid7", size: 16, symbols: false, clear: false }],
  ];
  return table(["What", "Random bits", "How strong", "The same in a terminal"], recipes.map(([name, r]) => [name, Math.round(bits(r)), strength(bits(r)), `\`${inTerminal(r).replace(/\s*\n\s*/g, " ")}\``]));
}
const crawlersExample = () =>
  [
    `Every AI crawler the tool knows, as its owner describes it (read on ${READ}):`,
    table(["Name in robots.txt", "Owner", "For", "What it does", "Follows robots.txt"], CRAWLERS.map((c) => [c.token, c.owner, { search: "AI search", answers: "A person’s question", training: "Training" }[c.job], c.does, c.obeys === "yes" ? "Yes" : "Maybe not, when a person asked for the page"])),
    "A robots.txt that lets search and answers in and keeps training out, with the site’s own rules kept:",
    code(writeRobots(EXAMPLE_ROBOTS, { search: true, answers: true, training: false })),
  ].join("\n\n");
const dockerExample = () =>
  (Object.keys(STACKS) as Stack[]).map((s) => `### ${STACKS[s].name}\n\n${code(asText(dockerfile(defaults(s))), "dockerfile")}`).join("\n\n") + `\n\nThe .dockerignore for Node:\n\n${code(dockerignore("node"))}`;
function memoryExample() {
  const shapes: [string, Shape][] = [
    ["Strings of 40 bytes", EXAMPLE_SHAPE],
    ["The same, with an expiry", { ...EXAMPLE_SHAPE, ttl: true }],
    ["Hashes of 20 fields, 10-byte names, 40-byte values", { ...EXAMPLE_SHAPE, type: "hash" }],
    ["Lists of 20 elements of 40 bytes", { ...EXAMPLE_SHAPE, type: "list" }],
    ["Sets of 20 members of 40 bytes", { ...EXAMPLE_SHAPE, type: "set" }],
    ["Sorted sets of 20 members of 40 bytes", { ...EXAMPLE_SHAPE, type: "zset" }],
  ];
  return `A million keys, each with a name of 20 bytes:\n\n${table(["What’s in them", "Redis 7.2", "Valkey 9.2"], shapes.map(([name, s]) => [name, bytes(memory(s, "redis-7.2").total), bytes(memory(s, "valkey-9.2").total)]))}`;
}
function mcpExample() {
  const server: McpServer = { name: "roll", remote: true, url: MCP_URL, headers: [], command: "", args: [], env: [] };
  return CLIENTS.map(({ id, name, places }) => {
    const w = writeFor(id, server);
    const files = places.map((p) => `- ${p.for}: \`${typeof p.path === "string" ? p.path : p.path.mac}\``).join("\n");
    return [`### ${name}`, ...(w.config ? [files, code(w.config, w.lang)] : []), ...(w.command ? [`In a terminal: \`${w.command}\``] : []), ...(w.steps ?? []), ...w.notes, ...(w.config ? [clientOf(id).then] : [])].join("\n\n");
  }).join("\n\n");
}

const OF: Record<ToolSlug, { words: Words; title?: string; example?: () => string }> = {
  "mcp-config": { words: mcpConfig, title: "A remote server in every client", example: mcpExample },
  "github-actions-cost": { words: actionsCost, example: costExample },
  cron: { words: cron, example: cronExample },
  "env-checker": { words: envChecker, example: envExample },
  "secret-generator": { words: secretGenerator, title: "What it makes", example: secretExample },
  "jwt-decoder": { words: jwtDecoder },
  "ai-crawlers": { words: aiCrawlers, title: "The crawlers", example: crawlersExample },
  "llms-txt": { words: llmsTxt, example: () => `For a bookshop it writes:\n\n${code(writeLlms(EXAMPLE_LLMS), "markdown")}` },
  dockerfile: { words: docker, title: "The Dockerfiles", example: dockerExample },
  "redis-memory": { words: redisMemory, example: memoryExample },
};

/** A tool's page below its title and description, or the list of them all for `/tools`. */
export function toolsText(path: string): string | undefined {
  if (path === "/tools") return [TOOLS_INTRO.lead, TOOLS.map((t) => `- [${t.name}](${SITE}${toolHref(t.slug)}): ${t.description}`).join("\n")].join("\n\n");
  const slug = TOOLS.find((t) => toolHref(t.slug) === path)?.slug;
  if (!slug) return;
  const { words: w, title = "An example", example } = OF[slug];
  return [
    w.lead,
    ...(example ? [`## ${title}`, example()] : []),
    `## ${w.read.title}`,
    ...w.read.text,
    ...(w.read.table ? [facts(w.read.table)] : []),
    `## ${w.mistakes.title}`,
    w.mistakes.list.map((m) => `- **${m.title}.** ${m.text}`).join("\n"),
    "## Questions",
    ...w.questions.map(({ q, a }) => `### ${q}\n\n${a}`),
    `Sources, read on ${READ}: ${w.sources.map((s) => `[${s.name}](${s.url})`).join(", ")}.`,
    ...(w.roll ? [`${w.roll.text} ${SITE}${w.roll.href}`] : []),
  ].join("\n\n");
}
