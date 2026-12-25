import { afterEach, describe, expect, test, vi } from "vitest";
import type { Binding, Exchange, Policy, Queue, Replayed } from "@/lib/queues-api";
import { sendAgain } from "./again";
import { asideRule, keepRule } from "./aside";
import { billOf, daysOf, fiveMinutes, less, loginAt, loginsOf, newLogin, othersOf, renewLogin, saveRule, type Used } from "./data";
import { presetOf, rightsOf } from "./logins";
import { madeOf } from "./new-queue";
import { failsTo, fits, keyOf, lands } from "./route";
import { fitting } from "./rules";
import { tableOf, textOf } from "./table";
import { patternOf } from "./pattern";
import { bare, comesTo, allHeaded, cameAlong, definitionsOf, failedFrom, formOf, headed, hostOpens, keptFor, isBase64, loginsGo, ranked, standing, takes, unsaid } from "./words";

const queue = (name: string, over: Partial<Queue> = {}): Queue => ({
  name, vhost: "v", type: "quorum", durable: true, auto_delete: false, exclusive: false, arguments: {}, policy: null, state: "running", messages_ready: 0, messages_unacked: 0, messages: 0, consumers: 0, bytes: 0,
  rates: { publish: 0, deliver: 0, ack: 0, redeliver: 0 }, dead_letter_exchange: null, dead_lettered: 0, is_dlq: false, ...over,
});
const five = (ready: (i: number) => number, deliver = 0) => Array.from({ length: 60 }, (_, i) => ({ t: i * 5, publish: 1, deliver, ack: deliver, ready: ready(i), unacked: 0 }));

test("a queue is red only where messages wait and nobody took one for five minutes", () => {
  const waits = queue("a", { messages_ready: 5 });
  expect(standing(waits, five(() => 5))).toEqual({ says: "Nobody reads it", bad: true });
  expect(standing(waits, five(() => 5, 1)).bad).toBeUndefined();
  expect(standing(waits, five(() => 5).slice(-10)).bad).toBeUndefined();
  expect(standing(waits).bad).toBeUndefined();
  expect(standing(queue("a", { messages_ready: 500, consumers: 2 }), five(() => 500)).bad).toBe(true);
  expect(standing(queue("a", { messages_ready: 5, is_dlq: true }), five(() => 5)).bad).toBeUndefined();
  expect(standing(queue("a", { messages_ready: 5, type: "stream" }), five(() => 5)).bad).toBeUndefined();
  expect(standing({ ...waits, unread_since: Date.now() / 1000 - 4000 }).says).toMatch(/^Nobody has read it since /);
});
test("what needs somebody comes first, then failed messages", () => {
  const list = [queue("busy", { rates: { publish: 90, deliver: 90, ack: 90, redeliver: 0 }, consumers: 1 }), queue("failed", { is_dlq: true, messages_ready: 3 }), queue("left", { messages_ready: 1 })];
  expect(ranked({ list, lately: { left: five(() => 1) } }).map((r) => r.q.name)).toEqual(["left", "failed", "busy"]);
});
test("where what waits is headed, and nothing said of a little or a moment", () => {
  expect([headed(1000, 1900, 300), headed(17_000, 16_000, 240), headed(17_000, 17_100, 300), headed(0, 500, 10)]).toEqual(["growing by 180 a minute", "falling by 250 a minute", undefined, undefined]);
  const list = [queue("a", { messages_ready: 590 }), queue("b", { messages_ready: 9 }), queue("failed", { is_dlq: true, messages_ready: 9000 })];
  expect(allHeaded({ list, lately: { a: five((i) => i * 10), failed: five((i) => i * 100) } })).toBe("growing by 120 a minute");
});

describe("sending failed messages again", () => {
  const asked: number[] = [];
  const server = (stays: number) => async (body: object) => {
    const { count } = body as { count: number };
    asked.push(count);
    const left = Array.from({ length: stays }, (_, seq) => ({ seq, why: "unroutable" as const, exchange: "shop" }));
    return { replayed: count - stays, skipped: stays, left, left_more: false, stopped: null };
  };
  test("a call at a time, and never more than there are", async () => {
    asked.length = 0;
    expect(await sendAgain(server(0), 500, {})).toMatchObject({ went: 500, stayed: 0 });
    expect(asked).toEqual([100, 100, 100, 100, 100]);
  });
  test("tries none twice: it stops where some can't go back, and says what it didn't try", async () => {
    asked.length = 0;
    expect(await sendAgain(server(2), 500, {})).toMatchObject({ went: 98, stayed: 2, untried: 400 });
    expect(asked).toEqual([100]);
  });
  test("an older server says only how many", async () => expect(await sendAgain(async () => ({ replayed: 3, skipped: 1 }) as Replayed, 4, {})).toEqual({ went: 3, stayed: 1, untried: 0, left: [], more: false, lost: false }));
});

const exchange = (name: string, type: string, args = {}): Exchange => ({ name, vhost: "v", type, durable: true, auto_delete: false, internal: false, arguments: args, bindings: 0, rates: { publish_in: 0, publish_out: 0 } });
const bind = (source: string, routing_key: string, destination: string, destination_type: Binding["destination_type"] = "queue"): Binding => ({ source, destination, destination_type, routing_key, arguments: {} });
describe("where a message lands", () => {
  test.each([
    ["order.*", "order.paid", true], ["order.*", "order", false], ["order.*", "order.paid.eu", false], ["order.#", "order", true], ["order.#", "order.paid.eu", true],
    ["#", "", true], ["#.eu", "a.b.eu", true], ["*.#.eu", "eu", false], ["a.#.b.#.c", "a.x.b.c", true], ["a.#.b.#.c", "a.x.c", false],
  ])("%s takes %s: %s", (pattern, key, is) => expect(fits(pattern, key)).toBe(is));
  const all = [exchange("shop", "topic", { "alternate-exchange": "lost" }), exchange("lost", "fanout"), exchange("later", "x-delayed-message", { "x-delayed-type": "direct" }), exchange("by", "headers")];
  const routes = [bind("shop", "order.*", "mail"), bind("shop", "order.paid", "mail"), bind("shop", "order.paid", "later", "exchange"), bind("later", "order.paid", "review"), bind("lost", "", "rest"), bind("later", "order.paid", "shop", "exchange"), bind("shop", "x", "by", "exchange")];
  test("through exchanges bound to each other, each queue once, and round in a circle", () => expect(lands("shop", "order.paid", all, routes)).toMatchObject({ queues: ["mail", "review"], unsure: false }));
  test("to the exchange for what no route takes", () => expect(lands("shop", "stock", all, routes).queues).toEqual(["rest"]));
  test("a key doesn't say what an exchange by headers does", () => expect(lands("shop", "x", all, routes)).toMatchObject({ queues: [], unsure: true }));
  test("a route with no key takes everything only where the exchange doesn't ask for one", () => {
    const listed = (type: string, args = {}) => keyOf(bind("x", "", "mail"), exchange("x", type, args));
    expect(["fanout", "topic", "direct"].map((type) => listed(type))).toEqual(["Everything", "No key", "No key"]);
    expect(listed("x-delayed-message", { "x-delayed-type": "fanout" })).toBe("Everything");
    expect(keyOf(bind("x", "", "mail"))).toBe("No key");
  });
  test("failed messages", () => {
    expect(failsTo({ dead_letter_exchange: null }, null, all, routes)).toBeNull();
    expect(failsTo({ dead_letter_exchange: "" }, "mail.failed", all, routes)?.queues).toEqual(["mail.failed"]);
    expect(failsTo({ dead_letter_exchange: "lost" }, null, all, routes)?.queues).toEqual(["rest"]);
    const list = [queue("a", { dead_letter_exchange: "", arguments: { "x-dead-letter-routing-key": "f" } }), queue("b", { dead_letter_exchange: "lost" }), queue("f"), queue("rest")];
    expect(failedFrom("f", list, routes)).toEqual(["a"]);
    expect(failedFrom("rest", list, routes)).toEqual(["b"]);
  });
});

test("a new queue sets its failed messages aside in one of its own", () => {
  const it = { name: "mail", type: "quorum", fails: "own", to: "", tries: 5, keeps: 0, temporary: true, ends: true, more: {} } as const;
  expect(madeOf(it)).toMatchObject({ first: { name: "mail.failed" }, queue: { durable: true, auto_delete: false, arguments: { "x-dead-letter-exchange": "", "x-dead-letter-routing-key": "mail.failed", "x-delivery-limit": 5 } } });
  expect(madeOf({ ...it, type: "stream", keeps: 7 * 86_400_000 })).toMatchObject({ first: null, queue: { arguments: { "x-max-age": "7D" } } });
});
test("a table is read and written as lines", () => {
  const table = { "x-max-length": 10, name: "a: b", text: "10", on: true };
  expect(tableOf(textOf(table))).toEqual({ table });
  expect(tableOf('{"a": [1]}').table).toEqual({ a: [1] });
  expect(tableOf("nothing").wrong).toBeTruthy();
});
test("what a login may do", () => {
  expect(presetOf({ configure: "^$", write: "", read: ".*" })).toBe("read");
  expect(rightsOf({ configure: "", write: "", read: "^stock\\..*" })).toBe("Reads stock.…");
  expect(["^stock", "^stock\\.sync$", "^(a|b)", "stock", "^a.b"].map(takes)).toEqual(["stock…", "stock.sync", "^(a|b)", "stock", "^a.b"]);
  expect(rightsOf({ configure: "", write: "", read: "" })).toBe("Nothing");
});
test("how many a rule is about", () => {
  const list = [{ name: "report.a", type: "classic" }, { name: "report.b", type: "quorum" }] as const;
  expect(fitting("^report", "quorum_queues", list, [])).toEqual({ queues: 1, exchanges: 0 });
  expect(fitting("(", "all", list, [])).toBeNull();
});
test("patterns and base64 as the server takes them", () => {
  expect(patternOf("(?i)^stock")?.test?.("STOCK.sync")).toBe(true);
  expect(patternOf("^stock(")).toBeNull();
  expect([isBase64("aGVs bG8="), isBase64("aGVsbG8"), isBase64("not base64!")]).toEqual([true, false, false]);
});
test("a pattern takes what a regular expression takes, and none stops the tab", () => {
  const names = ["", "a", "ab", "abc", "report.daily", "reports", "x-report.1", "stock_7", "a/b", "[x]", "aaaa", "tab\there", "A1"];
  for (const p of ["", "^", "a", "^a$", "^$", "a|b", "^(a|ab)(c|bcd)?$", "^report\\.", "report\\.\\w+$", "[a-c]{2,3}", "^[^a]", "^a{4}$", "^a{2,}$", "(?:ab)*c", "^(?<n>a+)+$", "\\bdaily\\b", "\\d", "\\[x\\]", "^.*$", "a*?b", "\\Bb", "[\\]\\d]", "(a*)*$", "/", "\\s"])
    expect([p, names.map((n) => patternOf(p)!.test!(n))]).toEqual([p, names.map((n) => new RegExp(p).test(n))]);
  const from = performance.now();
  expect(patternOf("^(a+)+$")!.test!("a".repeat(200) + "b")).toBe(false);
  expect(patternOf("(.*)*(.*)*(.*)*=")!.test!("a".repeat(255))).toBe(false);
  expect(performance.now() - from).toBeLessThan(500);
  expect(["(?=a)", "(a)\\1", "a{", "\\q["].map(patternOf)).toEqual([null, null, null, null]);
  // How the server reads these isn't known here: a rule with one counts as about every queue.
  expect(["\\pL", "[[:alpha:]]", "((a{99}){99}){99}", "(){4294967295}", "(?:(?:){9999}){9999}", "[^]a]", "\\<a", "(?P<n>a)", "a**", "^*", "a{2}{3}", "\\b{start}", "😀?"].map(patternOf)).toEqual(Array(13).fill({}));
  expect(fitting("\\pL", "all", [{ name: "a", type: "classic" }], [])).toBeUndefined();
  // The server knows more letters than a browser does: "ä" may be one.
  expect(["^\\w+$", "^\\W$", "[^\\w]", "a\\b", "^ä$", "^.$", "^b", "\\bx"].map((p) => patternOf(p)!.test!("ä"))).toEqual([undefined, undefined, undefined, false, true, true, false, false]);
  expect(fitting("^\\w+$", "all", [{ name: "ä", type: "classic" }, { name: "a", type: "classic" }], [])).toBeUndefined();
});
test("no login for another server is said, or saved without being asked for", () => {
  expect(["amqps://u:p@h:5671/v?x=1", "amqp://h/%2F?password=s&password=t&x=1", "amqp://", "jobs"].map(bare)).toEqual(["amqps://h:5671/v?x=1", "amqp://h/%2F?x=1", "amqp://", "jobs"]);
  expect(unsaid("GET https://admin:pw@rabbit:15671/api/overview: no answer")).toBe("GET https://rabbit:15671/api/overview: no answer");
  // A login that can't be told from the rest takes the whole address with it.
  for (const a of ["amqp://u:p?x@h", "amqp://u:12#ab@h", "amqp://u:p@x@h", "amqp://u#1:p@h", "amqp://u:12/ab@h", "https:///u:pw@h", "amqp://u:p@h amqp://v:q@i"]) {
    expect(bare(a)).toBe("(address left out, it may have a login in it)");
    const { file } = definitionsOf({ parameters: [{ component: "shovel", name: "m", value: { "src-uri": a } }] }, false);
    expect(JSON.stringify(file)).not.toContain("@");
  }
  expect(unsaid(`no answer from amqp://u:p w'"<x@h/v, twice`)).not.toMatch(/p w|<x/);
  const all = { users: [{ name: "a", password_hash: "x" }], parameters: [{ component: "shovel", name: "m", value: { "src-uri": ["amqp://u:p@h/v"], "dest-uri": "amqp://" } }, { component: "shovel", name: "n", value: { "src-uri": "amqp://" } }] };
  expect(definitionsOf(all, true)).toEqual({ file: all, held: 1 });
  expect(JSON.stringify(definitionsOf(all, false))).not.toContain("u:p");
  // Names stay as they are, or the file makes other queues when it's loaded.
  const names = { queues: [{ name: "jobs?" }], parameters: [{ component: "shovel", name: "jobs?", value: { "src-uri": " amqp://u:p@h/v", "src-queue": "jobs?", "dest-queue": "a@b&", "dest-exchange-key": "x?password=1&" } }] };
  expect(definitionsOf({ parameters: [{ value: { password: "x" } }] }, false)).toEqual({ file: { parameters: [{ value: { password: "(left out)" } }] }, held: 1 });
  expect(definitionsOf(names, false).file).toEqual({ ...names, parameters: [{ ...names.parameters[0], value: { ...names.parameters[0]!.value, "src-uri": "amqp://h/v" } }] });
});
test("a message as its bytes", () => {
  expect(formOf("hé", false, "hex")).toBe("68 c3 a9");
  expect(formOf("aMOp", true, "hex")).toBe("68 c3 a9");
  expect(formOf("hé", false, "base64")).toBe("aMOp");
});
test("days and a month's bill come from what was charged", () => {
  const DAY = 86_400;
  const today = Date.parse("2026-12-10T00:00:00Z") / 1000;
  const day = (n: number, usd: number) => ({ day: today - n * DAY, published: DAY, delivered: 0, stored_bytes: 1, connection_hours: 24, usd });
  const used = { daily: [day(2, 1), day(1, 1), { ...day(0, 0.5), published: DAY / 2, connection_hours: 12 }], pricing: { usd_per_million_messages: 0, usd_per_gb_month: 0, usd_per_connection_hour: 0, basis: "" } } as Used;
  const noon = today + DAY / 2;
  const { series } = daysOf(used, "7d", noon);
  expect(series.messages_in).toEqual([null, null, null, null, DAY, DAY, DAY / 2]);
  expect(series.connections?.at(-1)).toBe(1);
  // Two apps that connected a minute ago are there now, though they're none of a day.
  expect(daysOf(used, "7d", noon, { connections: 2, stored_bytes: 9 }).series).toMatchObject({ connections: [null, null, null, null, 1, 1, 2], stored_bytes: [null, null, null, null, 1, 1, 9] });
  expect(daysOf(used, "90d", noon).series.messages_in?.slice(-4)).toEqual([null, DAY, DAY, DAY / 2]);
  expect(daysOf(used, "90d", noon).series.messages_in).toHaveLength(90);
  expect(billOf(used, "2026-12", noon)).toMatchObject({ total_usd: 2.5 });
  expect(billOf(used, "2026-11", noon)).toMatchObject({ total_usd: 0, projected_usd: null });
});

test("a number is said with its unit, and never rounded to another time", () => {
  expect([1500, 5000, 60_000, 5_400_000, 36 * 3_600_000, 7 * 86_400_000].map(keptFor)).toEqual(["1.5 seconds", "5 seconds", "1 minute", "90 minutes", "36 hours", "7 days"]);
  expect(comesTo("x-delay", 5000)).toBe("5 seconds");
  expect(comesTo("x-max-length-bytes", 104857600)).toBe("100 MB");
  expect(comesTo("max-age", "7D")).toBe("7 days");
  expect(comesTo("delivery-limit", -1)).toBeUndefined();
  expect(comesTo("tenant", 5)).toBeUndefined();
});

describe("something new never takes the place of what has its name", () => {
  afterEach(() => vi.unstubAllGlobals());
  const sent: string[] = [];
  const server = (has: unknown) =>
    vi.stubGlobal("fetch", async (_: string, init?: RequestInit) => {
      if (init?.method && init.method !== "GET") sent.push(String(init.body));
      return Response.json(init?.method && init.method !== "GET" ? { user: "mailer", password: "p", urls: {} } : has);
    });
  test("a login, also one that can use no host", async () => {
    server([{ name: "mailer", tags: [], permissions: [] }]);
    await expect(newLogin({ name: "v" }, "mailer")).rejects.toThrow("can't use any host");
    expect(sent).toEqual([]);
    await newLogin({ name: "v" }, "other");
    expect(sent.splice(0).map((b) => JSON.parse(b))).toEqual([{ user: "other", only_new: true }]);
  });
  test("a login, where nobody can say whether it's there", async () => {
    vi.stubGlobal("fetch", async () => Response.json({ error: "no" }, { status: 403 }));
    await expect(newLogin({ name: "v" }, "mailer")).rejects.toThrow("can't be told");
    server([{ name: "mailer", tags: [], permissions: [] }]);
    await expect(newLogin({ name: "v" }, "mailer")).rejects.toThrow("can't use any host");
    expect(sent).toEqual([]);
  });
  test("a rule, but one that's changed is", async () => {
    server([{ vhost: "v", name: "size", operator: false }]);
    const rule = { pattern: ".*", apply_to: "queues", definition: {}, priority: 0 };
    await expect(saveRule({ name: "v" }, "size", rule, true)).rejects.toThrow("a rule called size already");
    expect(sent).toEqual([]);
    await saveRule({ name: "v" }, "size", rule, false);
    expect(sent.splice(0).map((b) => JSON.parse(b).only_new)).toEqual([undefined]);
  });
});

test("the last five minutes leave out what nobody said, and hold on to nothing for long", () => {
  const five = fiveMinutes([{ t: 1000, in: 7, out: 6 }], [{ t: 1096, waiting: 3 }], 1098);
  expect(five).toHaveLength(60);
  expect(five.at(-1)).toEqual({ t: 1100, in: null, out: null, waiting: 3 });
  expect(five.filter((m) => m.in === 7).map((m) => m.t)).toEqual([1000, 1005, 1010]);
});

test("keeping a queue's failed messages leaves what its rule sets, for it and for the others", () => {
  const rule = (o: Partial<Policy>): Policy => ({ vhost: "v", name: "short", pattern: "^jobs", apply_to: "all", definition: { "message-ttl": 1000, "alternate-exchange": "lost" }, priority: 3, operator: false, ...o });
  const to = { "dead-letter-exchange": "", "dead-letter-routing-key": "jobs.a.failed" };
  // Only one rule counts for a queue: the new one goes first, and says what the other did.
  expect(asideRule({ name: "jobs.a", policy: "short" }, "jobs.a.failed", [rule({})])).toEqual({ name: "jobs.a.failed", isNew: true, from: "short", rule: { pattern: "^jobs\\.a$", apply_to: "queues", priority: 4, definition: { "message-ttl": 1000, ...to } } });
  // One that's for this queue alone is changed itself.
  const own = rule({ name: "mine", pattern: "^jobs\\.a$", apply_to: "queues", definition: { "max-length": 5 } });
  expect(asideRule({ name: "jobs.a", policy: "mine" }, "jobs.a.failed", [own])).toMatchObject({ name: "mine", isNew: false, rule: { priority: 3, definition: { "max-length": 5, ...to } } });
  expect(asideRule({ name: "jobs.a", policy: null }, "jobs.a.failed", [rule({ name: "jobs.a.failed" })])).toMatchObject({ name: "jobs.a.failed-2", isNew: true, rule: { priority: 0, definition: to } });
});
test("a rule for many queues doesn't delete failed messages where they're kept", () => {
  const rule = (o: Partial<Policy>): Policy => ({ vhost: "v", name: "short", pattern: "^jobs", apply_to: "all", definition: { "message-ttl": 1000 }, priority: 3, operator: false, ...o });
  const kept = { name: "jobs.a.failed", type: "quorum" as const };
  const own = { pattern: "^jobs\\.a\\.failed$", apply_to: "queues", priority: 4 };
  expect(keepRule(kept, [rule({})])).toMatchObject({ from: "short", name: "jobs.a.failed.kept", rule: { ...own, definition: { overflow: "drop-head" } } });
  expect(keepRule(kept, [rule({ definition: { "message-ttl": 1000, "delivery-limit": 4 } })]).rule?.definition).toEqual({ "delivery-limit": 4 });
  // Nothing to do where the rule that counts deletes nothing, or it's for others.
  expect(keepRule(kept, [rule({}), rule({ name: "first", priority: 9, definition: { "delivery-limit": 4 } })]).rule).toBeUndefined();
  // One above it that may not fit doesn't hide it.
  for (const pattern of ["^\\pL+-report", "^*"]) expect(keepRule(kept, [rule({}), rule({ name: "x", pattern, priority: 9, definition: { "delivery-limit": 4 } })])).toMatchObject({ from: "short", rule: { priority: 10, definition: { overflow: "drop-head" } } });
  expect(keepRule(kept, [rule({ pattern: "^*" })])).toMatchObject({ from: "short" });
  expect(keepRule(kept, [rule({ pattern: "^mail" }), rule({ apply_to: "classic_queues" })]).rule).toBeUndefined();
  expect(keepRule(kept, [rule({ name: "limit", operator: true })])).toEqual({ stays: "limit" });
});
test("protecting a host asks about each login of its own, and names what nobody here can end", () => {
  const login = (name: string, link = false) => ({ name, link, configure: ".*", write: ".*", read: ".*", made_by: link ? null : "usr_3", made_ms: null });
  const host = { ref: "vh_1", name: "receipts" };
  const { goes, also } = hostOpens(
    { logins: [login("api"), login("roll-k7m2qpxwe4ab", true)], more_logins: 2, tokens: [{ id: "t1", name: "ci", login: "api" }, { id: "t2", name: "old", login: "elsewhere" }], webhooks: [{ name: "w", queue: "invoice", to: "hooks.example.com", login: "api" }, { name: "x", queue: "stock", to: null, login: null }] },
    (name) => loginAt(host, name),
    () => "Made by lee",
  );
  expect(goes).toEqual([{ name: "api", end: "/v1/queues/vhosts/vh_1/logins/api", says: "Made by lee, has 1 key for the HTTP API, sends invoice to hooks.example.com" }]);
  expect(also).toEqual(["1 login that Secrets made for linked apps goes on opening it.", "2 logins of several hosts go on opening it. Only the people who run this roll can end those.", "1 key for the HTTP API of those goes on too.", "Messages go on from stock to a web address."]);
});
test("a host moved here says which logins came along, and which of them can only be deleted", () => {
  const login = (name: string, before: boolean, link = false) => ({ name, link, before, configure: ".*", write: ".*", read: ".*" });
  expect(cameAlong([login("api", false), login("roll-k7m2qpxwe4ab", false, true)])).toBeUndefined();
  expect(cameAlong([login("api", true), login("mine", false)])?.says).toBe("The login api is from before this host was moved to this project. Whoever has its password still gets in.");
  expect(cameAlong([login("roll-aaaaaaaaaaaa", true, true)])?.todo).toBe("It was made for an app that's linked there. Delete it to keep that app out.");
  expect(cameAlong([login("api", true), login("ci", true)])?.says).toBe("2 logins are from before this host was moved to this project. Whoever has their passwords still gets in.");
});
test("a new password goes by the host's own route where the server has one, and says that apps go only when asked", async () => {
  const asked: [string, string, unknown][] = [];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    asked.push([init.method!, String(url).replace(/^https?:\/\/[^/]+/, ""), JSON.parse(String(init.body))]);
    return new Response(JSON.stringify({ user: "api", password: "theirs", urls: {} }), { headers: { "content-type": "application/json" } });
  });
  const login = { name: "api", link: false, own: true, configure: "", write: ".*", read: "" };
  await renewLogin({ ref: "vh_1", name: "shop" }, { ...login, tags: [] }, true, "mine");
  await renewLogin({ ref: "vh_1", name: "shop" }, { ...login, tags: [], own: false }, false, "mine");
  await renewLogin({ name: "shop" }, login, false, "mine");
  // One that somebody chose is what it gets.
  await renewLogin({ ref: "vh_1", name: "shop" }, { ...login, tags: [] }, false, "chosen", true);
  expect(asked).toEqual([
    ["POST", "/v1/queues/vhosts/vh_1/credentials", { user: "api", disconnect: true }],
    ["PUT", "/v1/queues/users/api", { password: "mine" }],
    ["POST", "/v1/queues/vhosts/shop/credentials", { user: "api" }],
    ["PUT", "/v1/queues/users/api", { password: "chosen" }],
  ]);
  vi.unstubAllGlobals();
});
test("any changed right but to everything counts as less, as the server has it", () => {
  const r = (read: string, write = ".*") => ({ configure: "", write, read });
  expect([less(r("^a$"), r("^a$")), less(r("^a$"), r(".*")), less(r(".*"), r("^a$")), less(r("^a$"), r("^b$")), less(r("^a$"), r(".*", ""))]).toEqual([false, false, true, true, true]);
});
test("a host's logins are found by its name, and only its own say who made them", () => {
  const all = { configure: "", write: ".*", read: "" };
  const users = [{ name: "api", tags: [], permissions: [{ vhost: "receipts", ...all }] }, { name: "both", tags: ["monitoring"], permissions: [{ vhost: "receipts", ...all }, { vhost: "other", ...all }] }, { name: "else", tags: [], permissions: [{ vhost: "other", ...all }] }];
  const { list } = loginsOf(users as unknown as Parameters<typeof loginsOf>[0], "receipts", { logins: [{ name: "api", link: false, made_by: "usr_3", ...all }], more: 1 });
  expect(list.map((l) => [l.name, l.own, l.elsewhere, l.made_by])).toEqual([["api", true, false, "usr_3"], ["both", false, true, undefined]]);
  // Those of other hosts can be let in here too, and one that's here can't be again.
  expect(othersOf(users as unknown as Parameters<typeof othersOf>[0], "receipts").map((u) => u.name)).toEqual(["else"]);
  // Deleting the host is asked with how many logins go with it, where they go with it.
  expect([loginsGo(true, { list }), loginsGo(true), loginsGo(false, { list })]).toEqual(["1 login that only works here is deleted too. ", "The logins that only work here are deleted too. ", ""]);
});
