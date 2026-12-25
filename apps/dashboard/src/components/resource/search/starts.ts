import type { Flavor } from "@/lib/search-api";
import type { MappedField } from "@/lib/search-docs";
import type { Can } from "../page";
import { leaves } from "./documents";

/** What people begin with in the console, about the largest index there is. Only what this person may run. */
export function startsFor(flavor: Flavor, index: string | undefined, fields: readonly MappedField[], can: Pick<Can, "change" | "manage">): { name: string; text: string }[] {
  const json = (line: string, body?: object) => (body ? `${line}\n${JSON.stringify(body, null, 2)}` : line);
  const plain = new Set(leaves(fields));
  const by = fields.find((f) => f.type === "keyword" && plain.has(f.name))?.name;
  const words = fields.find((f) => f.type === "text" && plain.has(f.name))?.name;
  const at = index && encodeURIComponent(index);
  return [
    ...(at ? [{ name: `Look through ${index}`, text: json(`GET /${at}/_search`, { query: { match_all: {} }, size: 20 }) }] : []),
    ...(at && words ? [{ name: `Find a word in ${words}`, text: json(`GET /${at}/_search`, { query: { match: { [words]: "" } } }) }] : []),
    ...(at && by ? [{ name: `Count them by ${by}`, text: json(`GET /${at}/_search`, { size: 0, aggs: { [by]: { terms: { field: by, size: 20 } } } }) }] : []),
    ...(at && flavor === "elasticsearch" ? [{ name: "Ask in ES|QL", text: `POST /_query\n{\n  "query": """\n    FROM ${index}\n    | LIMIT 20\n  """\n}` }] : []),
    ...(can.change ? [{ name: "Make an index", text: json("PUT /things", { mappings: { properties: { title: { type: "text" }, price: { type: "float" }, tags: { type: "keyword" }, at: { type: "date" } } } }) }] : []),
    ...(can.manage
      ? [
          { name: "Every index by size", text: "GET /_cat/indices?format=json&s=store.size:desc" },
          { name: "How the cluster is doing", text: "GET /_cluster/health" },
        ]
      : []),
  ];
}
