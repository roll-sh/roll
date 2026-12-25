import { useState } from "react";
import type { RedisKey, RedisReply } from "@/lib/redis-api";
import { CopyButton } from "../copy";
import { Button } from "../states";
import { run, useRedis, why } from "./data";
import { bytes, laidOut, partOfAll, types } from "./words";

const PAGE = 100;
/** A longer text is cut here, and says so. */
const LONG = 64 * 1024;

type Part = { text?: string; /** All of it, in bytes. */ length?: number; rows: readonly (readonly [string, string])[]; /** How many entries there are. */ all?: number; /** Asks for the next ones. */ next?: string };
const list = (r: RedisReply | undefined): RedisReply[] => (Array.isArray(r) ? r : []);
const said = (r: RedisReply | undefined): string => (r === null || r === undefined ? "" : Array.isArray(r) ? r.map(said).join(" ") : String(r));
const pairs = (r: RedisReply[]) => Array.from({ length: Math.floor(r.length / 2) }, (_, i) => [said(r[i * 2]), said(r[i * 2 + 1])] as const);
const more = (cursor: RedisReply | undefined) => (said(cursor) === "0" ? undefined : said(cursor));

/** What says how many entries there are, and what one of them is called. */
const entries: Record<string, readonly [command: string, one: string]> = {
  hash: ["HLEN", "field"],
  list: ["LLEN", "item"],
  set: ["SCARD", "member"],
  zset: ["ZCARD", "member"],
  stream: ["XLEN", "message"],
};

/** A page of what a key holds, by one command of its type. */
async function read(id: string, { key, type }: RedisKey, next?: string): Promise<Part> {
  const ask = (...command: string[]) => run(id, command);
  const from = Number(next ?? 0);
  const count = String(PAGE);
  switch (type) {
    case "string": {
      const length = Number(await ask("STRLEN", key));
      return { text: said(await ask("GETRANGE", key, "0", String(LONG - 1))), length, rows: [] };
    }
    case "hash": {
      const [cursor, found] = list(await ask("HSCAN", key, next ?? "0", "COUNT", count));
      return { rows: pairs(list(found)), next: more(cursor) };
    }
    case "set": {
      const [cursor, found] = list(await ask("SSCAN", key, next ?? "0", "COUNT", count));
      return { rows: list(found).map((v) => ["", said(v)] as const), next: more(cursor) };
    }
    case "list": {
      const found = list(await ask("LRANGE", key, String(from), String(from + PAGE - 1)));
      return { rows: found.map((v, i) => [String(from + i), said(v)] as const), next: found.length === PAGE ? String(from + PAGE) : undefined };
    }
    case "zset": {
      const found = pairs(list(await ask("ZRANGE", key, String(from), String(from + PAGE - 1), "REV", "WITHSCORES")));
      return { rows: found.map(([member, score]) => [score, member] as const), next: found.length === PAGE ? String(from + PAGE) : undefined };
    }
    default: {
      const found = list(await ask("XREVRANGE", key, next ? "(" + next : "+", "-", "COUNT", count));
      const rows = found.map((e) => [said(list(e)[0]), pairs(list(list(e)[1])).map(([k, v]) => `${k}: ${v}`).join("\n")] as const);
      return { rows, next: rows.length === PAGE ? rows.at(-1)![0] : undefined };
    }
  }
}

/** What a key holds, once somebody asks. Kept here only, and written in the audit log as opened. */
export function Value({ of, changed }: { of: RedisKey; changed: () => void }) {
  const { db, can } = useRedis();
  const [part, set] = useState<Part>();
  const [busy, ask] = useState(false);
  const [failed, fail] = useState("");
  const [raw, asStored] = useState(false);
  const [typed, type] = useState<string>();
  if (!types.includes(of.type)) return <p className="rd-quiet">This page can&apos;t show this type. The console can.</p>;
  const does = async (what: () => Promise<void>) => {
    ask(true);
    fail("");
    try {
      await what();
    } catch (e) {
      fail(why(e));
    }
    ask(false);
  };
  const open = (next?: string) =>
    does(async () => {
      const [got, all] = await Promise.all([read(db.id, of, next), entries[of.type] && run(db.id, [entries[of.type][0], of.key]).then(Number)]);
      set((was) => ({ ...got, all, ...(next && was && { rows: [...was.rows, ...got.rows] }) }));
    });
  const wrong = failed && (
    <p className="rd-wrong" role="alert">
      {failed}
    </p>
  );
  if (!part)
    return (
      <div className="rd-covered">
        <Button disabled={busy} onClick={() => void open()}>
          {busy ? "Opening" : "Show value"}
        </Button>
        <p className="rd-quiet">It&apos;s noted who opened it.</p>
        {wrong}
      </div>
    );
  const { text, length = 0, rows, all = 0, next } = part;
  if (text === undefined)
    return (
      <div className="rd-value">
        <dl data-one={of.type === "set" || undefined}>
          {rows.map(([name, value], i) => (
            <div key={i}>
              {of.type !== "set" && <dt>{name}</dt>}
              <dd>{value}</dd>
            </div>
          ))}
        </dl>
        {wrong}
        <p className="rd-line rd-flush">
          {next && (
            <Button disabled={busy} onClick={() => void open(next)}>
              {busy ? "Opening" : "Show more"}
            </Button>
          )}
          {rows.length ? partOfAll(rows.length, next ? all : 0, entries[of.type][1]) : "Nothing in it."}
        </p>
      </div>
    );
  const cut = length > LONG;
  const nice = cut ? null : laidOut(text);
  // What isn't text came with characters in the place of its bytes, and saving would lose them.
  const plain = !cut && !text.includes("\uFFFD");
  if (typed !== undefined)
    return (
      <form
        className="rd-value"
        onSubmit={(e) => {
          e.preventDefault();
          void does(async () => {
            // Only over what's still there, and it goes when it would have.
            if ((await run(db.id, ["SET", of.key, typed, "XX", "KEEPTTL"])) === null) throw new Error("This key is gone.");
            set({ text: typed, length: new TextEncoder().encode(typed).length, rows: [] });
            type(undefined);
            changed();
          });
        }}
      >
        <textarea
          autoFocus
          rows={14}
          spellCheck={false}
          aria-label="Its value"
          value={typed}
          onChange={(e) => type(e.target.value)}
          onKeyDown={(e) => {
            if (e.key !== "Escape") return;
            e.preventDefault();
            e.stopPropagation();
            type(undefined);
          }}
        />
        {wrong}
        <p className="rd-line">
          <Button data-main type="submit" disabled={busy || typed === text}>
            {busy ? "Saving" : "Save"}
          </Button>
          <button type="button" className="rp-place" disabled={busy} onClick={() => type(undefined)}>
            Cancel
          </button>
        </p>
      </form>
    );
  return (
    <div className="rd-value">
      <pre>{nice && !raw ? nice : text}</pre>
      {cut && (
        <p className="rd-quiet">
          The first {bytes(LONG)} of {bytes(length)}.
        </p>
      )}
      {wrong}
      <p className="rd-line">
        {plain && <CopyButton plain secret={() => Promise.resolve(text)} label="Copy value" />}
        {nice && (
          <button className="rp-place" onClick={() => asStored(!raw)}>
            {raw ? "Lay it out" : "As it's stored"}
          </button>
        )}
        {plain && can.change && (
          <button className="rp-place" onClick={() => type(text)}>
            Change
          </button>
        )}
      </p>
    </div>
  );
}
