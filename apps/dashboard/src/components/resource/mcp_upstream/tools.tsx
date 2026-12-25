import { useState } from "react";
import { RotateCw, Search } from "lucide-react";
import { rowKey, seen, type ReviewRow } from "@/lib/mcp-gateway-api";
import { useOpenCard } from "../open";
import { useOpenServer } from "./data";
import { Allowed, beyond, Name } from "./overview";
import { ago } from "@/lib/time";
import { allowed, dated, groups, saysOf, undecided } from "./words";

/** Everything it has, by what it does. */
export function Tools() {
  const { up, detail, rows, manages, byOf, wrong } = useOpenServer();
  const { card, project } = useOpenCard();
  const [find, set] = useState("");
  const [asking, ask] = useState(false);
  const word = find.trim().toLowerCase();
  const hits = rows.filter((r) => !word || `${r.name} ${r.listedAs ?? ""} ${saysOf(r)}`.toLowerCase().includes(word));
  const waiting = hits.filter(undecided);
  const rest = hits.filter((r) => !undecided(r));
  const parts: (readonly [string, readonly ReviewRow[], string?])[] = [
    ["Changed", waiting, manages ? "off until you decide" : "off until an admin decides"],
    ...groups.map(([action, name]) => [name, rest.filter((r) => r.kind === "tool" && r.action === action), beyond(up, project.role, action) ? `not as a ${project.role}` : undefined] as const),
    ["Prompts", rest.filter((r) => r.kind === "prompt" && r.state !== "skipped")],
    ["Resources", rest.filter((r) => r.kind === "resource" && r.state !== "skipped")],
    ["Can't be used", rest.filter((r) => r.state === "skipped")],
  ];
  return (
    <div className="mu">
      <div className="mu-top">
        <h2>
          Tools {detail.value ? <small>{rows.filter((r) => r.kind === "tool" && r.state !== "skipped").length}</small> : detail.error && <small>Can&apos;t reach it. These are as they were last decided.</small>}
        </h2>
        <label className="mu-find">
          <Search />
          <input
            value={find}
            onChange={(e) => set(e.target.value)}
            onKeyDown={(e) => {
              if (e.key !== "Escape" || !find) return;
              e.preventDefault();
              e.stopPropagation();
              set("");
            }}
            placeholder="Find a tool" aria-label="Find a tool" autoComplete="off" spellCheck={false} />
        </label>
      </div>
      {parts.map(
        ([name, its, says]) =>
          its.length > 0 && (
            <section key={name} className="mu-group">
              <h3>
                {name}
                <span>{says}</span>
              </h3>
              <ul className="mu-list">
                {its.map((r) => (
                  <li key={rowKey(r)} data-off={(!!detail.value && !allowed(r) && !undecided(r)) || undefined}>
                    <Name row={r}>
                      <strong>{seen(r.name)}</strong>
                      {wrong[rowKey(r)] ? <em role="alert">{wrong[rowKey(r)]}</em> : <span>{r.state === "skipped" ? seen(r.reason ?? "") : saysOf(r)}</span>}
                    </Name>
                    {r.curation?.alias && <code title={r.listedAs}>{r.curation.alias}</code>}
                    <span className="mu-marks mu-quiet">
                      {!!r.findings?.length && <span>roll found something</span>}
                      {r.state === "new" && <span>Not allowed yet</span>}
                    </span>
                    <Allowed row={r} />
                  </li>
                ))}
              </ul>
            </section>
          ),
      )}
      {!hits.length && <p className="mu-quiet mu-none">{word ? `Nothing here is called ${find.trim()}.` : `${card.name} has no tools.`}</p>}
      <footer className="mu-foot">
        <span>
          {up.reviewed_at ? `Last decided ${up.reviewed_by ? `by ${byOf(up.reviewed_by)} ` : ""}on ${dated(up.reviewed_at)}. ` : ""}
          {detail.at ? `${card.name} was asked ${ago(detail.at / 1000, Date.now() / 1000)}.` : ""}
        </span>
        <button
          className="rp-place"
          disabled={asking}
          onClick={() => {
            ask(true);
            void detail.again().finally(() => ask(false));
          }}
        >
          <RotateCw />
          {asking ? "Asking…" : "Ask again"}
        </button>
      </footer>
    </div>
  );
}
