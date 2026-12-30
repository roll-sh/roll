// Bundles the main process and the preload into dist/ (CommonJS, as Electron loads them).
// Run: pnpm --filter @roll/desktop build
import { fileURLToPath } from "node:url";
import { build, type BuildOptions } from "esbuild";

const root = fileURLToPath(new URL("..", import.meta.url));
const common: BuildOptions = {
  absWorkingDir: root,
  bundle: true,
  platform: "node",
  format: "cjs",
  target: "node22",
  sourcemap: "linked",
  logLevel: "info",
  external: ["electron"],
};

await Promise.all([
  // Everything it needs goes in the bundle, electron-updater too: electron-builder can't find what a
  // dependency needs in pnpm's shared store, and leaves it out with only a line in its log.
  build({ ...common, entryPoints: ["src/main/main.ts"], outfile: "dist/main.cjs" }),
  // Sandboxed preloads may only require "electron" (and a few builtins): bundle everything else.
  build({ ...common, entryPoints: ["src/preload/preload.ts"], outfile: "dist/preload.cjs" }),
]);
