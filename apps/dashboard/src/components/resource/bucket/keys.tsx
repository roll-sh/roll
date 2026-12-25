import { useCallback, useId, useMemo, useRef, useState, type ReactNode } from "react";
import { sameEyes, setKnown, useKnown } from "@/lib/known";
import type { BucketKeys, Permission } from "@/lib/storage-api";
import { madeUnseen, useHere as useLeft } from "../here";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { Choice } from "../settings";
import { Button } from "../states";
import { backTo } from "./back-to";
import { pathOf, useHere, why } from "./data";
import { DeskHere, useDesk, type Desk } from "./desk";
import { endKey, keysOf, makeKey } from "./older";

/** `null` asks nothing: the bucket's own answer says where its keys are asked for (`isOlder`), so it comes first. */
export const useKeys = (bucket: string | null) => useKnown<BucketKeys>(bucket && `${pathOf(bucket)}/keys`, { every: 30_000, read: () => keysOf(bucket!) });
export const mayOf = (k: { permission: Permission | null }) => (k.permission === "read" ? "Read" : k.permission === "admin" ? "Everything" : "Read and write");

/** Those that aren't this bucket's alone, by whether they open some buckets or every one. */
export function shared(of: "key" | "role", others: number, every = 0) {
  const some = others - every;
  return [
    some > 0 && `${some === 1 ? `A ${of}` : `${some} ${of}s`} for several buckets ${some === 1 ? "opens" : "open"} it too`,
    every > 0 && `${every === 1 ? `A ${of} opens` : `${every} ${of}s open`} every bucket. Whoever runs this roll holds ${every === 1 ? "it" : "them"}`,
  ].filter((s) => s !== false);
}

export function KeyDesk({ bucket, known, children }: { bucket: string; /** The bucket has answered. */ known: boolean; children: ReactNode }) {
  const [open, set] = useState(false);
  const [made, keep] = useState<Desk["made"]>({});
  const forget = useCallback(() => keep((all) => (Object.keys(all).length ? {} : all)), []);
  const stays = useLeft(forget);
  const watching = useRef(0);
  const watch = useCallback(() => (watching.current++, () => void (--watching.current || forget())), [forget]);
  const [picked, pick] = useState("");
  const [branching, setBranching] = useState(false);
  const { again } = useKeys(known ? bucket : null);
  const desk = useMemo<Desk>(
    () => ({
      open,
      set,
      made,
      watch,
      picked,
      pick,
      branching,
      setBranching,
      make: async (name, write, here) => {
        const same = sameEyes();
        const key = await makeKey(bucket, name, write ? "write" : "read");
        // Somebody else is there by now: it's none of theirs.
        if (!same()) return;
        const shows = (here ?? stays)();
        if (shows) keep((all) => ({ ...all, [key.id]: key }));
        else madeUnseen({ name: `The key ${name}`, unseen: "its secret", end: () => endKey(bucket, key.id).then(again) });
        pick(key.id);
        // In the list at once, without its secret, also when the list can't be read just now.
        const { secret_access_key: _, ...listed } = key;
        setKnown<BucketKeys>(`${pathOf(bucket)}/keys`, (was) => ({ ...was, keys: [listed, ...was.keys] }));
        void again();
        if (!here && shows) set(true);
      },
    }),
    [open, made, watch, stays, picked, branching, bucket, again],
  );
  return <DeskHere value={desk}>{children}</DeskHere>;
}

type Right = "read" | "write" | "admin";
/** Names one and says what it may do; Enter makes it. `children` is what else it takes, and `ready` whether that's there. */
export function KeyForm<R extends Right>({ rights, right: at, make, close, first, ready = true, says, children }: { /** Left out when there's no choice. */ rights?: readonly (readonly [R, string])[]; right: R; /** Throws what's wrong. */ make: (name: string, right: R) => Promise<unknown>; close?: () => void; first?: boolean; ready?: boolean; says: (right: R) => ReactNode; children?: ReactNode }) {
  const [name, type] = useState("");
  const [right, allow] = useState(at);
  const [state, say] = useState<{ busy?: boolean; wrong?: string }>({});
  const reason = useId();
  return (
    <form
      className="bk-new"
      onSubmit={async (e) => {
        e.preventDefault();
        const at = e.currentTarget;
        if (!name.trim() || !ready || state.busy) return;
        say({ busy: true });
        try {
          await make(name.trim(), right);
          type("");
          say({});
          if (close) backTo(at, close);
        } catch (e) {
          say({ wrong: why(e) });
        }
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape" || !(close || name)) return;
        e.preventDefault();
        e.stopPropagation();
        if (close) backTo(e.currentTarget, close);
        else type("");
      }}
    >
      <input autoFocus={!first} value={name} maxLength={64} placeholder="Name it after what uses it" aria-label="The key's name" aria-invalid={!!state.wrong} aria-describedby={reason} autoComplete="off" spellCheck={false} onChange={(e) => (type(e.target.value), say({}))} />
      {children}
      {rights && <Choice label="What it may do" value={right} options={rights} onChange={allow} />}
      <Button type="submit" data-main disabled={!name.trim() || !ready || state.busy}>
        {state.busy ? "Making it" : "Make key"}
      </Button>
      {close && (
        <button type="button" className="rp-place" onClick={(e) => backTo(e.currentTarget, close)}>
          Cancel
        </button>
      )}
      {state.wrong ? (
        <p id={reason} role="alert" data-bad>
          {state.wrong}
        </p>
      ) : (
        <p id={reason}>{says(right)}</p>
      )}
    </form>
  );
}
/** One that opens this bucket and nothing else. */
export function NewKey({ close, first, here }: { close?: () => void; first?: boolean; /** It's made where its ways in show already: whether they still do. */ here?: () => boolean }) {
  const { bucket } = useHere();
  const { can } = useOpenCard();
  const { make } = useDesk();
  return (
    <KeyForm
      close={close}
      first={first}
      right={can.manage ? "write" : "read"}
      rights={
        can.manage
          ? [
              ["write", "Read and write"],
              ["read", "Read"],
            ]
          : undefined
      }
      make={(name, right) => make(name, right === "write", here)}
      says={() => (
        <>
          It opens {bucket.name} and nothing else.{" "}
          {!can.manage && (
            <>
              It can only read. One that writes is an admin&apos;s to make. <AskAdmins />
            </>
          )}
        </>
      )}
    />
  );
}
