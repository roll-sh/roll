import { useState } from "react";
import { Eye, EyeOff, KeyRound, X } from "lucide-react";
import type { LoginAccess, ServerlessDb } from "@/lib/serverless-api";
import { sameEyes } from "@/lib/known";
import { CopyButton } from "../copy";
import { useCovered } from "../covered";
import { madeUnseen, useShownOnce, useStill } from "../here";
import { Pick } from "../settings";
import { why } from "../why";
import { usePage } from "./data";
import type { NewLogin } from "./product";

export const ACCESS = [
  ["full", "Reads and writes"],
  ["read_only", "Only reads"],
] as const satisfies readonly (readonly [LoginAccess, string])[];

type Made = { of: string; login: NewLogin };
/** One that was just made, for as long as its part is open. Made for a database they no longer look at, it isn't shown under this one's name. */
export function useMade(db: Pick<ServerlessDb, "id">) {
  const { product } = usePage();
  const { one } = product.logins;
  const [made, show] = useShownOnce<Made>(`the new ${one}`);
  const still = useStill(db.id);
  const keep = (login: NewLogin) => {
    const late = { name: `The ${one} ${login.name}`, end: () => product.logins.remove(db.id, login) };
    if (still(db.id)) show({ of: db.id, login }, late);
    else madeUnseen(late);
  };
  return [made?.of === db.id ? made.login : undefined, keep, () => show(undefined)] as const;
}

/** Makes one: what it's called and what it may do. What signs in with it is in this answer only. */
export function Making({ db, made, first = "app" }: { db: Pick<ServerlessDb, "id">; made: (login: NewLogin) => void; /** A name to begin with. */ first?: string }) {
  const { one, make, wrong } = usePage().product.logins;
  const [name, call] = useState(first);
  const [access, may] = useState<LoginAccess>("full");
  const [busy, work] = useState(false);
  const [failed, fail] = useState("");
  const no = name.trim() ? wrong(name.trim()) : undefined;
  return (
    <form
      className="sv-make"
      onSubmit={async (e) => {
        e.preventDefault();
        if (busy || !name.trim() || no) return;
        work(true);
        fail("");
        const same = sameEyes();
        try {
          const login = await make(db.id, name.trim(), access);
          if (same()) made(login);
        } catch (e) {
          fail(why(e));
        }
        work(false);
      }}
    >
      <label>
        <span>{`A ${one} for`}</span>
        <input value={name} aria-label="What it's for" maxLength={63} spellCheck={false} autoCapitalize="off" autoComplete="off" onChange={(e) => call(e.target.value)} />
      </label>
      <Pick label="What it may do" value={access} options={ACCESS} onChange={may} />
      <button className="rp-button" data-main="" disabled={busy || !name.trim() || !!no}>
        <KeyRound />
        {busy ? "Making it" : `Make a ${one}`}
      </button>
      {(no || failed) && <p role="alert">{no ?? failed}</p>}
    </form>
  );
}

const HIDDEN = "••••••••";
/** What signs in, covered until somebody wants to see it, and gone when it's closed. `written`: how it's copied. */
export function Once({ secret, written, close }: { secret: string; written: (secret: string) => string; close?: () => void }) {
  const [open, show] = useState(false);
  const [failed, fail] = useState("");
  useCovered(open, () => show(false));
  return (
    <>
      <pre tabIndex={0}>{written(open ? secret : HIDDEN)}</pre>
      <div>
        <p role={failed ? "alert" : undefined}>{failed || "Copy it now, roll can't show it again."}</p>
        <button type="button" className="rp-place" onClick={() => show(!open)}>
          {open ? <EyeOff /> : <Eye />}
          {open ? "Hide" : "Show"}
        </button>
        <CopyButton of={secret} secret={async () => written(secret)} refused={fail} />
        {close && (
          <button type="button" className="rp-place" aria-label="Done" title="Done" onClick={close}>
            <X />
          </button>
        )}
      </div>
    </>
  );
}
