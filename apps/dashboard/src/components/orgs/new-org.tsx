import { useEffect, useState } from "react";
import { validOwnerName } from "@/lib/code-api";
import { addOrg, useOrgs } from "@/lib/org-scope";
import { managesOrg, orgsApi, type Org } from "@/lib/orgs-api";
import { useSiteHost } from "@/lib/site";
import { AnimatedHeight } from "../agents/animated-height";
import { Select } from "../agents/ui/select";
import { NameHint, useOwnerName } from "../code/names";
import { Portrait } from "../repo/avatar";
import { ErrorNote } from "../ui";
import { AffiliateTermsForm, NEW_ORG } from "./affiliate-terms";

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

/** An org of theirs a new one can be affiliated with, and how many more its plan takes. */
type Parent = { org: Org; left: number };
const LOOKED_AT = 12;

/** The orgs they manage that can have others affiliated: not one that's affiliated with another itself. */
function useParents(): Parent[] {
  const { orgs } = useOrgs();
  const [found, setFound] = useState<Parent[]>([]);
  const managed = orgs.filter((o) => managesOrg(o.role)).slice(0, LOOKED_AT);
  const key = managed.map((o) => o.id).join();
  useEffect(() => {
    let live = true;
    void Promise.all(
      managed.map((org) =>
        orgsApi.affiliated(org.id).then(
          (a): Parent[] => (a.parent ? [] : [{ org, left: a.most === undefined ? Infinity : a.most - a.orgs.length }]),
          (): Parent[] => [],
        ),
      ),
    ).then((all) => live && setFound(all.flat()));
    return () => {
      live = false;
    };
    // The orgs by their ids: the list itself is new on every read.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);
  return found;
}

/**
 * Making an organisation asks for its name and nothing else. Its address comes from the name, in the
 * one namespace of handles and owners, checked as it's typed; it's theirs to change, and asked for
 * where the name's own is taken. Whoever makes it is its owner. Somebody who manages another may
 * affiliate it with that one (docs/orgs.md, "Affiliated organisations"); `under`: it's that one's.
 */
export function NewOrg({ onMade, under }: { onMade: (org: Org) => void; under?: Org }) {
  const site = useSiteHost();
  const parents = useParents();
  const [belongs, setBelongs] = useState(under?.id ?? "");
  const [terms, setTerms] = useState(NEW_ORG);
  const parent = under ?? parents.find((p) => p.org.id === belongs)?.org;
  const parentName = parent ? parent.display_name || parent.name : "";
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
      const org = parent ? await orgsApi.createAffiliated(parent.id, address, name.trim(), terms) : await orgsApi.create(address, name.trim());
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
          placeholder={parent ? "Its name" : "Your team or company's name"}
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
      {!under && parents.length > 0 && (
        // Not a <label>: a press on its text would open the list and close it again.
        <div className="rise mt-4 flex items-center justify-between gap-4 border-t border-line pt-3">
          <span className="text-[13px]">Affiliated with</span>
          <Select
            label="Affiliated with"
            value={belongs}
            onChange={setBelongs}
            options={[
              { value: "", label: "Nobody" },
              ...parents.map(({ org: o, left }) => ({ value: o.id, label: o.display_name || o.name, icon: <Portrait name={o.name} size={16} org />, disabled: left <= 0, hint: left <= 0 ? "its plan has no room" : undefined })),
            ]}
            className="h-8 w-52 max-w-full"
          />
        </div>
      )}
      <AnimatedHeight>
        {parent && (
          <div className={under ? "mt-4 border-t border-line pt-1" : "mt-1"}>
            <AffiliateTermsForm parent={parentName} child={name.trim() || "the new one"} value={terms} onChange={(t) => setTerms({ ...terms, ...t })} />
          </div>
        )}
      </AnimatedHeight>
      <ErrorNote error={error} />
      <div className="mt-5 flex items-center justify-between gap-3">
        <p className="text-[12px] text-subtle">{parent && terms.access !== "none" ? `${parentName}'s owners will be its owners.` : "You'll be its owner."}</p>
        <button type="submit" disabled={!ready} className="h-9 shrink-0 rounded-lg bg-fg px-4 text-[13px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40">
          {busy ? <span className="shimmer">Making it…</span> : "Make organisation"}
        </button>
      </div>
    </form>
  );
}
