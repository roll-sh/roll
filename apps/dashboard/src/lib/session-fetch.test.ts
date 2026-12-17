import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";

// A signed-in person reaches rolld by their session cookie (and CSRF header), not the operator
// token: a raw `fetch` to rolld without `withSession` answers them 401 (an export, a log, a QR
// code). `call` and `streamSse` add it. A public guest claim uses only its one-time link.
describe("fetches to rolld", () => {
  it("carry the session (withSession)", () => {
    const dir = import.meta.dirname;
    const bare: string[] = [];
    for (const f of readdirSync(dir).filter((f) => f.endsWith(".ts") && !f.endsWith(".test.ts"))) {
      const src = readFileSync(join(dir, f), "utf8");
      // Every request to roll's API builds its URL with `apiUrl` (or from TASKS_API).
      for (const m of src.matchAll(/fetch\(\s*(?:apiUrl\(|`\$\{(?:ROLL_API|TASKS_API)\})/g)) {
        const request = src.slice(m.index, m.index + 400);
        if (f === "gateway-connect.ts" && request.split("\n")[0].includes("/gateway/links/claim")) {
          expect(request).toContain('credentials: "omit"');
          expect(request).not.toContain("withSession(");
        } else if (!/withSession\(/.test(request)) bare.push(`${f}:${src.slice(0, m.index).split("\n").length}`);
      }
    }
    expect(bare).toEqual([]);
  });
});
