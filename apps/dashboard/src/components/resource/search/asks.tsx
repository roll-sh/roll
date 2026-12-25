import { useState } from "react";
import { ShellDialog } from "@/components/lazy-dialogs";
import { formatCount } from "@/lib/format-count";
import { formatBytes } from "@/lib/roll-api";
import { Button } from "../states";
import type { Loss } from "./requests";

const FEW = 4;

/** What's asked before requests take something away: what that is, by its size and its names. */
export type Asked = {
  losses: readonly Loss[];
  /** What it's done to, and what undoes it. */
  where: string;
  /** What the cluster is called, typed where there's no one name or pattern to type. */
  name: string;
  /** Its indexes couldn't be read, and why. */
  unread?: string;
  /** The cluster doesn't take a pattern for it: only the names it stands for could be written out. */
  refuses?: boolean;
  answer: (yes: boolean) => void;
};

export function Asks({ of: { losses, where, name, unread, refuses, answer }, open, gone }: { of: Asked; open: boolean; gone: () => void }) {
  const [typed, type] = useState("");
  const only = losses.length === 1 ? losses[0] : undefined;
  const typing = !refuses && losses.some((l) => l.word);
  const word = only?.word && only.word.length <= 48 ? only.word : name;
  const ready = !typing || typed === word;
  const nothing = refuses && !losses.some((l) => l.of?.length);
  const closes = losses.every((l) => l.asks.startsWith("close"));
  return (
    <ShellDialog
      open={open}
      onClose={() => answer(false)}
      onExited={gone}
      title={refuses ? `${name} doesn't ${closes ? "close" : "delete"} by pattern` : only ? `${only.asks[0].toUpperCase()}${only.asks.slice(1)}?` : "Run them?"}
      lead={where}
      className="w-[min(480px,100%)]"
      footer={
        <>
          <Button autoFocus={!typing} onClick={() => answer(false)}>
            {nothing ? "Close" : "Cancel"}
          </Button>
          {!nothing && (
            <Button data-main={refuses || undefined} data-danger={!refuses || undefined} disabled={!ready} onClick={() => answer(true)}>
              {refuses ? "Write out the names" : only ? only.yes : "Run them"}
            </Button>
          )}
        </>
      }
    >
      <form
        className="se-asks"
        onSubmit={(e) => {
          e.preventDefault();
          if (ready && !refuses) answer(true);
        }}
      >
        {losses.map((l, i) => (
          <Lost key={i} of={l} titled={!only} refused={refuses} unread={unread} />
        ))}
        {typing && (
          <label>
            <span>
              Type <code>{word}</code> to confirm
            </span>
            <input autoFocus value={typed} onChange={(e) => type(e.target.value)} spellCheck={false} autoComplete="off" autoCapitalize="none" />
          </label>
        )}
      </form>
    </ShellDialog>
  );
}

function Lost({ of: { asks, of, part, word, pattern }, titled, refused, unread }: { of: Loss; titled: boolean; refused?: boolean; unread?: string }) {
  const [all, showAll] = useState(false);
  const docs = of?.reduce((n, k) => n + k.docs, 0) ?? 0;
  const bytes = of?.reduce((n, k) => n + (k.bytes ?? 0), 0) ?? 0;
  const amount = `${formatCount(docs)} ${docs === 1 ? "document" : "documents"}, ${formatBytes(bytes)}`;
  return (
    <section>
      {titled && <h3>{asks[0].toUpperCase() + asks.slice(1)}</h3>}
      {unread ? (
        <p>{`What it holds couldn't be read: ${unread}`}</p>
      ) : of && !of.length ? (
        <p>Nothing is called that right now.</p>
      ) : (
        of && <p>{refused ? `${pattern} names ${of.length === 1 ? "one index" : `${formatCount(of.length)} indexes`}: ${amount}` : part ? `Of ${amount} in all.` : amount}</p>
      )}
      {of && (of.length > 1 || (of.length === 1 && word?.includes("*"))) && (
        <>
          <ul tabIndex={all ? 0 : undefined} aria-label="Their names">
            {(all ? of : of.slice(0, of.length > FEW + 1 ? FEW : of.length)).map((k) => (
              <li key={k.name}>
                <span title={k.name}>{k.name}</span>
                <small>{formatBytes(k.bytes ?? 0)}</small>
              </li>
            ))}
          </ul>
          {!all && of.length > FEW + 1 && (
            <button type="button" className="se-all" onClick={() => showAll(true)}>
              {`All ${formatCount(of.length)}`}
            </button>
          )}
        </>
      )}
    </section>
  );
}
