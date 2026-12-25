import { afterEach, describe, expect, it, vi } from "vitest";
import { redisApi, splitArgs, type RedisDb } from "@/lib/redis-api";
import type { ProjectCan } from "@/lib/workspace-api";
import { canOf, type Can } from "../page";
import { asClient, familyOf, keysOf, rightsOf, type Db } from "./data";

const db = (id: string, parent_id: string | null = null, more: Partial<Db> = {}) => ({ id, name: id, parent_id, created_at: 1, protected: false, ...more }) as Db;

afterEach(() => void (vi.restoreAllMocks(), vi.unstubAllGlobals()));

describe("the keys of a database", () => {
  it("come as any client gets them: a part at a time, without those that went meanwhile, and one whose name isn't text says so", async () => {
    vi.spyOn(redisApi, "get").mockResolvedValue({ ...db("cache"), redis_url: "redis://x", rest_url: "https://cache.test", rest_token: "tok", replicas: [] } as unknown as RedisDb);
    const bulk = (s: string) => `$${s.length}\r\n${s}\r\n`;
    const answers = [
      `*2\r\n${bulk("7")}*0\r\n`,
      `*2\r\n${bulk("0")}*3\r\n${bulk("cart:1")}${bulk("gone")}${bulk("\xff")}`,
      "+hash\r\n:60000\r\n:88\r\n+none\r\n:-2\r\n$-1\r\n",
    ];
    const sent: unknown[] = [];
    vi.stubGlobal("fetch", async (to: string, { headers, body }: { headers: Record<string, string>; body: string }) => {
      sent.push([to, headers.authorization, JSON.parse(body)]);
      return new Response(Uint8Array.from(answers.shift()!, (c) => c.charCodeAt(0)), { headers: { "content-type": "application/octet-stream" } });
    });
    expect(await keysOf("cache", { match: "c*", type: "hash", cursor: "0" })).toEqual({
      cursor: null,
      keys: [
        { key: "cart:1", type: "hash", ttl_ms: 60_000, bytes: 88 },
        { key: "\\xff", binary: true, type: "", ttl_ms: null, bytes: 0 },
      ],
    });
    const scan = (from: string) => ["https://cache.test/", "Bearer tok", ["SCAN", from, "COUNT", "500", "MATCH", "c*", "TYPE", "hash"]];
    expect(sent).toEqual([scan("0"), scan("7"), ["https://cache.test/pipeline", "Bearer tok", ["cart:1", "gone"].flatMap((k) => [["TYPE", k], ["PTTL", k], ["MEMORY", "USAGE", k]])]]);
  });
  it("answers a command with the bytes that aren't text written out, and whole numbers as they are", async () => {
    vi.spyOn(redisApi, "get").mockResolvedValue({ ...db("cache"), redis_url: "redis://x", rest_url: "https://cache.test", rest_token: "tok", replicas: [] } as unknown as RedisDb);
    vi.stubGlobal("fetch", async () => new Response(Uint8Array.from("*4\r\n$2\r\na\xff\r\n:7\r\n:9223372036854775807\r\n$-1\r\n", (c) => c.charCodeAt(0)), { headers: { "content-type": "application/octet-stream" } }));
    expect(await asClient("cache", ["EVAL", "return 1", "0"])).toEqual(["a\\xff", 7, "9223372036854775807", null]);
  });
});

describe("a card's database and its branches", () => {
  it("has the branches of its branches, and nobody else's", () => {
    const all = [db("other"), db("cache"), db("a", "cache"), db("b", "a"), db("c", "other")];
    expect(familyOf(all, "cache").map((d) => d.id)).toEqual(["cache", "a", "b"]);
    expect(familyOf(all, "a").map((d) => d.id)).toEqual(["a", "b"]);
    expect(familyOf(all, "gone")).toEqual([]);
  });
  it("sends bytes typed in the console as the text they spell, and nothing where they spell none", () => {
    expect(splitArgs(String.raw`SET odd "caf\xc3\xa9\x00é" 'a\xff'`)).toEqual(["SET", "odd", "café\0é", "a\\xff"]);
    expect(() => splitArgs(String.raw`SET odd "\xff\xfea"`)).toThrow("nothing was sent");
  });
  it("lets a developer open and change only the branches that aren't protected", () => {
    const looks = { protected: true, can: ["read" as const], ask: [] };
    const works = { protected: false, can: ["read" as const, "write" as const, "reveal" as const], ask: [] };
    const said: ProjectCan = { project: { can: ["read"], ask: [], arrange: true, create: [] }, resources: { "redis:cache": { ...looks, environments: { open: works, protected: looks } } }, until: null, next: null };
    const may = (can: Can, mark: boolean) => { const r = rightsOf(can, db("a", "cache", { protected: mark })); return [r.contents, r.change, r.manage]; };
    const developer = canOf("redis", "developer", said, "redis:cache");
    expect([may(developer, true), may(developer, false)]).toEqual([[false, false, false], [true, true, false]]);
    expect(may(canOf("redis", "developer"), false)).toEqual([false, false, false]);
    expect(may(canOf("redis", "admin"), true)).toEqual([true, true, true]);
  });
});
