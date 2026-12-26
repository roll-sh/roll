// The order a built page gets its styles in (chunks.ts): of two equal rules the later one holds, so what pages
// share comes first and what a page has to itself last. A small real build.

import assert from "node:assert/strict";
import { it } from "node:test";
import { build, type Rolldown } from "vite";
import { chunkNames, styleOrder } from "../chunks.ts";

const code: Record<string, string> = {
  "/entry.js": `globalThis.pages = [() => import("/one.js"), () => import("/two.js"), () => import("/three.js")]`,
  // Its own part, with a style, runs before what it shares does.
  "/one.js": `import "/part.js"; import "/both.css"; import "/one.css"; export default 1`,
  "/part.js": `import "/part.css"; globalThis.part = 1`,
  "/two.js": `import { button } from "/button.js"; import "/both.css"; import "/two.css"; export default button`,
  "/three.js": `import { button } from "/button.js"; export default button`,
  "/button.js": `import "/button.css"; export const button = "button"`,
  ...Object.fromEntries(["both", "part", "one", "button", "two"].map((name) => [`/${name}.css`, `.x { --${name}: 1 }`])),
};

it("a page gets the styles it shares first, in one order for every page, and its own last", async () => {
  const { output } = (await build({
    configFile: false,
    root: "/",
    publicDir: false,
    css: { postcss: { plugins: [] } },
    logLevel: "error",
    plugins: [{ name: "code", enforce: "pre", resolveId: (id) => (id in code ? id : undefined), load: (id) => code[id] }, styleOrder()],
    build: {
      write: false,
      manifest: true,
      rolldownOptions: { input: "/entry.js", output: { codeSplitting: { groups: [{ name: chunkNames(), includeDependenciesRecursively: false }] } } },
    },
  })) as Rolldown.RolldownOutput;
  const text = (file: string) => String(output.flatMap((f) => (f.fileName === file && f.type === "asset" ? [f.source] : [])));
  const manifest = JSON.parse(text(".vite/manifest.json")) as Record<string, { css?: string[] }>;
  const styles = (page: string) => manifest[page].css?.map((file) => [...text(file).matchAll(/--(\w+):/g)].map(([, name]) => name).join());
  assert.deepEqual(styles("one.js"), ["both", "part,one"]);
  assert.deepEqual(styles("two.js"), ["both", "button", "two"]);
  assert.deepEqual(styles("three.js"), ["button"]);
});
