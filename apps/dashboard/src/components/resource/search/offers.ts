import { applyCompletion, complete } from "@/lib/search-console";
import { API_PATHS, COMMON_PARAMS, PARAMS } from "@/lib/search-params.generated";
import type { MappedField } from "@/lib/search-docs";
import type { Offer } from "../nosql/editor";
import { requestsIn } from "./requests";

const PARAM_TABLE = { params: PARAMS, common: COMMON_PARAMS, apis: API_PATHS };

/** What could come next in requests as they're typed: names, paths, the words of a query and the fields of its index. */
export function offersIn(t: string, caret: number, asked: boolean, indices: string[], fields: MappedField[]): Offer | null {
  if (!asked && !/[\w."/?&=*-]$/.test(t.slice(0, caret))) return null;
  const line = t.lastIndexOf("\n", caret - 1) + 1;
  const every = requestsIn(t);
  const i = every.findLastIndex((r) => r.from <= caret);
  // A word alone on its line is where another one begins.
  const alone = /^[ \t]*[a-z]*$/i.test(t.slice(line, caret));
  const start = alone || i < 0 ? line : every[i].from;
  const end = alone ? caret : (every[i + 1]?.from ?? t.length);
  const own = t.slice(start, end);
  // Notes aren't JSON. As many spaces keep every place where it was.
  const plain = own.replace(/^[ \t]*(?:#|\/\/).*$/gm, (n) => " ".repeat(n.length));
  const found = complete(plain, caret - start, { indices, fields, params: PARAM_TABLE });
  return (
    found && {
      from: start + found.from,
      items: found.items.map((s) => ({
        name: s.label,
        kind: s.kind,
        note: s.detail ?? (s.kind === "index" ? "index" : undefined),
        take: () => {
          // What a field is to match is a word there far more often than an object.
          const word = s.value === "{}" && /"(?:match(?:_phrase(?:_prefix)?)?|term|prefix|wildcard|regexp|fuzzy)"\s*:\s*\{\s*$/.test(own.slice(0, found.from));
          const done = applyCompletion(own, found, word ? { ...s, value: '""' } : s);
          const begins = s.kind === "method" && !own.slice(found.to).trim();
          return { text: t.slice(0, start) + done.text + (begins ? " /" : "") + t.slice(end), at: start + done.cursor + (begins ? 2 : 0), more: begins || s.label.endsWith("/") };
        },
      })),
    }
  );
}
