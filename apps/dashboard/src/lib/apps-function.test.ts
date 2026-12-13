import { describe, expect, it } from "vitest";
import { functionProblem, MAX_FILE_BYTES, MAX_FILES, STARTER } from "./apps-function";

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
