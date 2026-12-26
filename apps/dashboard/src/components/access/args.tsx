import { formatBytes } from "@/lib/roll-api";
import type { Names } from "@/lib/access-words";

const BOX = "mt-3 max-h-56 overflow-auto rounded-lg border border-line-2 bg-raised p-3 font-mono text-[12px] leading-relaxed text-muted";
/** How many of a request's fields are listed: the rest are in Details. */
const SHOWN = 8;
const LONG = 160;

/** A request's fields, one a line, nested ones by their way there: `source kind: upload`. */
export function fieldsOf(args: unknown, named: (value: string) => string = (v) => v): [name: string, value: string][] {
  const out: [string, string][] = [];
  const walk = (v: unknown, at: string[]) => {
    if (v === null || v === undefined || v === "") return;
    if (Array.isArray(v) && v.some((x) => typeof x === "object")) out.push([at.join(" "), v.length === 1 ? "1 entry" : `${v.length} entries`]);
    else if (Array.isArray(v)) v.length && out.push([at.join(" "), v.map(String).join(", ")]);
    else if (typeof v === "object") for (const [k, x] of Object.entries(v)) walk(x, [...at, k.replaceAll("_", " ")]);
    else out.push([at.join(" "), v === true ? "yes" : v === false ? "no" : named(String(v))]);
  };
  walk(args, []);
  return out;
}

/**
 * What a request would do, readable: a push's ref updates as a list, an upload in words, SQL, CQL or
 * a Redis command as code, anything else field by field (secrets in it were redacted when it was
 * asked). Whole and as it was sent, it's under Details.
 */
export function Args({ args, names }: { args: unknown; names: Names }) {
  const o = (args && typeof args === "object" ? args : {}) as Record<string, unknown>;
  if (Array.isArray(o.updates)) {
    const zero = (s: unknown) => typeof s === "string" && /^0+$/.test(s);
    return (
      <>
        {/* Its client's word, until git sends the push itself. */}
        {o.before_push === true && <p className="mt-3 text-[12px] text-muted">roll on that computer says it will push this. Nothing has been sent yet.</p>}
        <ul className={BOX}>
          {(o.updates as { ref: string; old: string; new: string; action: string }[]).map((u) => (
            <li key={u.ref}>
              <span className={u.action === "delete" ? "text-danger" : "text-fg"}>{u.action}</span> {u.ref}{" "}
              <span className="text-subtle">{zero(u.old) ? "(new)" : zero(u.new) ? "(deleted)" : `${u.old.slice(0, 8)} → ${u.new.slice(0, 8)}`}</span>
            </li>
          ))}
        </ul>
      </>
    );
  }
  // Too big to show: its size, and the commit its sender says it is.
  if (typeof o.upload === "string" && typeof o.bytes === "number")
    return (
      <p className="mt-3 text-[13px] text-muted">
        {o.upload === "image" ? "An image" : "A folder"} of {formatBytes(o.bytes)}
        {typeof o.commit === "string" && (
          <>
            , said to be commit <span className="font-mono text-[12px] text-fg">{o.commit.slice(0, 8)}</span>
            {o.uncommitted_changes === true && " with changes that aren't committed"}
          </>
        )}
        .{o.no_traffic === true && " It's built, and doesn't go live yet."}
      </p>
    );
  // An upstream MCP server's tool: what the agent sends it, in the agent's words (it may have read
  // them anywhere), redacted as roll keeps any request.
  if (typeof o.tool === "string" && o.arguments !== undefined) {
    return (
      <div className={BOX}>
        <p className="font-sans text-[12px] text-subtle">
          The agent sends <span className="font-mono text-fg">{o.tool}</span> these arguments, in its own words:
        </p>
        <pre className="mt-2 whitespace-pre-wrap text-fg">{JSON.stringify(o.arguments, null, 2)}</pre>
      </div>
    );
  }
  const code = typeof o.sql === "string" ? o.sql : typeof o.query === "string" ? o.query : Array.isArray(o.statements) ? (o.statements as { sql?: unknown }[]).map((s) => String(s?.sql ?? "")).join(";\n") : Array.isArray(o.command) ? (o.command as unknown[]).join(" ") : null;
  if (code !== null) return <pre className={`${BOX} whitespace-pre-wrap text-fg`}>{code}</pre>;
  const fields = fieldsOf(args, (v) => names.project(v) ?? v);
  if (fields.length === 0) return null;
  return (
    <dl className="mt-3 grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-1 text-[12px]">
      {fields.slice(0, SHOWN).map(([name, value], i) => (
        <div key={i} className="contents">
          <dt className="text-subtle">{name || "value"}</dt>
          <dd className="text-fg [overflow-wrap:anywhere]">{value.length > LONG ? `${value.slice(0, LONG)}…` : value}</dd>
        </div>
      ))}
      {fields.length > SHOWN && <dd className="col-start-2 text-subtle">and {fields.length - SHOWN} more, in Details</dd>}
    </dl>
  );
}
