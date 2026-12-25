/**
 * Finds a typing mistake in a function's files before they're deployed, as Node would once it runs them:
 * TypeScript with its types taken out (crates/apps-build/src/functions.rs). Compared with Node 22 on
 * thousands of broken files; `sure` is false for what the two can see differently. Nothing here runs the code.
 */
import type { ParseError, ParserOptions } from "@babel/parser";
import { ENTRIES, type FunctionFile } from "./apps-function";

type Parser = Pick<typeof import("@babel/parser"), "parse">;
export type Mistake = { path: string; /** Not known for some broken JSON. */ line?: number; why: string; /** False where Node may see it differently. */ sure: boolean; /** The function reads this file, as far as its text says. */ used: boolean };
/** It can't run like this. */
export const stops = (m: Mistake) => m.sure && m.used;

const CODE = /\.[cm]?[jt]s$/;
type Node = { type: string; loc?: { start: { line: number } }; declare?: boolean; body?: { body?: Node[] }; declaration?: Node | null; exportKind?: string };
const typesOnly = (n: Node): boolean => n.declare || (n.type === "ExportNamedDeclaration" ? n.exportKind === "type" : /^TS(Type|Interface|Module)/.test(n.type) && !untaken(n));
/** What Node doesn't take although it's right TypeScript: more than a type that can be left out. */
function untaken(node: Node): string | undefined {
  if (node.declare) return undefined;
  if (node.type === "TSEnumDeclaration") return "Node can't run an enum. Use an object, or a type of its names";
  if (node.type === "TSParameterProperty") return "Node can't run a parameter that's a property as well. Set it in the constructor";
  if (node.type === "TSModuleDeclaration" && node.body?.body?.some((n) => !typesOnly(n))) return "Node can't run a namespace. Use a file of its own";
  if (node.type === "TSImportEqualsDeclaration" || node.type === "TSExportAssignment") return "Node can't run this. Write it with import or export default";
  if (node.type === "TSTypeAssertion") return "Node can't run <Type>value. Write value as Type";
  if (node.type === "Decorator") return "Node can't run a decorator";
  return undefined;
}
function firstUntaken(node: Node): { line: number; why: string } | undefined {
  const why = untaken(node);
  if (why) return { line: node.loc!.start.line, why };
  if (node.declare) return undefined;
  for (const [key, value] of Object.entries(node)) {
    if (key === "loc" || !value || typeof value !== "object") continue;
    for (const child of Array.isArray(value) ? value : [value]) {
      const found = child && typeof child.type === "string" && firstUntaken(child as Node);
      if (found) return found;
    }
  }
  return undefined;
}

type Found = { line: number; why: string; sure: boolean };
function read({ parse }: Parser, { path, text }: FunctionFile, sourceType: ParserOptions["sourceType"]): Found | undefined {
  const plugins: ParserOptions["plugins"] = [...(/ts$/.test(path) ? (["typescript"] as const) : []), "decorators"];
  /** `all`: on past the first one. The parser trips over itself there now and then, with an error of its own. */
  const tried = (all: boolean) => {
    try {
      const ast = parse(text, { sourceType, errorRecovery: all, plugins });
      return { ast, errors: (ast.errors ?? []) as ParseError[] };
    } catch (e) {
      return { errors: [e as ParseError | undefined] };
    }
  };
  let { ast, errors } = tried(true) as { ast?: ReturnType<Parser["parse"]>; errors: (ParseError | undefined)[] };
  if (errors.some((e) => !lineOf(e))) ({ ast, errors } = tried(false));
  const all = errors.filter((e): e is ParseError => !!lineOf(e));
  // It gave up without saying anything about the text.
  if (!all.length && !ast) return undefined;
  if (!all.length) {
    const program = ast!.program as unknown as Node & { body: Node[] };
    // The parser lets a second one through in TypeScript, for what's written twice only as types.
    const again = program.body.filter((n) => n.type === "ExportDefaultDeclaration" && !/^TS/.test(n.declaration!.type))[1];
    const found = again ? { line: again.loc!.start.line, why: "There are two export default, and it can have one" } : firstUntaken(program);
    return found && { ...found, sure: true };
  }
  const said = all.map((e) => ({ line: lineOf(e)!, why: words(e, text), sure: isSure(e, text) }));
  return said.find((s) => s.sure) ?? said[0];
}
const lineOf = (e: unknown) => (e as { loc?: { line: number } } | undefined)?.loc?.line;
/** Not what's only wrong about types, which Node never looks at, and nothing newer than the parser. */
function isSure(e: ParseError, text: string): boolean {
  const { syntaxPlugin, reasonCode, message } = e as ParseError & { syntaxPlugin?: string };
  if (syntaxPlugin || /experimental syntax/.test(message)) return false;
  return !/^(VarRedeclaration|ModuleExportUndefined)$/.test(reasonCode) || !new RegExp(`\\b(type|interface|namespace)\\b[^;=()]*[\\s{,]${nameIn(message)}\\b`).test(text);
}
const nameIn = (message: string) => /[`']([\w$]+)[`']/.exec(message)?.[1].replace(/\$/g, "\\$&");

function words(e: ParseError, text: string): string {
  const { reasonCode, loc, pos } = e as unknown as { reasonCode: string; loc: { index: number }; pos?: number };
  const rest = text.slice(pos ?? loc.index).replace(/^(\s|\/\/[^\n]*|\/\*[\s\S]*?\*\/)+/, "");
  const next = /^([\w$]+|=>|[=!<>]=+|&&|\|\||\?\?|\.{3}|[^\s])/.exec(rest)?.[0];
  if (reasonCode === "UnexpectedToken" || reasonCode === "MissingSemicolon") {
    if (!next) return "The file ends before everything in it is closed";
    const wanted = /expected "([^"]+)"/.exec(e.message)?.[1];
    return wanted ? `There's a “${wanted}” missing before “${next}”` : `“${next}” can't stand here`;
  }
  if (reasonCode === "UnterminatedString") return "This text has no closing quote";
  if (reasonCode === "UnterminatedTemplate") return "This text has no closing backtick";
  if (reasonCode === "VarRedeclaration") return `${/[`']([\w$]+)[`']/.exec(e.message)?.[1] ?? "A name"} is there twice`;
  return e.message.replace(/\s*\(\d+:\d+\)\s*$/, "").replace(/\.$/, "");
}

/** A file's first mistake. */
export function mistakeIn(parser: Parser, file: FunctionFile): Omit<Mistake, "path" | "used"> | undefined {
  const { path, text } = file;
  if (path.endsWith(".json")) {
    try {
      JSON.parse(text);
      return undefined;
    } catch (e) {
      const said = (e as Error).message;
      const at = /line (\d+)/.exec(said), pos = /position (\d+)/.exec(said);
      return { line: at ? +at[1] : pos ? text.slice(0, +pos[1]).split("\n").length : undefined, why: text.trim() ? "It isn't right JSON" : "It's empty", sure: true };
    }
  }
  if (!CODE.test(path)) return undefined;
  if (/\.c[jt]s$/.test(path)) return read(parser, file, "commonjs");
  const found = read(parser, file, "module");
  // The older kind of module allows what the newer one doesn't. Node looks which one it is.
  return found && !/\.m[jt]s$/.test(path) && !read(parser, file, "commonjs") ? undefined : found;
}

/** The files that run: the first one, and what they name. */
function runs(files: readonly FunctionFile[]): Set<string> {
  const seen = new Set<string>(files.some((f) => f.path === "package.json") ? ["package.json"] : []);
  const next = [ENTRIES.find((e) => files.some((f) => f.path === e))];
  for (let path = next.pop(); path; path = next.pop()) {
    if (seen.has(path)) continue;
    seen.add(path);
    const text = files.find((f) => f.path === path)!.text;
    for (const [, to] of text.matchAll(/["'`](\.{1,2}\/[^"'`\n]+)["'`]/g)) {
      const full = new URL(to, `file:///${path}`).pathname.slice(1);
      if (files.some((f) => f.path === full)) next.push(full);
    }
  }
  return seen;
}

/** Every file's first mistake, the ones that stop it from running first. */
export function mistakesIn(parser: Parser, files: readonly FunctionFile[]): Mistake[] {
  const used = runs(files);
  return files
    .flatMap((f) => {
      const found = mistakeIn(parser, f);
      return found ? [{ path: f.path, ...found, used: used.has(f.path) }] : [];
    })
    .sort((a, b) => +stops(b) - +stops(a));
}

let loading: Promise<Parser> | undefined;
/** The parser, once for the page. Without it nothing is checked: what's deployed is still looked at by Node. */
export const loadParser = () =>
  (loading ??= import("@babel/parser").catch((e: unknown) => {
    loading = undefined;
    throw e;
  }));
