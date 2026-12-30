import type { Plugin, Rolldown } from "vite";

/**
 * Which file each module of the browser's code goes in (docs/dashboard-polish.md, "Loading").
 *
 * Left alone, the bundler writes a file for every set of pages that has the same modules in common: over a
 * thousand, most of them tiny, and three hundred of them for one opened card. A file is a request, so modules
 * that are mostly needed together share one, as long as what a page then loads for nothing (`bytes`) weighs
 * less than the requests that saves (`A_FILE`).
 *
 * A file has the names of all it loads in it, also of what it only loads later, and its own name comes from
 * what's in it. So one changed page gives a new name to every file on the way to it. Modules that load nothing
 * later, nor anything they import, are therefore never in one file with those that do, and a release that
 * doesn't touch them leaves their files as they were in everybody's browser.
 */

/** What one more request counts for, in bytes of code. */
const A_FILE = 4 * 1024;
/** How much each first load counts: one with a budget (weight-budget.json), what people open most, a page (what Home opens by itself too), and what's loaded when it's needed. */
const BUDGET = 60;
/** A repository's page and a change's: public, what someone outside the team sees first, so they take on the least that only other pages need. */
const REPO = 90;
const OFTEN = 6;
const PAGE = 1;
const LATER = 0.2;

type Info = Rolldown.ModuleInfo;
type Get = (id: string) => Info | null;
/** Modules every one of the same loads needs. */
type Part = { kind: string; modules: string[]; bytes: number; in: Uint8Array };

const isStyle = (id: string) => id.endsWith(".css");
const isPackage = (id: string) => id.startsWith("\0") || id.includes("/node_modules/");
const ICONS = /\/lucide-react\/dist\/esm\/lucide-react\.\w+$/;

export function chunkNames(): (id: string, context: { getModuleInfo: Get }) => string | null {
  let names: Map<string, string> | undefined;
  return (id, context) => (names ??= plan(id, (of) => context.getModuleInfo(of))).get(id) ?? null;
}

function plan(any: string, get: Get): Map<string, string> {
  const entry = entryAbove(any, get);
  const modules = new Map<string, { imports: string[]; later: string[]; bytes: number }>();
  const icon = iconsOf(get);
  const read = [entry];
  for (let id; (id = read.pop()); ) {
    const m = !modules.has(id) && get(id);
    if (!m) continue;
    // Whoever takes one icon from the package's index needs that one, not all of them.
    const imports = m.importedIds.flatMap((d) => (ICONS.test(d) ? icon(d, m.code ?? "") : [d]));
    modules.set(id, { imports, later: m.dynamicallyImportedIds, bytes: written(m.code ?? "") });
    read.push(...imports, ...m.dynamicallyImportedIds);
  }

  const below = (from: string) => {
    const seen = new Set<string>();
    const next = [from];
    for (let id; (id = next.pop()); ) {
      if (seen.has(id) || !modules.has(id)) continue;
      seen.add(id);
      next.push(...modules.get(id)!.imports);
    }
    return seen;
  };
  const roots = [entry, ...new Set([...modules.values()].flatMap((m) => m.later))].filter((id) => modules.has(id));
  const needs = new Map(roots.map((r) => [r, below(r)]));
  const first = needs.get(entry)!;

  // What's fetched together: a page with what every page has, and an opened card's with the canvas under it.
  const of = (match: RegExp) => roots.filter((r) => match.test(r)).flatMap((r) => [...needs.get(r)!]);
  const shell = of(/\/routes\/dashboard\/index\.tsx\?/).filter((id) => needs.get(roots.find((r) => /\/routes\/dashboard\/projects\/\$id\.tsx\?/.test(r)) ?? entry)!.has(id));
  const project = of(/\/routes\/dashboard\/projects\/\$id\.tsx\?/);
  const card = [...project, ...of(/\/components\/resource\/pages\.tsx$/)];
  const loads = roots.map((r) => {
    const is = (match: RegExp) => match.test(r);
    const [under, weight] =
      r === entry || is(/\/routes\/(?:dashboard\/index|\$owner\/\$repo\/(?:index|changes\/\$number))\.tsx\?/)
        ? [[], is(/\/\$repo\//) ? REPO : BUDGET]
        : is(/\/routes\/dashboard\/projects\/\$id\.tsx\?/)
          ? [[], OFTEN]
          : is(/\/components\/resource\/\w+\/page\.tsx$/)
            ? [card, OFTEN]
            : HOME_OPENS.some((path) => r.endsWith(`/src/${path}`))
              ? [shell, PAGE]
              : is(/\/routes\/.*\?/)
                ? [is(/\/projects\/\$id\//) ? project : [], PAGE]
                : [shell, LATER];
    return { all: new Set([...first, ...under, ...needs.get(r)!]), weight };
  });

  const steady = new Set<string>();
  for (const id of modules.keys()) if (![...below(id)].some((d) => modules.get(d)!.later.length)) steady.add(id);
  const usedBy = new Map<string, number[]>();
  roots.forEach((r, i) =>
    needs.get(r)!.forEach((id) => {
      if (!usedBy.get(id)?.push(i)) usedBy.set(id, [i]);
    }),
  );

  const same = new Map<string, Part>();
  for (const [id, by] of usedBy) {
    // The entry, and what only one page has, is in that page's file.
    if (id === entry || (by.length < 2 && !first.has(id))) continue;
    // Styles share a file only with those every one of the same pages has: another page's rules, or another order, could change how one looks.
    const kind = isStyle(id) ? `style ${by}` : (!steady.has(id) ? "loads" : first.has(id) && isPackage(id) ? "packages" : "steady") + first.has(id);
    const key = kind + (first.has(id) ? "" : by.join());
    const part = same.get(key) ?? { kind, modules: [], bytes: 0, in: Uint8Array.from(loads, (l) => +l.all.has(id)) };
    part.modules.push(id);
    part.bytes += modules.get(id)!.bytes;
    same.set(key, part);
  }
  return named(together([...same.values()], loads.map((l) => l.weight), (id) => modules.get(id)?.imports ?? []));
}

/** Puts two parts in one file while that saves something, the most first. */
function together(parts: Part[], weights: number[], importsOf: (id: string) => string[]): Part[] {
  const partOf = new Map(parts.flatMap((p) => p.modules.map((id) => [id, p] as const)));
  const uses = new Map(parts.map((p) => [p, new Set(p.modules.flatMap(importsOf).flatMap((id) => partOf.get(id) ?? []))]));
  for (const [p, used] of uses) used.delete(p);
  /** All they import, themselves aside. */
  const under = (...of: Part[]) => {
    const seen = new Set(of.flatMap((p) => [...uses.get(p)!]).filter((p) => !of.includes(p)));
    // The set grows while it's gone through.
    for (const p of seen) for (const d of uses.get(p)!) if (!of.includes(d)) seen.add(d);
    return seen;
  };
  /** One imports the other by way of a third: in one file they'd wait for each other. */
  const around = (a: Part, b: Part, below: Set<Part>) => [...below].some((p) => uses.get(p)!.has(a) || uses.get(p)!.has(b));
  /** What a file for both saves. Who needed only one of them now loads the other too, and all that one imports. */
  const saves = (a: Part, b: Part, below: Iterable<Part>) => {
    let sum = 0;
    for (let i = 0; i < weights.length; i++) if (a.in[i] && b.in[i]) sum += weights[i] * A_FILE;
    for (const [one, other] of [[a, b], [b, a]])
      for (let i = 0; i < weights.length; i++) if (one.in[i] && !other.in[i]) sum -= weights[i] * other.bytes;
    for (const p of below) for (let i = 0; i < weights.length; i++) if (!p.in[i] && (a.in[i] || b.in[i])) sum -= weights[i] * (p.bytes + A_FILE);
    return sum;
  };

  let pairs: [atMost: number, a: Part, b: Part][] = [];
  const pair = (a: Part, b: Part) => {
    const atMost = a.kind === b.kind ? saves(a, b, []) : 0;
    if (atMost > 0) pairs.push([atMost, a, b]);
  };
  parts.forEach((a, i) => parts.slice(i + 1).forEach((b) => pair(a, b)));
  for (;;) {
    pairs.sort((x, y) => y[0] - x[0]);
    let best: { saved: number; a: Part; b: Part; below: Set<Part> } | undefined;
    for (const [atMost, a, b] of pairs) {
      if (atMost <= (best?.saved ?? 0)) break;
      const below = under(a, b);
      const saved = around(a, b, below) ? 0 : saves(a, b, below);
      if (saved > (best?.saved ?? 0)) best = { saved, a, b, below };
    }
    if (!best) return [...uses.keys()];
    const { a, b, below } = best;
    const both: Part = { kind: a.kind, modules: [...a.modules, ...b.modules], bytes: a.bytes + b.bytes, in: a.in.map((x, i) => x | b.in[i]) };
    const used = new Set([...uses.get(a)!, ...uses.get(b)!].filter((p) => p !== a && p !== b));
    uses.delete(a);
    uses.delete(b);
    uses.set(both, used);
    for (const all of uses.values()) if ([all.delete(a), all.delete(b)].includes(true)) all.add(both);
    const changed = new Set([a, b, both]);
    for (const p of below)
      if (both.in.some((x, i) => x && !p.in[i])) {
        p.in = p.in.map((x, i) => x | both.in[i]);
        changed.add(p);
      }
    pairs = pairs.filter(([, x, y]) => !changed.has(x) && !changed.has(y));
    const rest = [...uses.keys()].filter((p) => !changed.has(p));
    const again = [...changed].filter((p) => uses.has(p));
    again.forEach((p, i) => [...rest, ...again.slice(i + 1)].forEach((q) => pair(p, q)));
  }
}

/** Each file is called after its first module, so it has the same name in the next release. */
function named(parts: Part[]): Map<string, string> {
  const names = new Map<string, string>();
  const taken = new Set<string>();
  for (const { modules } of parts) {
    const path = [...modules].sort()[0].replace(/\?.*$/, "").replace(/\.\w+$/, "").split(/[^\w-]+/).filter(Boolean);
    let n = 2;
    while (taken.has(path.slice(-n).join("-")) && n < path.length) n++;
    const name = path.slice(-n).join("-");
    taken.add(name);
    for (const id of modules) names.set(id, name);
  }
  return names;
}

function entryAbove(id: string, get: Get): string {
  const seen = new Set([id]);
  // The list grows while it's gone through.
  for (const at of seen) {
    const m = get(at);
    if (m?.isEntry) return at;
    for (const up of [...(m?.importers ?? []), ...(m?.dynamicImporters ?? [])]) seen.add(up);
  }
  throw new Error(`Nothing loads ${id}`);
}

/** The icons' own modules that `code` names, by the package's index. */
function iconsOf(get: Get) {
  const files = new Map<string, Map<string, string>>();
  return (index: string, code: string): string[] => {
    let of = files.get(index);
    if (!of) {
      of = new Map();
      for (const [, all, file] of (get(index)?.code ?? "").matchAll(/export\s*\{([^}]*)\}\s*from\s*["']\.\/([^"']+)["']/g))
        for (const one of all.split(",")) of.set(one.trim().split(/\s+as\s+/).at(-1)!, index.replace(/[^/]+$/, "") + file);
      files.set(index, of);
    }
    const said = [...code.matchAll(/import\s*\{([^}]*)\}\s*from\s*["']lucide-react["']/g)].flatMap(([, all]) => all.split(",").map((one) => one.trim().split(/\s+as\s+/)[0]));
    return [...new Set(said.flatMap((name) => of.get(name) ?? []))];
  };
}

/** About what's left of it in the file: without its comments and made small. */
const written = (code: string) => code.replace(/\/\*[^]*?\*\/|^\s*\/\/.*$/gm, "").length * 0.45;

/**
 * The order each page gets its styles in: what pages share first, in one order for all of them, and what it has to
 * itself last. Of two equal rules the later one holds, so a page can change what it shares. Vite has it the other
 * way round for styles in files of their own.
 */
export function styleOrder(): Plugin {
  const stylesIn = new Map<string, string[]>();
  return {
    name: "roll:style-order",
    // Once Vite has taken out the files that had only styles in them, and before it writes down what each page loads.
    enforce: "post",
    applyToEnvironment: (environment) => environment.name === "client",
    renderChunk(_, chunk) {
      for (const file of chunk.viteMetadata?.importedCss ?? []) stylesIn.set(file, Object.keys(chunk.modules).filter(isStyle));
    },
    generateBundle(_, bundle) {
      const chunks = new Map(Object.values(bundle).flatMap((c) => (c.type === "chunk" ? [[c.fileName, c] as const] : [])));
      const entries = [...chunks.values()].filter((c) => c.isEntry);
      const runs = [...running(entries.flatMap((c) => c.facadeModuleId ?? []), (id) => this.getModuleInfo(id))];
      const at = new Map([...stylesIn].map(([style, modules]) => [style, runs.findIndex((id) => modules.includes(id))]));
      // What each file that's asked for by name needs: an entry's, or one something loads when it's needed.
      const needs = new Map<string, string[]>();
      const pages = new Map<string, number>();
      for (const file of new Set([...entries.map((c) => c.fileName), ...[...chunks.values()].flatMap((c) => c.dynamicImports)])) {
        const files = new Set([file]);
        // The set grows while it's gone through.
        for (const f of files) for (const next of chunks.get(f)?.imports ?? []) files.add(next);
        const styles = new Set([...files].flatMap((f) => [...(chunks.get(f)?.viteMetadata?.importedCss ?? [])]));
        needs.set(file, [...styles]);
        for (const style of styles) pages.set(style, (pages.get(style) ?? 0) + 1);
      }
      const last = (style: string) => Number(pages.get(style) === 1);
      const place = (style: string) => at.get(style) ?? 0;
      // All in the page's own list: a file that's only loaded with others has none.
      for (const [file, { viteMetadata }] of chunks) {
        viteMetadata?.importedCss.clear();
        for (const style of needs.get(file)?.sort((a, b) => last(a) - last(b) || place(a) - place(b)) ?? []) viteMetadata?.importedCss.add(style);
      }
    },
  };
}

/** What Home opens by itself right after its first view: its panels, the sidebar's bots and what waits for somebody. */
const HOME_OPENS = ["components/workspace/home-numbers.tsx", "components/workspace/home-panels.tsx", "components/workspace/recently-deleted.tsx", "components/ci/home-ci.tsx", "components/bots/teammate-host.tsx", "lib/bots-api.ts", "lib/code-api.ts"];

/** Says which files hold those, for scripts/weight.mjs: the manifest names a shared file only after itself. */
export function homeFiles(): Plugin {
  return {
    name: "roll:home-files",
    applyToEnvironment: (environment) => environment.name === "client" && !!environment.config.build.manifest,
    generateBundle(_, bundle) {
      const chunks = Object.values(bundle).flatMap((c) => (c.type === "chunk" ? [c] : []));
      const files = HOME_OPENS.map((path) => {
        const file = chunks.find((c) => Object.keys(c.modules).some((id) => id.endsWith(`/src/${path}`)))?.fileName;
        return file ?? this.error(`Home opens ${path} by itself, which is in no file now: say in chunks.ts (HOME_OPENS) what it opens.`);
      });
      this.emitFile({ type: "asset", fileName: ".vite/home.json", source: JSON.stringify(files) });
    },
  };
}

/** Every module in the order it first runs: what the entries import, then what's loaded later. */
function running(entries: string[], get: Get): Set<string> {
  const seen = new Set<string>();
  const order = new Set<string>();
  const later = new Set(entries);
  const run = (id: string) => {
    if (seen.has(id)) return;
    seen.add(id);
    const m = get(id);
    m?.importedIds.forEach(run);
    m?.dynamicallyImportedIds.forEach((d) => later.add(d));
    order.add(id);
  };
  // The set grows while it's gone through.
  for (const id of later) run(id);
  return order;
}
