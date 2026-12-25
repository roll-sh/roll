import { optionText, optionValue, PROCESSOR_FORMS, processorSummary, type OptionSpec, type Pipeline, type Processor, type SimDoc, type StepStatus } from "@/lib/search-pipelines";
import type { Held } from "./indexes";

/** What a step does, in a word or two, and in a sentence. The engine's own name is said beside it. */
export const STEPS: Record<string, readonly [string, string]> = {
  dissect: ["Take a text apart", "At fixed places, as a line of a log"],
  grok: ["Take a text apart by patterns", "Where its parts aren't always in the same places"],
  set: ["Set a field", "To a value, or to what another field has"],
  rename: ["Rename a field", "And keep its value"],
  remove: ["Remove fields", "So they're never stored"],
  convert: ["Change its type", "A text that's a number becomes one"],
  date: ["Read a date", "However it's written"],
  json: ["Read JSON", "A text that is JSON becomes fields"],
  kv: ["Read names and values", "As in a=1&b=2"],
  csv: ["Read a CSV line", "Into fields you name"],
  gsub: ["Replace in a text", "Everything a pattern finds"],
  split: ["Split into a list", "Wherever a sign stands"],
  join: ["Join a list", "Into one text"],
  append: ["Add to a list", "One value or more"],
  lowercase: ["Small letters", "All of a text"],
  uppercase: ["Capital letters", "All of a text"],
  trim: ["Trim it", "Spaces before and after go"],
  html_strip: ["Take out HTML", "And keep the text"],
  urldecode: ["Decode an address", "%20 becomes a space"],
  user_agent: ["Read the browser", "Its name and system, of a user agent"],
  geoip: ["Find where an IP is", "Its country and city"],
  uri_parts: ["Take an address apart", "Its host, path and query"],
  inference: ["Ask a model", "And store what it answers"],
  dot_expander: ["Unfold a name with dots", "a.b becomes b in a"],
  foreach: ["Do it for each in a list", "One step for every value"],
  script: ["Run a script", "In Painless, for everything else"],
  pipeline: ["Run another pipeline", "And go on after it"],
  drop: ["Leave the document out", "It isn't stored, and nobody is told"],
  fail: ["Refuse the document", "With a message to whoever sent it"],
};
export const stepName = (type: string) => STEPS[type]?.[0] ?? type;
/** Those people use, as they stand above, then the engine's others by name. */
export const inUse = (types: readonly string[]) => {
  const known = Object.keys(STEPS);
  return [...known.filter((t) => types.includes(t)), ...types.filter((t) => !(t in STEPS)).sort()];
};
export const steps = (n: number) => `${n} ${n === 1 ? "step" : "steps"}`;

const KEYS: Record<string, string> = {
  field: "Field",
  value: "Value",
  copy_from: "Or the field it's copied from",
  target_field: "Into the field",
  ignore_missing: "Go on without it when it isn't there",
  type: "Into",
  formats: "How it's written, one on each line",
  timezone: "Time zone",
  patterns: "Patterns, one on each line",
  pattern_definitions: "Patterns of your own, as JSON",
  pattern: "Pattern",
  replacement: "What stands there instead",
  separator: "The sign between them",
  add_to_root: "Beside the other fields, not inside one",
  field_split: "Between two of them",
  value_split: "Between a name and its value",
  target_fields: "The fields, one on each line",
  lang: "Language",
  source: "Script",
  params: "Its values, as JSON",
  name: "Pipeline",
  message: "What it says",
};
const OF: Record<string, string> = { "remove.field": "Fields, one on each line", "append.value": "Values, one on each line", "rename.target_field": "New name", "gsub.pattern": "What's replaced, as a pattern" };
export const labelOf = (type: string, o: OptionSpec) => OF[`${type}.${o.key}`] ?? (o.inverse ? o.label! : (KEYS[o.key] ?? o.key));
export const TYPES: Record<string, string> = { integer: "A whole number", long: "A large whole number", float: "A number", double: "A precise number", boolean: "True or false", string: "Text", ip: "An IP address", auto: "Whatever it looks like" };

/** What's missing before it can be saved or tried. */
export function missing(p: Processor): string | undefined {
  for (const o of PROCESSOR_FORMS[p.type] ?? []) if (o.required && (p.options[o.key] === undefined || p.options[o.key] === "")) return `${stepName(p.type)} needs this: ${labelOf(p.type, o).replace(/, one on each line$/, "")}.`;
  if (p.type === "set" && p.options.value === undefined && p.options.copy_from === undefined) return `${stepName(p.type)} needs a value, or a field it's copied from.`;
  for (const f of p.onFailure ?? []) {
    const no = missing(f);
    if (no) return no;
  }
}

/** What stands in a field of a form: a text as it is, unless it would be read as something else. */
export function written(o: OptionSpec, v: unknown): string {
  if (o.kind !== "json" || typeof v !== "string" || !v) return String(optionText(o, v));
  try {
    JSON.parse(v);
    return JSON.stringify(v);
  } catch {
    return v;
  }
}
/** A space between two words is a sign too, and nothing can stand where something was. */
const AS_TYPED = ["separator", "field_split", "value_split", "replacement"];
export const readAs = (o: OptionSpec, text: string) => (AS_TYPED.includes(o.key) ? text || (o.key === "replacement" ? "" : undefined) : optionValue(o, text));
/** All a step has been told, in words, for whoever can only look. Also what its form has no field for. */
export function saidOf({ type, options, if: only, ignoreFailure, description, tag }: Processor): { name: string; says: string; plain?: true }[] {
  const form = PROCESSOR_FORMS[type] ?? [];
  const known = form.flatMap((o) => {
    const v = options[o.key];
    if (v === undefined) return [];
    if (o.kind === "bool") return [{ name: labelOf(type, o), says: optionText(o, v) ? "Yes" : "No", plain: true as const }];
    const name = o.key === "copy_from" ? "The field it's copied from" : labelOf(type, o).replace(/, (?:one on each line|as JSON)$/, "");
    const says = written(o, v);
    if (o.kind === "select") return [{ name, says: TYPES[says] ?? says.replace(/^./, (l) => l.toUpperCase()), plain: true as const }];
    return [says ? { name, says } : { name, says: "Nothing", plain: true as const }];
  });
  const others = Object.entries(options).filter(([k, v]) => v !== undefined && !form.some((o) => o.key === k));
  return [
    ...known,
    ...others.map(([name, v]) => ({ name, says: typeof v === "string" ? v : JSON.stringify(v, null, 2) })),
    ...(only ? [{ name: "Only if", says: only }] : []),
    ...(ignoreFailure ? [{ name: "Go on when it fails", says: "Yes", plain: true as const }] : []),
    ...(description ? [{ name: "Note", says: description, plain: true as const }] : []),
    ...(tag ? [{ name: "Tag", says: tag }] : []),
  ];
}
/** What a step begins with. The engine wants a replacement, also where that's nothing. */
export const begins = (type: string): Processor => ({ type, options: type === "gsub" ? { replacement: "" } : {} });

const list = (v: unknown) => [v ?? []].flat().map(String).join(", ");
/** A step's own part, beside its name. */
export function saysOf(p: Processor): string {
  if (p.description) return p.description;
  const { field: f, value, target_field: to } = p.options;
  switch (p.type) {
    case "set":
      return !f ? "" : p.options.copy_from !== undefined ? `${f} from ${p.options.copy_from}` : `${f} is ${leaf(value) ?? "…"}`;
    case "rename":
      return f ? `${f} to ${to ?? "…"}` : "";
    case "convert":
      return f ? `${f} to ${(TYPES[String(p.options.type)] ?? "…").replace(/^./, (l) => l.toLowerCase())}` : "";
    case "remove":
      return list(f ?? p.options.keep);
    case "append":
      return f ? `${list(value)} to ${f}` : "";
    case "dissect":
      return String(p.options.pattern ?? "");
    case "grok":
      return list(p.options.patterns);
    case "date":
      return f ? `${f}, written ${list(p.options.formats)}` : "";
    case "drop":
      return p.if ? "" : "every document";
    case "script":
    case "pipeline":
    case "fail":
      return processorSummary(p);
    default:
      return f ? `${f}${to ? ` into ${to}` : ""}` : "";
  }
}

/** What it did to the document that was tried. */
export const DID: Record<StepStatus, string> = { success: "Done", error: "Failed", error_ignored: "Failed, and went on", skipped: "Not for this one", dropped: "Left it out" };

export type Raw = Record<string, unknown> & { processors?: Record<string, { name?: string }>[]; on_failure?: Record<string, { name?: string }>[]; _meta?: { managed?: boolean }; description?: string; modified_date?: string };
export const managed = (p: Raw) => p._meta?.managed === true;
/** All of it but its dates, to see whether it's still the one that was opened. */
export const bareOf = ({ created_date: _, created_date_millis: __, modified_date: ___, modified_date_millis: ____, ...p }: Raw) => JSON.stringify(p);
const kinds = (p: Raw) => (p.processors ?? []).map((s) => stepName(Object.keys(s)[0] ?? ""));
const inLine = (names: readonly string[]) => [...new Set(names)].map((s, i) => (i ? s.replace(/^./, (l) => l.toLowerCase()) : s));
/** What it does, where nobody wrote that down. */
export const inShort = (p: Raw) => p.description || inLine(kinds(p)).join(", ");
/** The same for a line of the list: the first two, and how many steps come besides. */
export function inBrief(p: Raw) {
  const names = kinds(p);
  const first = inLine(names).slice(0, 2);
  const more = names.length - first.length;
  return p.description || `${first.join(", ")}${more ? ` and ${more} more` : ""}`;
}
/** One like it that's somebody's own. */
export const copyOf = ({ rest: { _meta, version: _, deprecated: __, ...rest }, ...p }: Pipeline): Pipeline => ({ ...p, rest: { ...rest, ...((_meta as { managed?: boolean } | undefined)?.managed ? {} : _meta !== undefined && { _meta }) } });

export type User = { of: Held; as: "default" | "final" };
/** Who runs each: indexes by themselves, a data stream as one. */
export function usersOf(settings: Record<string, { settings?: { index?: { default_pipeline?: string; final_pipeline?: string } } }>, all: readonly Held[]) {
  const by = new Map<string, User[]>();
  for (const h of all)
    for (const as of ["default", "final"] as const) {
      // Of a stream it's the index that's written to now that counts.
      const id = settings[h.parts.at(-1)!.index]?.settings?.index?.[`${as}_pipeline`];
      if (id && id !== "_none") by.set(id, [...(by.get(id) ?? []), { of: h, as }]);
    }
  return by;
}
/** The pipelines that run this one as one of their steps. */
export const callers = (id: string, all: Record<string, Raw>) => Object.keys(all).filter((k) => k !== id && [...(all[k]!.processors ?? []), ...(all[k]!.on_failure ?? [])].some((p) => p.pipeline?.name === id));

export type Change = { name: string; before?: string; after?: string };
/** `undefined` stays that. */
const leaf = (v: unknown): string => (typeof v === "string" ? v : JSON.stringify(v));
function flat(v: unknown, before = "", into = new Map<string, string>()) {
  if (v && typeof v === "object" && !Array.isArray(v) && (Object.keys(v).length || !before)) for (const [k, x] of Object.entries(v)) flat(x, before ? `${before}.${k}` : k, into);
  else into.set(before, leaf(v));
  return into;
}
/** A document field by field, as it was and as it becomes. */
export function changes({ input, output }: Pick<SimDoc, "input" | "output">): Change[] {
  const [was, is] = [flat(input), flat(output)];
  return [...[...is].map(([name, after]) => ({ name, after, before: was.get(name) })), ...[...was].filter(([name]) => !is.has(name)).map(([name, before]) => ({ name, before }))];
}

/** Something to begin with, and a document it can be tried on at once. */
export const STARTS: readonly { name: string; says: string; as: string; doc: Record<string, unknown>; processors: Record<string, unknown>[] }[] = [
  {
    name: "Take a log line apart",
    says: "The address, the path and the status become fields of their own",
    as: "web-logs",
    doc: { message: "203.0.113.7 GET /index.html 200" },
    processors: [{ dissect: { field: "message", pattern: "%{client.ip} %{http.method} %{url.path} %{http.status}" } }, { convert: { field: "http.status", type: "integer" } }],
  },
  {
    name: "Read a date",
    says: "A date that's written for people becomes one that can be put in order",
    as: "orders",
    doc: { order: 1042, ordered: "24.12.2026 09:30" },
    processors: [{ date: { field: "ordered", formats: ["dd.MM.yyyy HH:mm"], target_field: "ordered_at" } }],
  },
  {
    name: "Leave out what shouldn't be stored",
    says: "Some fields go, and some documents too",
    as: "visits",
    doc: { path: "/cart", user: "maya", card_number: "0000 0000" },
    processors: [{ remove: { field: "card_number", ignore_missing: true } }, { drop: { if: "ctx.path == '/health'" } }],
  },
];

/** A document with the fields its steps begin with, for somebody to fill in. */
export function blank(p: Pipeline): string {
  const made = new Set<string>(), asked = new Set<string>();
  for (const { type, options: o } of p.processors) {
    const reads = type === "set" || type === "append" ? [o.copy_from] : [o.field].flat();
    for (const f of reads) if (typeof f === "string" && f && !f.startsWith("_ingest.") && !made.has(f)) asked.add(f);
    for (const f of [type === "set" ? o.field : o.target_field].flat()) if (typeof f === "string") made.add(f);
    // What's taken out of a text is made here too.
    for (const m of `${o.pattern ?? ""} ${[o.patterns ?? []].flat().join(" ")}`.matchAll(/%\{(?:\w+:)?([\w.@-]+)/g)) made.add(m[1]!);
  }
  // A name with dots is a field inside another, also here.
  const doc: Record<string, unknown> = {};
  for (const f of asked.size ? asked : ["message"]) {
    const names = f.split(".");
    const last = names.pop()!;
    let into = doc;
    for (const n of names) into = (typeof into[n] === "object" ? into[n] : (into[n] = {})) as Record<string, unknown>;
    into[last] ??= "";
  }
  return JSON.stringify(doc, null, 2);
}
