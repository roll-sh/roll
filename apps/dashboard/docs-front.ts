import { readFile } from "node:fs/promises";
import type { Plugin } from "vite";

/**
 * `page.md?front`: a docs page's front matter as an object, without its text. The docs' navigation and
 * every public page's list of pages (lib/docs.ts) need the titles; the text loads only on the server.
 */
export function docsFront(): Plugin {
  return {
    name: "docs-front",
    enforce: "pre",
    async load(id) {
      if (!id.endsWith(".md?front")) return;
      const file = id.slice(0, -"?front".length);
      this.addWatchFile(file);
      return { code: `export default ${JSON.stringify(frontOf(await readFile(file, "utf8")).front)}`, moduleType: "js" };
    },
  };
}

/** A page's front matter (`key: "value"` lines between `---`), and its text below. */
export function frontOf(source: string): { front: Record<string, string>; text: string } {
  const m = /^---\n([\s\S]*?)\n---\n/.exec(source);
  if (!m) return { front: {}, text: source };
  const front = Object.fromEntries(
    m[1].split("\n").map((l) => {
      const at = l.indexOf(":");
      const value = l.slice(at + 1).trim();
      return [l.slice(0, at).trim(), value.startsWith('"') ? (JSON.parse(value) as string) : value];
    }),
  );
  return { front, text: source.slice(m[0].length).trim() };
}
