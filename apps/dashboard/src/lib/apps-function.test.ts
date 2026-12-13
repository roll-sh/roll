import { describe, expect, it } from "vitest";
import { functionProblem, importsOf, MAX_FILE_BYTES, MAX_FILES, parseHeaders, shownBody, STARTER, withImports } from "./apps-function";

describe("a function's files", () => {
  it("are refused before upload where rolld would refuse them", () => {
    const index = { path: "index.ts", text: "export default () => new Response('hi')" };
    expect(functionProblem(STARTER)).toBeNull();
    expect(functionProblem([{ path: "index.js", text: "" }, { path: "lib/util.js", text: "" }, { path: "package.json", text: "{}" }])).toBeNull();
    expect(functionProblem([{ path: "main.ts", text: "" }])).toMatch(/index\.ts/);
    expect(functionProblem([index, { path: "lib/index.ts", text: "" }].slice(1))).toMatch(/index\.ts/);
    expect(functionProblem([index, { path: "index.ts", text: "" }])).toMatch(/twice/);
    expect(functionProblem([index, ...Array.from({ length: MAX_FILES }, (_, i) => ({ path: `f${i}.ts`, text: "" }))])).toMatch(/at most 20 files/);
    expect(functionProblem([{ path: "index.ts", text: "é".repeat(MAX_FILE_BYTES / 2 + 1) }])).toMatch(/over 256 KiB/);
    for (const name of [".env", ".env.local", "server.key", "../index.ts", "a//b.ts", "api/hello.ts", "netlify/functions/x.ts"]) expect(functionProblem([index, { path: name, text: "" }]), name).not.toBeNull();
  });
});

describe("a function's imports", () => {
  const index = (text: string) => ({ path: "index.ts", text });
  const deps = (files: { path: string; text: string }[]) => JSON.parse(files.find((f) => f.path === "package.json")?.text ?? "null")?.dependencies;

  it("are the npm packages it names bare, never a path, a URL, a type or Node's own", () => {
    const text = `import { z } from "zod";
import * as fs from "node:fs";
import path from 'path';
import type { Context } from "hono";
import {
  serve,
} from "@hono/node-server/serve";
import "./lib/util.ts";
export { x } from "lodash/fp";
const dayjs = await import("dayjs");
const pg = require('pg');
import x from "https://esm.sh/thing";`;
    expect(importsOf(text)).toEqual(["@hono/node-server", "dayjs", "lodash", "pg", "zod"]);
  });

  it("write a package.json when it has none, kept in step until it's its own", () => {
    expect(withImports(STARTER)).toBe(STARTER);
    const once = withImports([index('import { z } from "zod";')]);
    expect(deps(once)).toEqual({ zod: "latest" });
    // A pinned version stays, a new import is added, and a dropped one goes.
    const pinned = once.map((f) => (f.path === "package.json" ? { ...f, text: f.text.replace('"latest"', '"3.23.8"') } : f));
    const again = withImports([index('import { z } from "zod";\nimport { Hono } from "hono";'), pinned.find((f) => f.path === "package.json")!]);
    expect(deps(again)).toEqual({ hono: "latest", zod: "3.23.8" });
    expect(withImports([index("export default () => new Response('hi')"), again.find((f) => f.path === "package.json")!])).toEqual([index("export default () => new Response('hi')")]);
    // A package.json of its own is never touched.
    const own = [index('import { z } from "zod";'), { path: "package.json", text: '{"dependencies":{}}' }];
    expect(withImports(own)).toBe(own);
  });
});

describe("a request's headers", () => {
  it("are Name: value lines", () => {
    expect(parseHeaders("Content-Type: application/json\n\nAuthorization: Bearer a:b")).toEqual({ "Content-Type": "application/json", Authorization: "Bearer a:b" });
    expect(parseHeaders("no colon")).toMatch(/isn't Name: value/);
    expect(parseHeaders("bad name: x")).toMatch(/isn't/);
  });

  it("show a JSON answer indented, and anything else, or a cut one, as it came", () => {
    expect(shownBody({ "content-type": "application/json; charset=utf-8" }, '{"a":1}', false)).toBe('{\n  "a": 1\n}');
    expect(shownBody({ "content-type": "application/json" }, '{"a":', true)).toBe('{"a":');
    expect(shownBody({ "content-type": "text/plain" }, '{"a":1}', false)).toBe('{"a":1}');
  });
});
