import { Fragment } from "react";
import { SentLines } from "@/components/sent-lines";
import type { Names } from "@/lib/access-words";
import { fieldLines, fieldsOf, seen, whole, word, type SentLine } from "@/lib/sent";

const BOX = "mt-3 rounded-lg border border-line-2 bg-raised p-3 font-mono text-[12px] leading-relaxed text-muted [overflow-wrap:anywhere]";

/** Whether `x` is a push's update and nothing more: a commit is told by its start, so it has to be one. */
const update = (x: unknown) => {
  const o = x && typeof x === "object" && !Array.isArray(x) ? (x as Record<string, unknown>) : null;
  return !!o && Object.keys(o).length === 4 && [o.ref, o.action].every((v) => typeof v === "string" && whole(v)) && [o.old, o.new].every((v) => typeof v === "string" && /^[0-9a-f]+$/.test(v));
};

/** Whether `x` is one SQL statement that roll kept whole. */
const statement = (x: unknown) => !!x && typeof x === "object" && !Array.isArray(x) && !("…" in x) && typeof (x as { sql?: unknown }).sql === "string" && whole((x as { sql: string }).sql);

/**
 * What a request would do, readable: a push's ref updates as a list, SQL, CQL or a Redis command as
 * code, anything else field by field (secrets in it were redacted when it was asked). Whoever asks
 * picks the fields, so the readable parts are only for what they show whole (roll cut nothing in it), and every other field
 * stands under them, in sight. `first`: lines that go before them.
 */
export function Args({ args, names, first = [] }: { args: unknown; names: Names; first?: SentLine[] }) {
  const o = (args && typeof args === "object" && !Array.isArray(args) ? args : {}) as Record<string, unknown>;
  const lines = (sent: SentLine[]) => <SentLines className="mt-3" lines={[...first, ...sent]} />;
  const besides = (...shown: string[]) => lines(fieldsOf(Object.fromEntries(Object.entries(o).filter(([k]) => !shown.includes(k))), names.project));
  if (Array.isArray(o.updates) && o.updates.length > 0 && o.updates.every(update) && (o.before_push === undefined || o.before_push === true)) {
    const zero = (s: string) => /^0+$/.test(s);
    return (
      <>
        {/* Its client's word, until git sends the push itself. */}
        {o.before_push === true && <p className="mt-3 text-[12px] text-muted">roll on that computer says it will push this. Nothing has been sent yet.</p>}
        <ul className={BOX}>
          {(o.updates as { ref: string; old: string; new: string; action: string }[]).map((u, i) => (
            <li key={i}>
              <span className={u.action === "delete" ? "text-danger" : "text-fg"}>{seen(u.action)}</span> {seen(u.ref)}{" "}
              <span className="text-subtle">{zero(u.old) ? "(new)" : zero(u.new) ? "(deleted)" : `${seen(u.old.slice(0, 8))} → ${seen(u.new.slice(0, 8))}`}</span>
            </li>
          ))}
        </ul>
        {besides("updates", "before_push")}
      </>
    );
  }
  // An upstream MCP server's tool: what the agent sends it, in the agent's words (it may have read
  // them anywhere), redacted as roll keeps any request.
  if (typeof o.tool === "string" && whole(o.tool) && o.arguments !== undefined && whole(o.arguments)) {
    return (
      <>
        <div className={BOX}>
          <p className="font-sans text-[12px] text-subtle">
            The agent sends <span className="font-mono text-fg">{seen(o.tool)}</span> these arguments, in its own words:
          </p>
          <pre className="mt-2 whitespace-pre-wrap text-fg">{seen(JSON.stringify(o.arguments, null, 2))}</pre>
        </div>
        {besides("tool", "arguments")}
      </>
    );
  }
  const field = ["sql", "query"].find((k) => typeof o[k] === "string" && whole(o[k])) ?? (Array.isArray(o.command) && whole(o.command) ? "command" : null);
  if (field)
    return (
      <>
        <pre className={`${BOX} whitespace-pre-wrap text-fg`}>{field === "command" ? (o.command as unknown[]).map(word).join(" ") : seen(o[field] as string)}</pre>
        {besides(field)}
      </>
    );
  // roll sqlite's and roll mysql's queries may have several statements, each with its values.
  if (Array.isArray(o.statements) && o.statements.length > 0 && o.statements.every(statement))
    return (
      <>
        {(o.statements as { sql: string }[]).map(({ sql, ...rest }, i) => (
          <Fragment key={i}>
            <pre className={`${BOX} whitespace-pre-wrap text-fg`}>{seen(sql)}</pre>
            {Object.keys(rest).length > 0 && <SentLines className="mt-2" lines={fieldsOf(rest, names.project)} />}
          </Fragment>
        ))}
        {besides("statements")}
      </>
    );
  return lines(fieldLines(args, names.project));
}
