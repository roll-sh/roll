import { formatJson, jsonSpans, sourceCells, type JsonSpan } from "@/lib/search-docs";

/** Somebody else changed or deleted a document since it was opened, so what was typed wasn't taken. */
export class Changed extends Error {}

/** A field somebody else changed meanwhile. Nothing where a side has no such field. */
export type Change = { name: string; theirs?: string; yours?: string; /** You changed it too, to something else. */ both: boolean };

/** What they changed since `base` that isn't in yours, field by field. */
export function changesOf(base: string, yours: string, theirs: string): Change[] {
  const [b, y, t] = [base, yours, theirs].map((s) => sourceCells(s));
  return [...new Set([...t.keys(), ...b.keys()])].flatMap((name) => {
    const [was, mine, now] = [b.get(name), y.get(name), t.get(name)];
    return now === was || now === mine ? [] : [{ name, theirs: now, yours: mine, both: mine !== was }];
  });
}

type Node = { text: string; entries?: Map<string, Node> };
function nodeOf(text: string): Node {
  const flat = formatJson(text, 0);
  const node = (s: JsonSpan): Node => ({ text: flat.slice(s.start, s.end), entries: s.entries && new Map(s.entries.map(([k, v]) => [k, node(v)])) });
  return node(jsonSpans(flat));
}
/** Yours, with what only they changed. Where both did, yours stands. No number is read, so none loses a digit. */
export function merged(base: string, yours: string, theirs: string): string {
  const pick = (b?: Node, y?: Node, t?: Node): string | undefined => {
    if (y?.entries && t?.entries) {
      const members = [...new Set([...y.entries.keys(), ...t.entries.keys()])].flatMap((k) => {
        const v = pick(b?.entries?.get(k), y.entries!.get(k), t.entries!.get(k));
        return v === undefined ? [] : [`${JSON.stringify(k)}:${v}`];
      });
      return `{${members.join(",")}}`;
    }
    return y?.text === b?.text ? t?.text : y?.text;
  };
  return formatJson(pick(nodeOf(base), nodeOf(yours), nodeOf(theirs))!);
}
