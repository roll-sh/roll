import { useId } from "react";
import { Pick } from "../settings";
import { comesTo } from "./words";

/** What RabbitMQ calls a table: arguments, headers, the definition of a rule. */
export type Table = Record<string, unknown>;

/** A line each, as `x-max-length: 1000`. A value is JSON where it reads as that, and text where it doesn't. */
export function tableOf(text: string): { table: Table; wrong?: string } {
  if (/^\s*\{/.test(text)) {
    try {
      return { table: JSON.parse(text) as Table };
    } catch {
      return { table: {}, wrong: "That JSON isn't complete" };
    }
  }
  const table: Table = {};
  for (const line of text.split("\n")) {
    if (!line.trim()) continue;
    const [, name, value] = /^\s*([^:]+?)\s*:\s*(.*?)\s*$/.exec(line) ?? [];
    if (!name) return { table, wrong: `Write "${line.trim()}" as name: value` };
    if (name in table) return { table, wrong: `${name} is there twice` };
    table[name] = valueOf(value);
  }
  return { table };
}
function valueOf(v: string): unknown {
  try {
    return JSON.parse(v);
  } catch {
    return v;
  }
}
/** The same back as text. One that would be read as something else keeps its quotes. */
export const textOf = (table: Table) =>
  Object.entries(table)
    .map(([k, v]) => `${k}: ${typeof v === "string" && valueOf(v) === v ? v : JSON.stringify(v)}`)
    .join("\n");

/** `["x-max-length: 10000", "At most so many messages"]`: what can be put in with a press. */
export type Offer = readonly [line: string, words: string];
type Props = { name: string; hint?: string; value: string; set: (v: string) => void; offers?: readonly Offer[]; placeholder?: string };
export function TableField({ name, hint, value, set, offers = [], placeholder = "name: value" }: Props) {
  const id = useId();
  const { table, wrong } = tableOf(value);
  const sizes = Object.entries(table).flatMap(([k, v]) => {
    const is = comesTo(k, v);
    return is ? [`${k} is ${is}`] : [];
  });
  const left = offers.filter(([line]) => !(line.split(":")[0] in table));
  return (
    <div className="fl-field">
      <span className="fl-table-name">
        <label htmlFor={id}>{name}</label>
        {left.length > 0 && <Pick plain label={`Add to ${name.toLowerCase()}`} value="Add one" options={left} onChange={(line) => set(value.trimEnd() + (value.trim() ? "\n" : "") + line)} />}
      </span>
      <textarea id={id} className="fl-short" rows={Math.min(8, Math.max(2, value.split("\n").length))} value={value} onChange={(e) => set(e.target.value)} placeholder={placeholder} spellCheck={false} aria-invalid={!!wrong} aria-describedby={id + "s"} />
      {(wrong || hint || sizes.length > 0) && (
        <small id={id + "s"} data-bad={wrong ? "" : undefined}>
          {wrong || [...sizes, hint].filter(Boolean).map((line) => <span key={line}>{line}</span>)}
        </small>
      )}
    </div>
  );
}
