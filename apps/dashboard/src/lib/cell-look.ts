/** How a column of a database's rows is shown: a date as one, a status as a word with a colour, a number to the right. */

export type Look = "id" | "number" | "time" | "yes-no" | "data" | "word" | "text";

const NUMBER = /^(smallint|mediumint|int|integer|int[248]|bigint|varint|tinyint|counter|numeric|decimal|real|float|float[48]|double)\b/i;
const DATA = /^(jsonb?|map<|list<|set<|frozen<)|\[\]$/i;

/** Of a column's name, its type and the values on screen. */
export function lookOf(name: string, type: string, values: (string | null)[]): Look {
  if (/^(id|key|uuid)$|_id$/i.test(name) || /^(time)?uuid$/i.test(type)) return "id";
  if (DATA.test(type)) return "data";
  if (NUMBER.test(type)) return "number";
  if (/^(timestamp|date)/i.test(type)) return "time";
  if (/^bool/i.test(type)) return "yes-no";
  // A query's answer comes without types: what every value looks like says enough.
  const said = type ? [] : values.filter((v): v is string => !!v);
  if (said.length && said.every((v) => /^-?[$€£]?(\d+|\d{1,3}(,\d{3})+)(\.\d+)?$/.test(v))) return "number";
  if (said.length && said.every((v) => /^\d{4}-\d\d-\d\d([ T]\d\d:\d\d|$)/.test(v))) return "time";
  return isWord(values) ? "word" : "text";
}

/** A few short words said again and again: a status, a plan, a country. */
function isWord(values: (string | null)[]) {
  const said = values.filter((v): v is string => !!v);
  const each = new Set(said);
  return said.length > 3 && each.size <= 6 && each.size <= said.length / 2 && said.every((v) => v.length <= 20 && /^\p{L}[\p{L}\d]*([ _-][\p{L}\d]+)?$/u.test(v));
}

export type Tone = "good" | "bad" | "a" | "b" | "c";
const GOOD = /^(ok|paid|active|done|complete|completed|success|succeeded|delivered|enabled|live|ready|approved|published|sent|open)$/i;
const BAD = /^(failed|failure|error|refused|rejected|cancell?ed|declined|expired|blocked|banned|overdue|deleted|disabled)$/i;
const REST: Tone[] = ["a", "b", "c"];

/** Each word's colour: what it says when that's plain, else its place among the others. */
export function tonesOf(values: (string | null)[]): Map<string, Tone> {
  const words = [...new Set(values.filter((v): v is string => !!v))].sort();
  let n = 0;
  return new Map(words.map((w) => [w, GOOD.test(w) ? "good" : BAD.test(w) ? "bad" : REST[n++ % REST.length]]));
}

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/** `2026-12-23 10:42:07.123+00` as its day and its time, in the zone it's written in. The year only when it isn't this one. */
export function timeOf(value: string, year = new Date().getFullYear()): { day: string; time: string } | null {
  const m = /^(\d{4})-(\d\d)-(\d\d)(?:[ T](\d\d:\d\d(?::\d\d)?))?/.exec(value);
  const month = m && MONTHS[Number(m[2]) - 1];
  return m && month ? { day: `${month} ${Number(m[3])}${Number(m[1]) === year ? "" : `, ${m[1]}`}`, time: m[4] ?? "" } : null;
}

/** A long id by its ends: enough to tell it from the others on screen. */
export const shortId = (id: string) => (id.length > 20 ? `${id.slice(0, 8)}…${id.slice(-4)}` : id);
