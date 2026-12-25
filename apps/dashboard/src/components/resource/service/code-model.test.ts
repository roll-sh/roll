import { expect, test } from "vitest";
import { buildError, printedError, theirsOf, titleFor } from "./code-model";
import type { Deploy } from "./data";

const files = [{ path: "index.ts", text: 'import { z } from "zod";\nimport "./lib/prices.ts";\nconst a = 1;\nexport default () => a;\n' }, { path: "lib/prices.ts", text: "export {};\n" }];
const err = (...text: string[]) => text.map((t, i) => ({ t: i + 1, text: t, stream: "stderr" as const }));

// What rolld kept of a real function on Node 22: a typo is live, and prints this.
test("the line of an error is found in what Node prints", () => {
  const typo = err("/app/index.ts:3", "const a = ;", "          ^", "", "SyntaxError [ERR_INVALID_TYPESCRIPT_SYNTAX]: Expression expected", "    at parseTypeScript (node:internal/modules/typescript:67:36)");
  expect(printedError(typo, files)).toMatchObject({ why: "Expression expected", at: { path: "index.ts", line: 3 } });
  const thrown = err("TypeError: Cannot read properties of null (reading 'name')", "    at parse (file:///app/node_modules/zod/index.ts:1:9)", "    at default (file:///app/index.ts:4:26)", "    at Server.<anonymous> (file:///roll/functions.mjs:106:36)");
  expect(printedError(thrown, files)).toMatchObject({ at: { path: "index.ts", line: 4 } });
  expect(printedError(err("warming up"), files)).toBeUndefined();
});

test("a package npm doesn't have is said by its name, where it's imported", () => {
  const log = ["#9 1.244 npm error code E404", "#9 1.244 npm error 404 Not Found - GET https://registry.npmjs.org/zod - Not found", "#9 1.244 npm error 404  'zod@latest' is not in this registry."].map((text) => ({ text }));
  expect(buildError(log, files)).toEqual({ why: "There's no npm package called zod", at: { path: "index.ts", line: 1 } });
});

test("somebody else's newer files are never missed", () => {
  const dep = (id: string, more: Partial<Deploy> = {}) => ({ id, trigger: "upload", status: "active", ...more }) as Deploy;
  expect(theirsOf([dep("theirs"), dep("mine")], "mine")?.id).toBe("theirs");
  expect(theirsOf([dep("bad", { status: "failed" }), dep("back", { trigger: "rollback" }), dep("mine")], "mine")).toBeUndefined();
  // Its own isn't in the list yet, unless the list was read just now: then it's older than all of it.
  expect(theirsOf([dep("theirs")], "mine")).toBeUndefined();
  expect(theirsOf([dep("theirs")], "mine", true)?.id).toBe("theirs");
});

test("two edits of one file are told apart in the list of deployments, without what was typed", () => {
  const to = (text: string) => titleFor({ base: files, from: null, files: [{ path: "index.ts", text }, files[1]], open: "index.ts" });
  expect(to(files[0].text.replace("const a = 1;", 'const a = "sk_live_1";'))).toBe("index.ts line 3 changed");
  expect(to(`${files[0].text}// a\n// b\n`)).toBe("index.ts changed, +2 −0");
});
