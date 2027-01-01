import { availableParallelism } from "node:os";
import { fileURLToPath } from "node:url";
import { defineConfig } from "vitest/config";
import { cardCode } from "./card-code.ts";
import { docsFront } from "./docs-front.ts";

/**
 * `pnpm --filter dashboard test`: the pure logic in node (`*.test.ts`) and React components in
 * jsdom with Testing Library (`*.test.tsx`).
 *
 * vmThreads gives every file a fresh context (no state leaks between files) without setting up a
 * worker and jsdom per file: 18 s instead of 39 s for the suite on 4 cores. Keep at most four
 * workers resident alongside the dev server. Component tests get 15 s because rendering
 * a whole page can take over 5 s on a busy machine.
 */
export default defineConfig({
  plugins: [cardCode(), docsFront()],
  resolve: { alias: { "@": fileURLToPath(new URL("./src", import.meta.url)) } },
  test: {
    pool: "vmThreads",
    maxWorkers: Math.min(4, availableParallelism()),
    projects: [
      { extends: true, test: { name: "node", environment: "node", include: ["src/**/*.test.ts"] } },
      {
        extends: true,
        test: { name: "dom", environment: "jsdom", include: ["src/**/*.test.tsx"], setupFiles: ["./src/test/setup-dom.ts"], testTimeout: 15_000 },
      },
    ],
  },
});
