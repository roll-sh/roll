import type { Plugin, Rolldown } from "vite";

const ID = "virtual:card-code";

/**
 * The files each card's page is in, for the HTML of an address that opens one to ask for beside everything
 * else (components/resource/coming.tsx). Left alone they're asked for when all the code before them runs.
 *
 * The browser's code is built before the server's, which reads this: TanStack Start hands over its own list,
 * of each route's files, the same way. In development it's empty, and the page asks for its code itself.
 */
export function cardCode(): Plugin {
  let code: Record<string, string[]> = {};
  return {
    name: "roll:card-code",
    sharedDuringBuild: true,
    resolveId: (id) => (id === ID ? `\0${ID}` : undefined),
    load: (id) => (id === `\0${ID}` ? `export default ${JSON.stringify(code)}` : undefined),
    generateBundle: {
      // Once Vite has taken out the files that had only styles in them.
      order: "post",
      handler(_, bundle) {
        if (this.environment.name === "client") code = filesOf(Object.values(bundle).filter((c) => c.type === "chunk"));
      },
    },
  };
}

function filesOf(chunks: Rolldown.OutputChunk[]): Record<string, string[]> {
  const named = new Map(chunks.map((c) => [c.fileName, c]));
  /** What the first of them that `is` needs: its files, and its styles. */
  const needs = (is: (of: string) => boolean) => {
    const files = new Set(chunks.filter((c) => c.facadeModuleId && is(c.facadeModuleId)).map((c) => c.fileName));
    // The set grows while it's gone through.
    for (const f of files) for (const next of named.get(f)?.imports ?? []) files.add(next);
    for (const f of [...files]) for (const css of named.get(f)?.viteMetadata?.importedCss ?? []) files.add(css);
    return files;
  };
  // Either page that shows a card has these already.
  const project = needs((of) => of.includes("/routes/dashboard/projects/$id.tsx?"));
  const alone = needs((of) => of.includes("/routes/dashboard/open/$kind/$.tsx?"));
  const over = needs((of) => of.endsWith("/components/resource/pages.tsx"));
  return Object.fromEntries(
    chunks.flatMap((c) => {
      const kind = /\/components\/resource\/(\w+)\/page\.tsx$/.exec(c.facadeModuleId ?? "")?.[1];
      if (!kind) return [];
      const files = new Set([...over, ...needs((of) => of === c.facadeModuleId)]);
      return [[kind, [...files].filter((f) => !(project.has(f) && alone.has(f))).map((f) => `/${f}`)]];
    }),
  );
}
