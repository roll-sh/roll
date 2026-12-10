import { useNavigate } from "@tanstack/react-router";
import { Building2 } from "lucide-react";
import { useState } from "react";
import { orgsApi } from "@/lib/orgs-api";
import { addOrg } from "@/lib/org-scope";
import { NameHint, useOwnerName } from "../code/names";
import { Portrait } from "../repo/avatar";
import { ErrorNote } from "../ui";
import { useSiteHost } from "@/lib/site";

const field = "h-9 w-full rounded-lg border border-line-2 bg-canvas px-3 text-[13px] outline-none transition-colors placeholder:text-subtle focus:border-accent/60";

/**
 * "New organisation" (`/dashboard/orgs/new`): a name in the one namespace of handles and owners, checked
 * as it's typed against reserved names and every handle and owner, and a display name. Whoever
 * makes it is its owner; it becomes the app's context and its settings open next, to invite people.
 */
export function NewOrg() {
  const site = useSiteHost();
  const navigate = useNavigate();
  const [name, setName] = useState("");
  const [display, setDisplay] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const status = useOwnerName(name);
  const ready = status.state === "available" && !busy;

  const submit = async () => {
    if (!ready) return;
    setBusy(true);
    setError(null);
    try {
      const org = await orgsApi.create(name, display.trim() || undefined);
      addOrg(org, true);
      navigate({ href: `/${org.name}?tab=settings` });
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };

  return (
    <div className="mx-auto w-full max-w-lg">
      <div className="flex items-center gap-3">
        <span className="grid size-10 place-items-center rounded-xl border border-line-2 bg-raised inset-shadow-highlight">
          <Building2 className="size-4 text-muted" strokeWidth={1.5} />
        </span>
        <div>
          <h1 className="text-2xl font-semibold tracking-[-0.04em]">New organisation</h1>
          <p className="text-[13px] text-muted">Repositories and projects your team shares, with roles for its people.</p>
        </div>
      </div>
      <form
        className="mt-6 space-y-4 rounded-xl border border-line-2 bg-sheet p-5 inset-shadow-highlight"
        onSubmit={(e) => {
          e.preventDefault();
          void submit();
        }}
      >
        <label className="block">
          <span className="mb-1.5 block text-[11.5px] font-medium text-subtle">Name</span>
          <span className="flex items-center gap-2">
            <Portrait name={name || "org"} size={36} org />
            <input
              autoFocus
              value={name}
              onChange={(e) => setName(e.target.value.toLowerCase().replace(/\s+/g, "-"))}
              placeholder="acme"
              spellCheck={false}
              autoComplete="off"
              aria-label="Organisation name"
              className={`${field} font-mono`}
            />
          </span>
          <span className="mt-1 block">
            {name ? <NameHint status={status} available={`${site}/${name} is free`} /> : <span className="block h-4 text-[11px] text-subtle">Its page and repositories live at {site}/name.</span>}
          </span>
        </label>
        <label className="block">
          <span className="mb-1.5 block text-[11.5px] font-medium text-subtle">Display name</span>
          <input value={display} maxLength={100} onChange={(e) => setDisplay(e.target.value)} placeholder={name || "Acme, Inc."} aria-label="Display name" className={field} />
        </label>
        <ErrorNote error={error} />
        <div className="flex items-center justify-between gap-3 border-t border-line pt-4">
          <p className="text-[11.5px] text-subtle">You&apos;ll be its owner. Invite people next.</p>
          <button type="submit" disabled={!ready} className="h-8 rounded-lg bg-fg px-3.5 text-[12.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40">
            {busy ? <span className="shimmer">Creating…</span> : "Create organisation"}
          </button>
        </div>
      </form>
    </div>
  );
}
