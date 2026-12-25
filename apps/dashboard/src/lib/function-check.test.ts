import { expect, test } from "vitest";
import { loadParser, mistakesIn, stops } from "./function-check";

const parser = await loadParser();
const check = (files: Record<string, string>) => mistakesIn(parser, Object.entries(files).map(([path, text]) => ({ path, text })));
const OK = 'import { tax } from "./lib/tax.ts";\nexport default (r: Request): Response => new Response(String(tax(1)));\n';
const TAX = "type Rate = { at: number };\nexport const tax = (n: number, r?: Rate) => n * (r?.at ?? 0.2);\n";

test("code that Node runs passes, types and all", () => {
  expect(check({ "index.ts": OK, "lib/tax.ts": TAX, "package.json": "{}" })).toEqual([]);
});

test("a mistake in a file the function runs stops the deploy, with its line", () => {
  const [m] = check({ "index.ts": OK, "lib/tax.ts": TAX + "const x = ;\n" });
  expect(m).toMatchObject({ path: "lib/tax.ts", line: 3 });
  expect(stops(m)).toBe(true);
  // Right TypeScript, but Node only takes types away.
  expect(stops(check({ "index.ts": "enum A { b }\n" + OK, "lib/tax.ts": TAX })[0])).toBe(true);
});

test("a mistake in a file nothing runs doesn't stop it", () => {
  const [m] = check({ "index.ts": OK, "lib/tax.ts": TAX, "notes.ts": "const x = ;" });
  expect(m).toMatchObject({ path: "notes.ts", line: 1 });
  expect(stops(m)).toBe(false);
});
