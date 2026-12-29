import { useState } from "react";
import { validOwnerName } from "@/lib/code-api";
import { addOrg } from "@/lib/org-scope";
import { orgsApi, type Org } from "@/lib/orgs-api";
import { useSiteHost } from "@/lib/site";
import { NameHint, useOwnerName } from "../code/names";
import { Portrait } from "../repo/avatar";
import { ErrorNote } from "../ui";

const field = "h-10 w-full rounded-lg border border-line-2 bg-canvas px-3 text-[14px] outline-none transition-colors placeholder:text-subtle focus:border-accent/60 max-sm:h-11 max-sm:text-[16px]";
/** "Acme, Inc." is at acme-inc. */
const addressOf = (name: string) =>
  name
    .normalize("NFKD")
    .replace(/\p{M}/gu, "")
    .toLowerCase()
    .replace(/['’]/g, "")
    .replace(/[^a-z0-9]+/g, "-")
    .slice(0, 39)
    .replace(/^-+|-+$/g, "");

/**
 * Making an organisation asks for its name and nothing else. Its address comes from the name, in the
 * one namespace of handles and owners, checked as it's typed; it's theirs to change, and asked for
 * where the name's own is taken. Whoever makes it is its owner.
 */
export function NewOrg({ onMade }: { onMade: (org: Org) => void }) {
  const site = useSiteHost();
  const [name, setName] = useState("");
  /** Typed by hand; null: the name's. */
  const [own, setOwn] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const address = own ?? addressOf(name);
  const status = useOwnerName(address);
  // The name has no letters of an address (日本), or its own is somebody's.
  const asks = own !== null || status.state === "taken" || status.state === "reserved" || (!!name.trim() && !address);
  const ready = !!name.trim() && validOwnerName(address) && status.state === "available" && !busy;

  const submit = async () => {
    if (!ready) return;
    setBusy(true);
    setError(null);
    try {
      const org = await orgsApi.create(address, name.trim());
      addOrg(org);
      onMade(org);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };

  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        void submit();
      }}
    >
      <div className="flex items-center gap-3">
        <Portrait name={address || "org"} size={40} org />
        <input
          // eslint-disable-next-line jsx-a11y/no-autofocus -- the one thing asked
          autoFocus
          value={name}
          maxLength={100}
          onChange={(e) => setName(e.target.value)}
          placeholder="Your team or company's name"
          autoComplete="off"
          aria-label="Organisation name"
          className={field}
        />
      </div>
      {asks && (
        <label className="rise mt-3 flex items-center gap-3">
          <span className="w-10 shrink-0 text-right text-[12px] text-subtle">At</span>
          <span className="flex h-10 min-w-0 flex-1 items-center rounded-lg border border-line-2 bg-canvas pl-3 font-mono text-[13px] transition-colors focus-within:border-accent/60">
            <span className="shrink-0 text-subtle">{site}/</span>
            <input
              value={address}
              onChange={(e) => setOwn(e.target.value.toLowerCase().replace(/\s+/g, "-"))}
              spellCheck={false}
              autoComplete="off"
              aria-label="Address"
              className="h-full min-w-0 flex-1 bg-transparent pr-3 outline-none max-sm:text-[16px]"
            />
          </span>
        </label>
      )}
      <div className="mt-2 ml-[52px] flex min-h-4 flex-wrap items-center gap-x-2">
        {address ? <NameHint status={status} available={`${site}/${address} is free`} /> : <span className="text-[11px] text-subtle">You can change it later.</span>}
        {!asks && address && status.state === "available" && (
          <button type="button" onClick={() => setOwn(address)} className="text-[11px] text-subtle underline-offset-2 outline-none hover:text-fg hover:underline focus-visible:text-fg focus-visible:underline">
            Change
          </button>
        )}
      </div>
      <ErrorNote error={error} />
      <div className="mt-5 flex items-center justify-between gap-3">
        <p className="text-[12px] text-subtle">You&apos;ll be its owner.</p>
        <button type="submit" disabled={!ready} className="h-9 rounded-lg bg-fg px-4 text-[13px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40">
          {busy ? <span className="shimmer">Making it…</span> : "Make organisation"}
        </button>
      </div>
    </form>
  );
}
