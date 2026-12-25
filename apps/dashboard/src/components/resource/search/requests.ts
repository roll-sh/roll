import type { Right } from "../page";
import type { Token } from "../nosql/cql-words";
import { formatCount } from "@/lib/format-count";
import { envPrefix, type SearchCluster } from "@/lib/search-api";
import { parseConsole, type ConsoleInput } from "@/lib/search-console";


/** What the console needs to know of a request: where it begins and ends, what it takes, what it does, and where it went wrong. No React. */

/** One of those that are written there. Each begins with a line like "GET /products/_search". */
export type Written = { from: number; to: number; text: string };
const HEAD = /^[ \t]*(?:GET|POST|PUT|DELETE|HEAD|PATCH)[ \t]+\S/i;
const NOTE = /^[ \t]*(?:#|\/\/)/;

export function requestsIn(text: string): Written[] {
  const found: Written[] = [];
  let at = 0;
  let open: { from: number; to: number } | undefined;
  const close = () => open && found.push({ ...open, text: text.slice(open.from, open.to) });
  for (const line of text.split("\n")) {
    const end = at + line.length;
    if (HEAD.test(line)) {
      close();
      open = { from: at, to: end };
    } else if (line.trim() && !NOTE.test(line)) {
      if (open) open.to = end;
      else open = { from: at, to: end };
    }
    at = end + 1;
  }
  close();
  return found;
}
/** The one the caret is in, else the one above it, else the first. */
export const requestAt = (all: readonly Written[], caret: number): Written | undefined => all.filter((r) => r.from <= caret).at(-1) ?? all[0];

/** All of the text by what each piece is, no letter lost. What isn't in one of `of` stands back. */
export function tokensOf(text: string, of?: readonly Written[]): (Token & { aside?: boolean })[] {
  const out: (Token & { aside?: boolean })[] = [];
  let at = 0;
  const put = (piece: string, kind: Token["kind"]) => {
    if (piece) out.push({ text: piece, from: at, kind, aside: of && !of.some((r) => r.from <= at && at <= r.to) });
    at += piece.length;
  };
  for (const line of text.split(/(?<=\n)/)) {
    if (NOTE.test(line)) put(line, "note");
    else if (HEAD.test(line)) {
      const [, before, method, rest] = /^([ \t]*)(\w+)([\s\S]*)$/.exec(line)!;
      put(before, "plain");
      put(method, "key");
      put(rest, "name");
    } else
      for (const [piece, key, colon] of line.matchAll(/("(?:\\.|[^"\\\n])*"?)(\s*:)?|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?|\b(?:true|false|null)\b|\s+|[^"\d\s]+?(?=["\d\s-]|\b(?:true|false|null)\b|$)|[\s\S]/g)) {
        if (key) {
          put(key, colon ? "name" : "value");
          put(colon ?? "", "plain");
        } else put(piece, /^(?:-?\d|true$|false$|null$)/.test(piece) ? "value" : "plain");
      }
  }
  return out;
}

export type Request = ConsoleInput & { of: Written; /** Where its body begins in its text, when that's sent as it stands there. */ body0?: number };
/** Why it can't be sent, and where that is in its text when that's known. */
export class Unsendable extends Error {
  constructor(
    message: string,
    readonly at?: number,
  ) {
    super(message);
  }
}

/** A request as it's sent: without notes, and with text between """ as JSON has it. Throws `Unsendable`. */
export function requestOf(of: Written): Request {
  const noted = of.text.replace(/^[ \t]*(?:#|\/\/).*$/gm, "");
  const plain = noted.replace(/"""([\s\S]*?)"""/g, (_, inside: string) => JSON.stringify(inside.trim()));
  const head = plain.indexOf("\n");
  const body0 = head < 0 ? undefined : head + 1 + /^\s*/.exec(plain.slice(head + 1))![0].length;
  const own = plain === of.text ? body0 : undefined;
  try {
    return { ...parseConsole(plain), of, body0: own };
  } catch (e) {
    const said = e instanceof Error ? e.message : String(e);
    if (!said.startsWith("The body")) throw new Unsendable(said.replace("e.g.", "as in"));
    const place = /at position (\d+)/.exec(said)?.[1];
    const why = said.replace(/\s*(?:in JSON )?at position [\s\S]*$/, "").replace(/: ([A-Z])/, (_, c: string) => `: ${c.toLowerCase()}`);
    throw new Unsendable(why, own !== undefined && place ? own + Number(place) : own !== undefined && /end of JSON/.test(said) ? of.text.length : undefined);
  }
}

const names = (path: string) => path.split("?")[0].split("/").filter(Boolean);
const word = (part: string) => {
  try {
    return decodeURIComponent(part);
  } catch {
    return part;
  }
};
export const parsed = (text: string | undefined): unknown => {
  try {
    return text && JSON.parse(text);
  } catch {
    return undefined;
  }
};

const some = (i: string) => i.split(",").every((p, n) => /^[a-z\d*][\w.*-]*$/i.test(n ? p.replace(/^-/, "") : p));
const one = (i: string) => some(i) && !/[,*]/.test(i);
/** What rolld takes for a request (`roll_auth::search::needs`), as this page's rights: a delete is an admin's, and so is whatever isn't known. */
export function needsOf({ method, path, body }: ConsoleInput): readonly Right[] {
  const ADMIN: Right[] = ["manage", "contents"];
  const at = path.split("?")[0];
  if (/[%\\#\s]/.test(at)) return ADMIN;
  const [i, api, id, more] = at.slice(1).split("/");
  const [read, look, put] = [["GET", "POST"], ["GET", "HEAD"], ["PUT", "POST"]].map((m) => m.includes(method));
  const lines = (): readonly Right[] => (linesOf(body).some((l) => l.verb === "delete") ? ["change", "manage", "contents"] : ["change", "contents"]);
  if (more !== undefined || id === "") return ADMIN;
  if (api === undefined) {
    if (/^_(?:search|msearch|mget|count|field_caps)$/.test(i)) return read ? ["contents"] : ADMIN;
    if (/^_(?:query|sql)$/.test(i)) return method === "POST" ? ["contents"] : ADMIN;
    if (i === "_bulk") return put ? lines() : ADMIN;
    return one(i) && method === "PUT" ? ["change"] : one(i) && method === "DELETE" ? ["manage"] : some(i) && look ? [] : ADMIN;
  }
  if (id === undefined) {
    if (/^_(?:mapping|settings|alias)$/.test(api) && some(i) && look) return [];
    if (/^_(?:search|msearch|mget|count|field_caps|rank_eval)$/.test(api) && some(i) && read) return ["contents"];
    if (!one(i)) return ADMIN;
    if (api === "_mapping" && put) return ["change"];
    if (/^_(?:refresh|doc)$/.test(api) && method === "POST") return ["change"];
    if (api === "_delete_by_query" && method === "POST") return ["manage"];
    return api === "_bulk" && put ? lines() : ADMIN;
  }
  if (!one(i)) return ADMIN;
  if (/^_(?:doc|source)$/.test(api) && look) return ["contents"];
  if (/^_(?:explain|termvectors)$/.test(api) && read) return ["contents"];
  if (/^_(?:doc|create)$/.test(api) && put) return ["change"];
  if (api === "_doc" && method === "DELETE") return ["manage"];
  // A script can delete the document it's given.
  return api === "_update" && method === "POST" ? (/ctx\.op/.test(body ?? "") ? ["change", "manage", "contents"] : ["change", "contents"]) : ADMIN;
}

/** What a bulk's lines do, each to which index. */
function linesOf(body = ""): { verb: string; index?: string }[] {
  const out: { verb: string; index?: string }[] = [];
  let skip = false;
  for (const line of body.split("\n")) {
    if (!line.trim()) continue;
    if (skip) {
      skip = false;
      continue;
    }
    const [verb, of] = Object.entries((parsed(line) as Record<string, { _index?: string }> | undefined) ?? {})[0] ?? [""];
    out.push({ verb, index: of?._index });
    skip = verb !== "delete";
  }
  return out;
}

/** What asks nothing of what's stored but to be looked at, also when it's a POST. */
const READS = /^_(?:search|msearch|mget|count|field_caps|query|sql|eql|analyze|validate|explain|termvectors|mtermvectors|rank_eval|render|async_search|pit|search_shards|terms_enum|knn_search|resolve|text_structure|graph)$/;
/** What's kept beside the indexes, by the path it's under. */
const KEPT: readonly (readonly [RegExp, string])[] = [
  [/^_data_stream$/, "data stream"],
  [/^_(?:index_template|template|component_template)$/, "template"],
  [/^_ingest\/pipeline$/, "pipeline"],
  [/^_(?:ilm\/policy|slm\/policy|enrich\/policy|plugins\/_ism\/policies)$/, "policy"],
  [/^_scripts$/, "script"],
  [/^_inference(?:\/\w+)?$/, "model endpoint"],
  [/^_transform$/, "transform"],
  [/^_synonyms$/, "synonym set"],
  [/^_query_rules$/, "rule set"],
  [/^_watcher\/watch$/, "alert"],
  [/^_application\/search_application$/, "search application"],
  [/^_security\/user$/, "user"],
  [/^_security\/role$/, "role"],
  [/^_snapshot\/[^/]+$/, "copy"],
  [/^_snapshot$/, "place for copies"],
];

const lists = new Intl.ListFormat("en-US");
export type Known = readonly { name: string; docs: number; bytes?: number; stream?: boolean }[];
/** What a request takes away for everybody, as a question asks about it. */
export type Loss = {
  asks: string;
  yes: string;
  /** What's gone are documents: going back brings them again. */
  documents?: boolean;
  /** The indexes it's about, of those that are known. */
  of?: Known;
  /** Only what matches in them. */
  part?: boolean;
  /** Typed before it's done. */
  word?: string;
  /** Written with a pattern, which a cluster can refuse for what it does. */
  pattern?: string;
};
type Clause = { says: string; lost?: Omit<Loss, "asks"> & { asks?: string } };

/** The indexes an expression names, in words. */
function called(to: string, of: Known | undefined) {
  const many = of && formatCount(of.length);
  const noun = of?.length === 1 ? "index" : "indexes";
  if (to === "*" || to === "_all") return of?.length === 1 ? "the only index" : many ? `all ${many} indexes` : "every index";
  if (!to.includes("*")) return to.split(",").length < 4 ? lists.format(to.split(",")) : `${to.split(",").length} indexes`;
  const beginning = /^([^*,]+)\*$/.exec(to)?.[1];
  const which = beginning ? `that ${of?.length === 1 ? "begins" : "begin"} with ${beginning}` : `that ${to} names`;
  return of && !of.length ? `indexes ${which}` : `${many ?? "the"} ${noun} ${which}`;
}

/** What one request does to what's stored, as a sentence goes on after "to". Nothing when it only reads. */
function clauses({ method, path, body }: ConsoleInput, known: Known | undefined): Clause[] {
  const parts = names(path);
  const deletes = method === "DELETE";
  const root = parts[0]?.startsWith("_") && parts[0] !== "_all";
  const [api, ...rest] = root || !parts.length ? parts : parts.slice(1);
  if (method === "GET" || method === "HEAD" || (method === "POST" && ((api && READS.test(api)) || /^_(?:simulate|execute)$/.test(rest.at(-1) ?? "") || onlyAsks(parts, body)))) return [];
  const to = root ? "" : word(parts[0] ?? "");
  const wide = /[*,]|^_all$/.test(to);
  const every = to === "*" || to === "_all";
  // Neither deleting nor closing by a pattern reaches a data stream. A request can ask for the hidden ones too.
  const hidden = /[?&]expand_wildcards=[^&]*(?:all|hidden)/.test(path);
  const fit = (name: string, streams: boolean) => known?.filter((k) => (name === k.name || fits(name, k.name, hidden)) && (streams || !k.stream));
  const all = fit(to, !!api && api !== "_close");
  const docs = all?.reduce((n, k) => n + k.docs, 0) ?? 0;
  const them = wide ? called(to, all) : to;
  const pattern = /\*|^_all$/.test(to) ? to : undefined;
  const which = (parsed(body) as { query?: unknown } | undefined)?.query;
  const matching = which && !/^\{"match_all":\{\}\}$/.test(JSON.stringify(which)) ? " that matches" : "";
  if (!root) {
    if (!api) {
      if (deletes) {
        const asks = `delete ${wide ? them : `the index ${to}`}`;
        return [{ says: `${asks}${docs ? ` with ${wide && all!.length > 1 ? "their" : "its"} ${formatCount(docs)} ${docs === 1 ? "document" : "documents"}` : ""}`, lost: { asks, yes: "Delete", documents: true, of: all, word: to, pattern } }];
      }
      return [{ says: method === "PUT" ? `make the index ${to}` : `change something in ${them}` }];
    }
    switch (api) {
      case "_doc":
      case "_create":
        return [{ says: deletes ? `delete a document from ${to}` : `write a document to ${to}` }];
      case "_update":
        return [{ says: `change a document of ${to}` }];
      case "_bulk":
        return bulk(body, to);
      case "_delete_by_query":
        return [{ says: `delete ${matching ? "what matches in" : "every document of"} ${them}`, lost: { yes: "Delete them", documents: true, of: all, part: !!matching, word: every || (wide && all?.length !== 1) ? to : undefined } }];
      case "_update_by_query":
        return [{ says: `change every document of ${them}${matching}` }];
      case "_mapping":
      case "_settings":
        return [{ says: `change the ${api === "_mapping" ? "fields" : "settings"} of ${them}` }];
      case "_close":
        return [{ says: `close ${them}, so nothing can search or write to ${wide ? "them" : "it"}`, lost: { asks: `close ${them}`, yes: "Close", of: all, word: every ? to : undefined, pattern } }];
      case "_open":
      case "_refresh":
      case "_flush":
        return [{ says: `${api.slice(1)} ${them}` }];
      case "_forcemerge":
        return [{ says: `pack ${them} tighter` }];
      case "_alias":
      case "_aliases":
        return [{ says: deletes ? `take the name ${word(rest[0] ?? "")} off ${them}` : `let ${word(rest[0] ?? "another name")} stand for ${them}` }];
      case "_rollover":
        return [{ says: `start a new index behind ${to}` }];
      case "_clone":
      case "_split":
      case "_shrink":
        return [{ says: `make the index ${word(rest[0] ?? "")} from ${to}` }];
    }
  }
  if (api === "_bulk") return bulk(body);
  if (api === "_reindex") {
    const { source, dest } = (parsed(body) ?? {}) as { source?: { index?: unknown }; dest?: { index?: unknown } };
    return [{ says: `copy documents from ${String(source?.index ?? "one index")} to ${String(dest?.index ?? "another")}` }];
  }
  if (api === "_aliases") {
    const { actions } = (parsed(body) ?? {}) as { actions?: Record<string, { index?: string; indices?: string[] }>[] };
    const gone = Array.isArray(actions) ? actions.flatMap((a) => (a?.remove_index ? [a.remove_index.index ?? a.remove_index.indices?.join(",") ?? ""] : [])) : [];
    return [
      ...(gone.length < (actions?.length ?? 1) ? [{ says: "change which index a name stands for" }] : []),
      ...gone.map((index): Clause => {
        const of = fit(index, false);
        const says = `delete ${/[*,]|^_all$/.test(index) ? called(index, of) : `the index ${index}`}`;
        return { says, lost: { yes: "Delete", documents: true, of, word: index } };
      }),
    ];
  }
  if (api === "_refresh" || api === "_flush") return [{ says: `${api.slice(1)} every index` }];
  if (api === "_cluster") return [{ says: "change the cluster's own settings" }];
  if (api === "_snapshot" && rest.at(-1) === "_restore") return [{ says: `bring indexes back from the copy ${word(rest[1])}` }];
  const name = parts.at(-1);
  const kind = parts.length > 1 && root ? KEPT.find(([at]) => at.test(parts.slice(0, -1).join("/")))?.[1] : undefined;
  if (kind === "data stream" && deletes) {
    const which = word(name!);
    const of = known?.filter((k) => k.stream && (k.name === which || fits(which, k.name, hidden)));
    const streams = which.includes("*") ? `${of ? formatCount(of.length) : "the"} data ${of?.length === 1 ? "stream" : "streams"} that ${which} names` : `the data stream ${which}`;
    return [{ says: `delete ${streams} with every document in ${of && of.length > 1 ? "them" : "it"}`, lost: { asks: `delete ${streams}`, yes: "Delete", documents: true, of, word: which } }];
  }
  if (kind && deletes) return [{ says: `delete the ${kind} ${word(name!)}`, lost: { yes: "Delete", word: /\*|^_all$/.test(word(name!)) ? word(name!) : undefined } }];
  if (kind && (method === "PUT" || kind === "policy")) return [{ says: `${kind === "data stream" || kind === "copy" ? "make" : "save"} the ${kind} ${word(name!)}` }];
  if (api === "_security") return [{ says: "change who may do what", ...(deletes && { lost: { yes: "Run it" } }) }];
  return [deletes ? { says: `delete something${to && ` of ${them}`}`, lost: { yes: "Delete" } } : { says: "may change something" }];
}
/** SQL that OpenSearch is asked, which can also delete. */
const onlyAsks = ([a, b]: string[], body: string | undefined) => a === "_plugins" && /^_(?:sql|ppl)$/.test(b ?? "") && /^\s*(?:select|show|describe|source|explain)\b/i.test(String((parsed(body) as { query?: unknown } | undefined)?.query ?? ""));

function bulk(body: string | undefined, to?: string): Clause[] {
  const lines = linesOf(body);
  const of = [...new Set(lines.map((l) => l.index ?? to ?? ""))].filter(Boolean);
  const where = of.length > 2 ? `${of.length} indexes` : of.join(" and ");
  const count = (verbs: RegExp) => lines.filter((l) => verbs.test(l.verb)).length;
  const say = (verb: string, n: number, into: string) => (n ? [{ says: `${verb} ${formatCount(n)} ${n === 1 ? "document" : "documents"}${where && ` ${into} ${where}`}` }] : []);
  const all = [...say("write", count(/^(?:index|create)$/), "to"), ...say("change", count(/^update$/), "of"), ...say("delete", count(/^delete$/), "from")];
  return all.length ? all : [{ says: `write to ${where || "what its lines name"}` }];
}

/** Whether an expression like `orders-*,-orders-2025*` names an index. A `*` is looked for part by part, so no pattern takes long. */
export function fits(expression: string, name: string, hidden = false): boolean {
  if (expression === "_all") return hidden || !name.startsWith(".");
  return expression.split(",").reduce((yes, p) => (p.startsWith("-") ? yes && !like(p.slice(1), name) : yes || (like(p, name) && (hidden || p.startsWith(".") || !name.startsWith(".")))), false);
}
function like(pattern: string, name: string) {
  const pieces = pattern.split("*");
  if (pieces.length === 1) return pattern === name;
  if (!name.startsWith(pieces[0])) return false;
  let at = pieces[0].length;
  for (const p of pieces.slice(1, -1)) {
    const i = name.indexOf(p, at);
    if (i < 0) return false;
    at = i + p.length;
  }
  return name.length - at >= pieces.at(-1)!.length && name.endsWith(pieces.at(-1)!);
}

const third = (says: string) => (says.startsWith("may ") ? says : says.replace(/^\w+/, (v) => v + (/(?:sh|ch|s|x)$/.test(v) ? "es" : "s")));
/** What some requests do together, and what each of them takes away. */
export function doesOf(all: readonly ConsoleInput[], known?: Known): { says: string; lost: (Loss & { by: number })[] } {
  const found = all.flatMap((r, by) => clauses(r, known).map((c) => ({ ...c, by })));
  return { says: lists.format(new Set(found.map((c) => third(c.says)))), lost: found.flatMap(({ says, lost, by }) => (lost ? [{ ...lost, asks: lost.asks ?? says, by }] : [])) };
}

/** The longest first line an engine takes, with room for what stands around it. */
const LINE = 3800;
/** A request on a pattern as one on every name it stands for, or as several where they don't fit a line. */
export function namedOut(r: Request, names: readonly string[]): string {
  const [, head, path, rest] = /^([ \t]*\w+[ \t]+\/?)([^\s/?]*)([\s\S]*)$/.exec(r.of.text) ?? [];
  if (path === undefined) return r.of.text;
  const lines: string[][] = [[]];
  for (const n of names.map(encodeURIComponent)) {
    if (lines.at(-1)!.join().length + n.length > LINE) lines.push([]);
    lines.at(-1)!.push(n);
  }
  return lines.map((l) => head + l.join() + rest).join("\n\n");
}

/** Where in the text the engine got lost: it says a line and a column of the body. */
export function lostIn(text: string, r: Request, answer: string): { from: number; to: number } | null {
  const said = parsed(answer) as { error?: { root_cause?: { line?: number; col?: number }[]; line?: number; col?: number } } | undefined;
  const { line, col } = said?.error?.root_cause?.find((c) => c.line) ?? said?.error ?? {};
  if (!line || !col || r.body0 === undefined || r.ndjson) return null;
  const start = r.of.from + r.body0;
  const lines = text.slice(start, r.of.to).split("\n");
  if (line > lines.length) return null;
  return tokenAt(text, start + lines.slice(0, line - 1).reduce((n, l) => n + l.length + 1, 0) + col - 1);
}
/** The piece that stands there, or the last one before it where there's nothing. */
export function tokenAt(text: string, at: number) {
  const real = tokensOf(text).filter((t) => t.text.trim());
  const t = real.find((t) => t.from <= at && at < t.from + t.text.length) ?? real.filter((t) => t.from < at).at(-1);
  return t ? { from: t.from, to: t.from + t.text.length } : null;
}

/** The same request for a terminal. The password stays a variable: this page doesn't have it. */
export function curlOf(r: ConsoleInput, c: Pick<SearchCluster, "url" | "username" | "flavor">) {
  const quoted = (s: string) => `'${s.replace(/'/g, "'\\''")}'`;
  const head = `curl -u "${c.username}:$${envPrefix(c.flavor)}_PASSWORD" ${r.method === "HEAD" ? "-I" : `-X ${r.method}`} ${quoted(c.url + r.path)}`;
  return r.body === undefined ? head : `${head} \\\n  -H 'content-type: application/${r.ndjson ? "x-ndjson" : "json"}' --data-binary ${quoted(r.body)}`;
}

