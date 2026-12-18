/**
 * Syntax highlighting with shiki on the server. The theme names no colours: each rule paints its
 * scopes with a marker, and a token comes back as the class its marker stands for (`sh-keyword`,
 * `sh-string`, `sh-type`…), which globals.css colours, so code follows light and dark mode with no
 * inline colours. The same pass reads a file's outline: the names its grammar marks as being
 * defined there (functions, types, a document's headings), with the line each is on.
 */

import {
  bundledLanguagesInfo,
  createHighlighter,
  createJavaScriptRegexEngine,
  type BundledLanguage,
  type Highlighter,
  type ThemeRegistration,
} from "shiki";

/** One token: text and its class (none for plain text). */
export type Token = { t: string; c?: string };

export type SymbolKind = "function" | "method" | "type" | "constant" | "heading";

/** Something a file defines, for its outline: what it is, its name, its line (from 1) and how deep it sits. */
export interface FileSymbol {
  kind: SymbolKind;
  name: string;
  line: number;
  /** 0 at the top: a heading's level, or how far the line is indented, ranked within the file. */
  depth: number;
}

/** Above this, files are shown without highlighting. */
export const HIGHLIGHT_MAX_BYTES = 400_000;
/** An outline longer than this is cut: it's a way around a file, not a copy of it. */
const OUTLINE_MAX = 500;
/**
 * A line longer than this is shown plain (a minified bundle's), as VS Code's
 * `editor.maxTokenizationLineLength`. It's what bounds a line, never a clock: shiki's own
 * `tokenizeTimeLimit` (500 ms a line) counts the grammar's first-use compile and time the process
 * waited, so on a busy server a language's first line came back as one token in whatever class it
 * stopped at, and the lines after it in the state it stopped in. The same file must read the same.
 */
const LINE_MAX = 20_000;

// What each class paints: TextMate scopes, most general first. A rule with a parent (`a b`) only
// paints `b` inside `a`, and wins over the bare `b`: that's how a call differs from a definition.
const CALLED = ["meta.function-call", "meta.function.call", "meta.method-call", "meta.method.call", "meta.decorator", "meta.attribute", "meta.annotation"];
const RULES: [cls: string, defines: SymbolKind | null, scopes: string[]][] = [
  ["comment", null, ["comment", "punctuation.definition.comment"]],
  ["punctuation", null, ["punctuation", "meta.brace", "meta.delimiter"]],
  ["operator", null, ["keyword.operator"]],
  ["keyword", null, ["keyword", "storage", "keyword.operator.new", "keyword.operator.expression", "keyword.operator.logical.python", "keyword.operator.wordlike", "keyword.operator.word", "variable.language", "entity.name.tag.yaml"]],
  ["string", null, ["string", "markup.inline.raw", "markup.fenced_code", "markup.raw", "punctuation.definition.string"]],
  ["escape", null, ["constant.character.escape", "string.regexp", "constant.other.placeholder", "punctuation.definition.template-expression", "punctuation.section.embedded"]],
  ["number", null, ["constant.numeric", "keyword.other.unit"]],
  ["constant", null, ["constant.language", "constant.other", "support.constant", "variable.other.constant", "variable.other.enummember", "entity.name.constant"]],
  ["type", null, ["entity.name.type", "entity.name.class", "entity.name.struct", "entity.name.namespace", "entity.other.inherited-class", "support.type", "support.class", "storage.type.primitive", "keyword.type"]],
  ["function", null, ["support.function", "variable.function", "entity.name.function.macro", "entity.name.command", ...CALLED.map((c) => `${c} entity.name.function`)]],
  ["property", null, ["variable.other.property", "variable.other.object.property", "variable.other.member", "meta.object-literal.key", "support.type.property-name", "entity.name.tag.toml", "support.variable.property"]],
  ["parameter", null, ["variable.parameter"]],
  ["tag", null, ["entity.name.tag", "punctuation.definition.tag"]],
  ["attribute", null, ["entity.other.attribute-name"]],
  ["heading", null, ["markup.heading", "punctuation.definition.heading"]],
  ["bold", null, ["markup.bold"]],
  ["italic", null, ["markup.italic"]],
  ["link", null, ["markup.underline.link", "string.other.link", "constant.other.reference.link"]],
  ["inserted", null, ["markup.inserted"]],
  ["deleted", null, ["markup.deleted"]],
  // What a file defines: the same paint, and a line in its outline.
  ["function", "function", ["entity.name.function"]],
  ["function", "method", ["meta.definition.method entity.name.function", "meta.method.declaration entity.name.function", "meta.method entity.name.function"]],
  [
    "type",
    "type",
    ["alias", "class", "interface", "enum", "module", "struct", "trait", "union", "record", "declaration", "namespace", "protocol", "object"]
      .map((k) => `entity.name.type.${k}`)
      .concat(["entity.name.class", "entity.name.struct"]),
  ],
  ["constant", "constant", ["meta.definition.variable variable.other.constant", "meta.definition.variable entity.name.constant"]],
  ["heading", "heading", ["entity.name.section"]],
];

/** A rule's marker: a colour nobody would write, one per rule. */
const marker = (i: number) => `#0000${(i + 1).toString(16).padStart(2, "0")}`;
const PAINT = new Map(RULES.map(([cls, defines], i) => [marker(i), { cls: `sh-${cls}`, defines }]));

const theme: ThemeRegistration = {
  name: "roll",
  type: "dark",
  colors: { "editor.foreground": "#ffffff", "editor.background": "#000000" },
  tokenColors: RULES.map(([, , scope], i) => ({ scope, settings: { foreground: marker(i) } })),
};

let instance: Promise<Highlighter> | null = null;
const highlighter = () => {
  if (instance) return instance;
  const made = createHighlighter({ themes: [theme], langs: [], engine: createJavaScriptRegexEngine({ forgiving: true }) });
  // A failed start isn't kept: the next file tries again.
  made.catch(() => {
    if (instance === made) instance = null;
  });
  return (instance = made);
};

/** Languages whose highlighting failed, said once each: the file still shows, plain. */
const failed = new Set<string>();

const known = new Map<string, string>();
const names = new Map<string, string>();
// What people call a language where shiki's own name differs (the names language-colors.ts knows).
const called: Record<string, string> = { docker: "Dockerfile", shellscript: "Shell", make: "Makefile", ini: "INI", proto: "Protocol Buffers", dotenv: "Dotenv" };
for (const l of bundledLanguagesInfo) {
  known.set(l.id, l.id);
  names.set(l.id, called[l.id] ?? l.name);
  for (const a of l.aliases ?? []) known.set(a, l.id);
}

const byExtension: Record<string, string> = {
  mjs: "javascript",
  cjs: "javascript",
  mts: "typescript",
  cts: "typescript",
  h: "c",
  hh: "cpp",
  hpp: "cpp",
  cc: "cpp",
  cxx: "cpp",
  yml: "yaml",
  md: "markdown",
  mdx: "mdx",
  lock: "toml",
  conf: "ini",
  cfg: "ini",
  env: "dotenv",
  sql: "sql",
  proto: "proto",
  tf: "hcl",
  svg: "xml",
  plist: "xml",
};

const byName: Record<string, string> = {
  dockerfile: "docker",
  makefile: "make",
  "cmakelists.txt": "cmake",
  "cargo.lock": "toml",
  ".gitignore": "ini",
  ".dockerignore": "ini",
  ".editorconfig": "ini",
  ".env": "dotenv",
  justfile: "just",
  gemfile: "ruby",
  rakefile: "ruby",
  "go.mod": "go",
};

/** The shiki language for a file path, or null for plain text. */
export function languageFor(path: string): string | null {
  const base = path.split("/").pop()!.toLowerCase();
  if (byName[base]) return byName[base];
  if (base.startsWith("dockerfile")) return "docker";
  const ext = base.includes(".") ? base.split(".").pop()! : "";
  const id = byExtension[ext] ?? ext;
  return known.get(id) ?? null;
}

/** A language as people write it (`JavaScript`, not `javascript`), for a shiki language id. */
export const languageName = (lang: string): string => names.get(lang) ?? lang;

/** A highlighted file: its lines as tokens, and what it defines. */
export interface Highlighted {
  tokens: Token[][];
  outline: FileSymbol[];
}

/** Tokenized lines with the file's outline, or null when the language is unknown or the file too big. */
export async function highlightFile(code: string, lang: string | null): Promise<Highlighted | null> {
  if (!lang || !names.has(lang) || code.length > HIGHLIGHT_MAX_BYTES) return null;
  try {
    const h = await highlighter();
    if (!h.getLoadedLanguages().includes(lang)) await h.loadLanguage(lang as BundledLanguage);
    const { tokens } = h.codeToTokens(code, { lang: lang as BundledLanguage, theme: "roll", tokenizeTimeLimit: 0, tokenizeMaxLineLength: LINE_MAX });
    const found: (FileSymbol & { indent: number })[] = [];
    const lines = tokens.map((line, n) => {
      const out: Token[] = [];
      let defining: SymbolKind | null = null;
      for (const tok of line) {
        const paint = PAINT.get((tok.color ?? "").toLowerCase());
        const c = paint?.cls;
        const last = out[out.length - 1];
        // A name in several tokens (a heading's words) is one entry.
        if (paint?.defines && defining === paint.defines && found.length) found[found.length - 1].name += tok.content;
        else if (paint?.defines && found.length < OUTLINE_MAX) {
          const text = line.map((t) => t.content).join("");
          const level = paint.defines === "heading" ? (/^\s*(#+)/.exec(text)?.[1].length ?? 1) - 1 : -1;
          found.push({ kind: paint.defines, name: tok.content, line: n + 1, depth: level, indent: /^\s*/.exec(text)![0].replace(/\t/g, "    ").length });
        }
        defining = paint?.defines ?? (tok.content.trim() ? null : defining);
        // Merge neighbours with the same class to keep the payload small.
        if (last && last.c === c) last.t += tok.content;
        else out.push(c ? { t: tok.content, c } : { t: tok.content });
      }
      return out;
    });
    return { tokens: lines, outline: outlineOf(found) };
  } catch (e) {
    // A bug, not a file's fault: plain text for the reader, the reason in the log.
    if (!failed.has(lang)) {
      failed.add(lang);
      console.error(`highlighting ${lang} failed, showing it plain:`, e);
    }
    return null;
  }
}

/** The entries with a name, each as deep as its indentation ranks among the file's (headings keep their level). */
function outlineOf(found: (FileSymbol & { indent: number })[]): FileSymbol[] {
  // A constant inside something (a function's local) is not what the file defines.
  const named = found.map((f) => ({ ...f, name: f.name.trim() })).filter((f) => f.name && f.name.length <= 120 && !(f.kind === "constant" && f.indent > 0));
  const indents = [...new Set(named.filter((f) => f.depth < 0).map((f) => f.indent))].sort((a, b) => a - b);
  const top = Math.min(...named.filter((f) => f.depth >= 0).map((f) => f.depth));
  return named.map(({ indent, ...f }) => ({ ...f, depth: Math.min(3, f.depth < 0 ? indents.indexOf(indent) : f.depth - top) }));
}

/** Tokenized lines, or null when the language is unknown or the file too big. */
export async function highlight(code: string, lang: string | null): Promise<Token[][] | null> {
  return (await highlightFile(code, lang))?.tokens ?? null;
}
