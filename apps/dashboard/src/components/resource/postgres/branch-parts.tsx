import { useId, useLayoutEffect, useRef, useState, type ComponentProps } from "react";
import { Copy, CornerDownLeft, Ellipsis, GitBranch, Moon, Power, RotateCcw, Table2, Trash2, X } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import { copySecret } from "@/lib/clipboard";
import { useOpenCard } from "../open";
import type { Branch } from "@/lib/roll-api";
import { dateAt, momentAt } from "../trace";
import { why } from "../why";
import { calledBranch, parentOf, uriOf, useDb, type Draft } from "./data";

/** What the Overview's lanes and the Branches place share. */

export const awake = (b: Branch) => !!b.endpoint && b.endpoint.state !== "suspended";

/** Where a branch stands among the others. `branch` is null for the one that's being named. */
export type Kin = { branch: Branch | null; /** Of what it came from down to itself: whether another one follows on that level. */ follows: readonly boolean[]; /** Others came from it. */ parent: boolean };
/**
 * Parents above their children, the latest fork first: a line down to a branch then only passes
 * rows that begin to its right, so it never runs through a name that follows its own fork.
 */
export function kin(branches: readonly Branch[], naming?: string): Kin[] {
  const ids = new Set(branches.map((b) => b.id));
  const under = (id: string | null, follows: readonly boolean[]): Kin[] => {
    const all: (Branch | null)[] = branches.filter((b) => (id ? b.parent_id === id : !b.parent_id || !ids.has(b.parent_id))).sort((a, z) => z.created_at - a.created_at);
    if (id && id === naming) all.unshift(null);
    return all.flatMap((branch, i) => {
      const mine = id ? [...follows, i < all.length - 1] : [];
      const own = branch ? under(branch.id, mine) : [];
      return [{ branch, follows: mine, parent: own.length > 0 }, ...own];
    });
  };
  return under(null, []);
}
export const family = (branches: readonly Branch[]) => kin(branches).map((k) => k.branch!);

/** "23:43" of today, else with its day. */
export const momentOf = (at: number) => momentAt(at).replace(dateAt(Date.now() / 1000) + ", ", "");
const madeFrom = ({ from, empty, at }: Draft) => (empty ? `${from.name}'s tables, no rows` : `From ${from.name}${at === undefined ? "" : " at " + momentOf(at)}`);

/** Naming a new branch, wherever that's done. */
export function useNaming() {
  const { draft, setDraft, setFresh, create } = useDb();
  const [value, setValue] = useState("");
  const [making, make] = useState(false);
  const [refused, refuse] = useState("");
  const field = useRef<HTMLInputElement>(null);
  useLayoutEffect(() => {
    if (!draft) return;
    setValue("");
    refuse("");
    setFresh("");
    field.current?.focus({ preventScroll: true });
  }, [draft, setFresh]);
  return {
    draft,
    value,
    making,
    refused,
    field,
    close: () => setDraft(null),
    type: (typed: string) => {
      refuse("");
      setValue(typed.replace(/[^A-Za-z0-9_/.-]+/g, "-").slice(0, 64));
    },
    done: async () => {
      const name = value.trim().replace(/^[-/]+|[-/]+$/g, "");
      if (!name || !draft || making) return;
      make(true);
      const not = await create(name, draft);
      make(false);
      if (!not) return setDraft(null);
      refuse(not);
      requestAnimationFrame(() => field.current?.focus());
    },
  };
}
/** Its row. Enter makes it and Escape doesn't. */
export function Naming({ of: { draft, value, making, refused, field, close, type, done }, inside, ...form }: { of: ReturnType<typeof useNaming>; /** Class of what stands in the row. */ inside?: string } & Omit<ComponentProps<"form">, "children">) {
  const says = useId();
  if (!draft) return null;
  return (
    <form
      {...form}
      onSubmit={(e) => {
        e.preventDefault();
        void done();
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.stopPropagation();
        e.preventDefault();
        if (!making) close();
      }}
      onBlur={(e) => {
        if (!value && !making && !e.currentTarget.contains(e.relatedTarget)) close();
      }}
    >
      <div className={inside}>
        <input ref={field} aria-label="The branch's name" aria-invalid={!!refused} aria-describedby={says} autoComplete="off" spellCheck={false} placeholder="branch-name" readOnly={making} value={value} onChange={(e) => type(e.target.value)} />
        <button className="pg-small" type="submit" disabled={!value || making} aria-label="Make the branch">
          <CornerDownLeft />
        </button>
        <button className="pg-small" type="button" disabled={making} aria-label="Don't make it" onClick={close}>
          <X />
        </button>
        <span id={says} role="status" data-bad={refused ? "" : undefined}>
          {refused || (making ? "Making it" : madeFrom(draft))}
        </span>
      </div>
    </form>
  );
}

/** Everything that can be done with a branch, behind its "…". */
export function LaneMenu({ branch: b }: { branch: Branch }) {
  const { card, can } = useOpenCard();
  const page = useDb();
  const parent = parentOf(page.db, b);
  const [copied, say] = useState("");
  // All it has is for somebody who may do it.
  if (!can.contents && !can.change) return null;
  return (
    <Menu onOpenChange={() => say("")}>
      <MenuTrigger className="pg-small pg-more" aria-label={"Actions for " + calledBranch(b, page.db.branches)}>
        <Ellipsis />
      </MenuTrigger>
      <MenuPopup align="start" className="w-60">
        {can.contents && (
          <MenuItem closeOnClick={false} onClick={() => void copySecret(uriOf(card.ref, b.id)).then(() => say("Copied"), (e) => say(why(e)))}>
            <Copy />
            {copied || "Copy connection string"}
          </MenuItem>
        )}
        {can.change && (
          <>
            <MenuItem onClick={() => page.setDraft({ from: b })}>
              <GitBranch />
              New branch from here
            </MenuItem>
            <MenuItem onClick={() => page.setDraft({ from: b, empty: true })}>
              <Table2 />
              New branch without its rows
            </MenuItem>
            {b.endpoint &&
              (awake(b) ? (
                <MenuItem onClick={() => void page.sleep(b)}>
                  <Moon />
                  Put to sleep
                </MenuItem>
              ) : (
                <MenuItem onClick={() => void page.wake(b)}>
                  <Power />
                  Wake
                </MenuItem>
              ))}
            {parent && (
              <MenuItem onClick={() => void page.reset(b)}>
                <RotateCcw />
                Reset to {parent.name}
              </MenuItem>
            )}
            {b.parent_id && (
              <MenuItem variant="destructive" onClick={() => void page.remove(b)}>
                <Trash2 />
                Delete
              </MenuItem>
            )}
          </>
        )}
      </MenuPopup>
    </Menu>
  );
}
