import { useMemo } from "react";
import { Copy } from "lucide-react";
import { copyOrSay } from "@/lib/notice";
import type { QueryOutput } from "@/lib/roll-api";
import { Beside } from "../beside";
import type { GridRow } from "../grid";

export type Result = QueryOutput["results"][number];

function pretty(value: string) {
  if (!/^\s*[[{]/.test(value)) return null;
  try {
    return JSON.stringify(JSON.parse(value), null, 2);
  } catch {
    return null;
  }
}
/** One row of an answer, on lines of its own. */
export function AnswerRow({ columns, row, at, close }: { columns: readonly string[]; row: GridRow; at: number; close: () => void }) {
  const laid = useMemo(() => row.map((v) => (v === null ? null : pretty(v))), [row]);
  return (
    <Beside title={`Row ${at + 1}`} close={close}>
      <dl className="pg-row">
        {columns.map((name, i) => {
          const v = row[i];
          return (
            <div key={i}>
              <dt>{name}</dt>
              <dd data-code={!!laid[i] || undefined}>{v === null ? <i>null</i> : v === "" ? <i>empty</i> : (laid[i] ?? v)}</dd>
              <span>
                {v !== null && (
                  <button className="pg-small" title="Copy" aria-label={`Copy ${name}`} onClick={() => void copyOrSay(v)}>
                    <Copy />
                  </button>
                )}
              </span>
            </div>
          );
        })}
      </dl>
    </Beside>
  );
}
