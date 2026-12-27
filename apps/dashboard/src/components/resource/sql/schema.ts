import type { Link, Parts } from "./host";
import type { Table } from "./tables";

/** One table as a product's schema answer has it, made into what the table browser reads. */
export type Whole = {
  table: Table;
  columns: Parts["columns"];
  indexes: Parts["indexes"];
  /** Its foreign keys. */
  links: readonly Link[];
};
/** What one table is made of, and which others point at it, from an answer that has all of them. */
export function partsOf(all: readonly Whole[], id: string, words: boolean): Parts {
  const it = all.find((w) => w.table.id === id);
  if (!it) throw new Error("This table is gone.");
  const same = (l: Link) => l.table === it.table.name && l.schema === it.table.schema;
  // The other way round: its own columns first, as everywhere.
  const referenced_by = all.flatMap(({ table, links }) => links.filter(same).map((l): Link => ({ name: l.name, schema: table.schema, table: table.name, columns: l.their_columns, their_columns: l.columns })));
  return {
    columns: words ? it.columns : it.columns.map(({ default: _, comment: __, labels: ___, ...c }) => c),
    indexes: words ? it.indexes : it.indexes.map(({ definition: _, ...i }) => i),
    index_count: it.indexes.length,
    references: [...it.links],
    references_count: it.links.length,
    referenced_by,
    referenced_by_count: referenced_by.length,
  };
}
