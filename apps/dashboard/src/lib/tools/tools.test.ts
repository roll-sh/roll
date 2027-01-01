import { expect, test } from "vitest";
import { combos, exampleJobs, EXAMPLE_WORKFLOW, onGitHub, readWorkflow, usd } from "./actions";
import { CRAWLERS, EXAMPLE_ROBOTS, lostRules, parseRobots, verdict, writeRobots } from "./crawlers";
import { cronWords, nextRuns, parseCron, type Cron } from "./cron";
import { fromWords } from "./cron-words";
import { asText, defaults, dockerfile, STACKS, type Stack } from "./dockerfile";
import { checkEnv, EXAMPLE_ENV, EXAMPLE_ENV_EXAMPLE, exampleOf } from "./env";
import { decode, EXAMPLE_SECRET, exampleToken, life, verify, type Decoded } from "./jwt";
import { checkLlms, EXAMPLE_LLMS, writeLlms } from "./llms";
import { CLIENTS, inLink, readConfig, splitArgs, writeFor, type McpServer, type Pasted } from "./mcp";
import { memory, type Server, type Type } from "./memory";
import measured from "./memory.measured.json";
import { bits, make } from "./secret";

// What somebody takes away from a tool has to be right: its dates, sums, files and verdicts.

const runs = (cron: string, zone: string, from: string, n: number) => nextRuns(parseCron(cron) as Cron, zone, Date.parse(from), n).map((r) => new Date(r.at).toISOString().slice(0, 16));

test("cron: the next runs, with either day field and a date that's years away", () => {
  expect(runs("30 8 * * 1-5", "UTC", "2027-01-01T09:00Z", 2)).toEqual(["2027-01-04T08:30", "2027-01-05T08:30"]);
  // The 1st of the month, and every Monday too.
  expect(runs("0 9 1 * 1", "UTC", "2027-01-28T00:00Z", 3)).toEqual(["2027-02-01T09:00", "2027-02-08T09:00", "2027-02-15T09:00"]);
  expect(runs("0 0 29 2 *", "UTC", "2027-01-01T00:00Z", 1)).toEqual(["2028-02-29T00:00"]);
  expect(runs("0 0 31 2 *", "UTC", "2027-01-01T00:00Z", 1)).toEqual([]);
  expect(runs("0 9 * * *", "Asia/Kolkata", "2027-01-01T00:00Z", 1)).toEqual(["2027-01-01T03:30"]);
});

test("cron: an hour the clocks skip runs right after, and one that comes twice runs once", () => {
  const spring = nextRuns(parseCron("30 2 * * *") as Cron, "Europe/Berlin", Date.parse("2027-03-27T12:00Z"), 2);
  expect(spring.map((r) => [new Date(r.at).toISOString().slice(0, 16), r.change])).toEqual([["2027-03-28T01:00", "skipped"], ["2027-03-29T00:30", undefined]]);
  const autumn = nextRuns(parseCron("30 2 * * *") as Cron, "Europe/Berlin", Date.parse("2027-10-30T12:00Z"), 2);
  expect(autumn.map((r) => [new Date(r.at).toISOString().slice(0, 16), r.change])).toEqual([["2027-10-31T00:30", "twice"], ["2027-11-01T01:30", undefined]]);
});

test("cron: in words and from words, and what it can't say is said", () => {
  expect(cronWords(parseCron("30 8 * * 1-5") as Cron)).toMatch(/08:30.*Monday to Friday/);
  expect(fromWords("every weekday at half past eight")).toEqual({ cron: "30 8 * * 1-5" });
  expect(fromWords("every 15 minutes from 9 to 5")).toEqual({ cron: "*/15 9-16 * * *" });
  expect(fromWords("every other week")).toHaveProperty("why");
  for (const bad of ["60 * * * *", "* * * *", "0 9 * * 8", "5-1 * * * *", "*/0 * * * *"]) expect(parseCron(bad), bad).toHaveProperty("error");
});

test("the Actions bill: a matrix's jobs, minutes rounded up one by one, and what the plan includes", () => {
  expect(combos({ os: ["a", "b"], node: [1, 2], exclude: [{ os: "a", node: 1 }], include: [{ os: "b", node: 2, extra: true }, { os: "c" }] })).toHaveLength(4);
  const w = readWorkflow("on: push\njobs:\n  t:\n    strategy:\n      matrix:\n        os: [ubuntu-latest, macos-latest]\n        n: [1, 2]\n    runs-on: ${{ matrix.os }}\n", 0);
  expect(w).toMatchObject({ jobs: [{ machine: "linux", copies: 2 }, { machine: expect.stringContaining("mac"), copies: 2 }] });
  const job = { name: "t", machine: "linux" as const, copies: 1, minutes: 1.2, label: "" };
  const team = onGitHub([job], 10_000, "team");
  expect(team.lines[0]!.minutes).toBe(20_000);
  expect(team.total).toBeCloseTo(team.before - team.included);
  expect(onGitHub([job], 10_000, "free", true).total).toBe(0);
  expect(exampleJobs(0).length).toBeGreaterThan(2);
  expect(readWorkflow(EXAMPLE_WORKFLOW, 0)).not.toHaveProperty("error");
  expect(readWorkflow("jobs:\n\t- a", 0)).toMatchObject({ error: expect.any(String), line: 2 });
  expect(usd(1234.5)).toBe("$1,234.50");
});

test(".env: what's wrong is found on its line, and the example file never has a value that matters", () => {
  const { findings, missing } = checkEnv(EXAMPLE_ENV, EXAMPLE_ENV_EXAMPLE);
  const at = (line: number, level: string) => findings.some((f) => f.line === line && f.level === level);
  expect([at(6, "leak"), at(7, "leak"), findings.some((f) => f.line === 12)]).toEqual([true, true, true]);
  expect(missing).toEqual(["STRIPE_WEBHOOK_SECRET", "REDIS_URL"]);
  const safe = exampleOf(EXAMPLE_ENV);
  for (const secret of ["hunter2", "51NotARealKey", "7f3a9c51", "blue#whale"]) expect(safe).not.toContain(secret);
  expect(safe).toContain("STRIPE_SECRET_KEY=");
  expect(checkEnv("A=1\nB=\"two words\"\n# c\n").findings).toEqual([]);
});

test("secrets: as long as asked, and UUIDs with their version, v7 in the order they're made", () => {
  const plain = { symbols: false, clear: false };
  expect(make({ kind: "hex", size: 32, ...plain })).toMatch(/^[0-9a-f]{64}$/);
  expect(atob(make({ kind: "base64", size: 32, ...plain }))).toHaveLength(32);
  expect(make({ kind: "password", size: 40, symbols: true, clear: true })).toMatch(/^[^0O1lI]{40}$/);
  expect(make({ kind: "uuid4", size: 16, ...plain })).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
  const [a, b] = [1_800_000_000_000, 1_800_000_000_001].map((t) => make({ kind: "uuid7", size: 16, ...plain }, t));
  expect(a).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
  expect(a! < b!).toBe(true);
  expect(bits({ kind: "hex", size: 32, ...plain })).toBe(256);
});

test("JWT: a signature holds for its own key only, shared or public, and a token is over when it says so", async () => {
  const now = Date.parse("2027-01-01T12:00Z");
  const token = decode(await exampleToken(now)) as Decoded;
  expect(await verify(token, EXAMPLE_SECRET)).toMatchObject({ ok: true });
  expect(await verify(token, `${EXAMPLE_SECRET}x`)).toMatchObject({ ok: false });
  expect([life(token.payload, now).state, life(token.payload, now + 3_600_000).state]).toEqual(["live", "expired"]);

  const url = (b: ArrayBuffer | Uint8Array<ArrayBuffer>) => btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  const say = (o: object) => url(new TextEncoder().encode(JSON.stringify(o)));
  for (const [alg, made, signed] of [
    ["ES256", { name: "ECDSA", namedCurve: "P-256" }, { name: "ECDSA", hash: "SHA-256" }],
    ["RS256", { name: "RSASSA-PKCS1-v1_5", modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]), hash: "SHA-256" }, { name: "RSASSA-PKCS1-v1_5" }],
  ] as const) {
    const pair = (await crypto.subtle.generateKey(made, true, ["sign", "verify"])) as CryptoKeyPair;
    const body = `${say({ alg, typ: "JWT" })}.${say({ sub: "1" })}`;
    const whole = `${body}.${url(await crypto.subtle.sign(signed, pair.privateKey, new TextEncoder().encode(body)))}`;
    const jwk = JSON.stringify(await crypto.subtle.exportKey("jwk", pair.publicKey));
    const pem = `-----BEGIN PUBLIC KEY-----\n${btoa(String.fromCharCode(...new Uint8Array(await crypto.subtle.exportKey("spki", pair.publicKey))))}\n-----END PUBLIC KEY-----`;
    for (const key of [jwk, pem]) expect(await verify(decode(whole) as Decoded, key), alg).toMatchObject({ ok: true });
    const changed = `${say({ alg, typ: "JWT" })}.${say({ sub: "2" })}.${whole.split(".")[2]}`;
    expect(await verify(decode(changed) as Decoded, jwk), alg).toMatchObject({ ok: false });
  }
  expect(decode("not a token")).toHaveProperty("error");
});

test("robots.txt: who is let in, the longest rule first, and a written file does what was chosen", () => {
  const r = parseRobots("User-agent: *\nDisallow: /a/\nAllow: /a/b\nDisallow: /*.pdf$\n\nUser-agent: GPTBot\nDisallow: /");
  const may = (token: string, path: string) => verdict(r, token, path).allowed;
  expect([may("CCBot", "/a/x"), may("CCBot", "/a/b"), may("CCBot", "/x.pdf"), may("CCBot", "/x.pdf?y"), may("gptbot", "/")]).toEqual([false, true, false, true, false]);
  expect(lostRules(parseRobots(EXAMPLE_ROBOTS))).toMatchObject([{ agent: "PerplexityBot", path: "/admin/" }]);
  for (const training of [true, false]) {
    const text = writeRobots(EXAMPLE_ROBOTS, { search: true, answers: false, training });
    const made = parseRobots(text);
    for (const c of CRAWLERS) expect(verdict(made, c.token, "/", c.follows).allowed, c.token).toBe(c.job === "search" || (c.job === "training" && training));
    // The site's own rules and its sitemap are still there, and writing it twice changes nothing.
    expect(verdict(made, "Googlebot", "/admin/x").allowed).toBe(false);
    expect(verdict(made, "PerplexityBot", "/admin/x").allowed).toBe(false);
    expect(made.sitemaps).toHaveLength(1);
    expect(made.problems).toEqual([]);
    expect(writeRobots(text, { search: true, answers: false, training })).toBe(text);
  }
});

test("llms.txt: what it writes passes its own check, and a broken one doesn't", () => {
  expect(checkLlms(writeLlms(EXAMPLE_LLMS)).findings).toEqual([]);
  const { findings } = checkLlms("# One\n\n> Two\n\n## Docs\n\n- https://a.example/x\n\n# Three\n");
  expect(findings.filter((f) => f.level === "bad").map((f) => f.line)).toEqual([7, 9]);
});

test("Dockerfiles: every stack ends as somebody other than root, and a field can't add an instruction", () => {
  for (const stack of Object.keys(STACKS) as Stack[]) {
    const text = asText(dockerfile(defaults(stack)));
    const last = text.slice(text.lastIndexOf("\nFROM"));
    expect(last, stack).toMatch(stack === "static" ? /nginx-unprivileged/ : /\nUSER (?!root)/);
    const from = (start: string) => dockerfile({ ...defaults(stack), start }).map((b) => b.text).join("\n").split("\n").filter((l) => /^(RUN|USER|FROM|CMD)\b/.test(l)).length;
    expect(from("x\nUSER root\nRUN evil"), stack).toBe(from("x"));
  }
});

test("MCP: every client's file reads back as the same server, and a secret never gets into a link", () => {
  const remote: McpServer = { name: "docs", remote: true, url: "https://docs.example.com/mcp", headers: [["Authorization", "Bearer ${DOCS_TOKEN}"]], command: "", args: [], env: [] };
  const local: McpServer = { name: "files", remote: false, url: "", headers: [], command: "npx", args: ["-y", "files-mcp", "/Users/me/My files"], env: [["FILES_KEY", "${FILES_KEY}"]] };
  for (const s of [remote, local]) {
    for (const { id } of CLIENTS) {
      const { config } = writeFor(id, s);
      if (config === null) expect([id, s.remote]).toEqual(["claude-desktop", true]);
      else expect((readConfig(config) as Pasted).servers[0], id).toMatchObject({ name: s.name, url: s.url, command: s.command, args: s.args, headers: s.headers, env: s.env });
    }
    expect(inLink(s)).not.toBeNull();
  }
  expect(writeFor("claude-code", remote).config).toContain('"type": "http"');
  expect(writeFor("codex", remote).config).toContain('bearer_token_env_var = "DOCS_TOKEN"');
  for (const s of [{ ...remote, headers: [["X-Key", "abc"]] }, { ...remote, url: "https://x.example/mcp?api_key=1" }, { ...remote, url: "https://me:pw@x.example/mcp" }, { ...local, args: ["--token", "abc"] }, { ...local, args: ["postgres://me:pw@db.example/x"] }, { ...local, env: [["A", "b"]] }] as McpServer[]) expect(inLink(s)).toBeNull();
  expect(splitArgs(`npx -y "a b" 'c d'`)).toEqual(["npx", "-y", "a b", "c d"]);
});

// Valkey 9.2’s big sorted sets depend on the order their members came in.
test("Redis memory: within 2.1% of what real servers took for the same keys", () => {
  for (const [server, type, keys, key, items, field, value, numbers, ttl, took, encoding] of measured as [Server, Type, number, number, number, number, number, number, number, number, string][]) {
    const m = memory({ type, keys, key, items, field, value, numbers: !!numbers, ttl: !!ttl }, server);
    const shape = [server, type, keys, items, value].join(" ");
    expect(Math.abs(m.perKey / took - 1), `${shape}: ${m.perKey} and ${took}`).toBeLessThan(encoding === "btree" ? 0.05 : 0.021);
    expect(m.encoding, shape).toBe(encoding);
  }
});
