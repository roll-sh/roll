import { Check, Copy } from "lucide-react";
import { useCopied } from "../top-row";
import type { DnsRecord } from "./domain-records";

/** A small button that copies one thing. */
export function CopyIt({ text }: { text: string }) {
  const [copied, copy] = useCopied();
  return (
    <button type="button" className="sk-button sk-icon" title="Copy" aria-label={copied ? "Copied" : "Copy " + text} data-copied={copied || undefined} onClick={() => copy(text)}>
      {copied ? <Check /> : <Copy />}
    </button>
  );
}

/** What to add, each part of it to copy, with what's there now. */
export function Records({ of }: { of: readonly DnsRecord[] }) {
  return (
    <div className="ap-records" role="table" aria-label="DNS records">
      {of.map((r) => (
        <div key={r.type} role="row" data-state={r.state}>
          <span role="cell" className="ap-record-state">
            {r.state === "found" ? <Check aria-label="Found" /> : <i aria-hidden />}
          </span>
          <b role="cell">{r.type}</b>
          <span role="cell">
            <small>Name</small>
            <code>{r.name}</code>
            <CopyIt text={r.name} />
          </span>
          <span role="cell">
            <small>{r.type === "TXT" ? "Value" : "Points at"}</small>
            <code>{r.value}</code>
            <CopyIt text={r.value} />
          </span>
          {r.says && <p>{r.says}</p>}
        </div>
      ))}
    </div>
  );
}
