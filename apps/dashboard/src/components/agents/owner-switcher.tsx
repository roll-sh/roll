/**
 * Whose agents and settings show, and another's in their place: the shared picker over the person's own and the
 * organisations they run, or every owner on the server for an admin. In an organisation's space a pick is in the
 * address (`?owner=`), so the space's own stays what it opens on; an admin's elsewhere shows that owner everywhere
 * at once (`chooseOwner`: the agents, the header's crumb, the sidebar). With nobody else to show it only says whose.
 */

import { useEffect, useState } from "react";
import { useSession } from "@/lib/accounts-session";
import { showOwner } from "@/lib/agents-surface";
import { scopedOrg, useOrgs } from "@/lib/org-scope";
import { managesOrg } from "@/lib/orgs-api";
import { codeApi, type Owner } from "@/lib/code-api";
import { Portrait } from "../repo/avatar";
import { Picker, type PickerOption } from "./ui/picker";
import { chooseOwner } from "./use-connection";

/** Where the agents' header is too narrow for everything, their picture alone: a square like the icon buttons beside it. */
const FACE = {
  only: "@max-[1010px]/agents-header:grid @max-[1010px]/agents-header:size-7 @max-[1010px]/agents-header:min-h-0 @max-[1010px]/agents-header:place-items-center @max-[1010px]/agents-header:border-transparent @max-[1010px]/agents-header:bg-transparent @max-[1010px]/agents-header:p-0 @max-[1010px]/agents-header:shadow-none @max-[1010px]/agents-header:inset-shadow-none @max-[1010px]/agents-header:[&>:not(:first-child)]:hidden",
  hidden: "@min-[1010px]/agents-header:hidden",
};

export function OwnerSwitcher({ owner, admin = true, className }: { owner: string; admin?: boolean; className?: string }) {
  const [all, setOwners] = useState<readonly Pick<Owner, "name" | "kind">[] | null>(null);
  const orgs = useOrgs();
  const session = useSession();
  const me = session.status === "signed_in" ? session.user.handle : null;
  const mine = [...(me ? [{ name: me, kind: "person" as const }] : []), ...orgs.orgs.filter((o) => managesOrg(o.role)).map((o) => ({ name: o.name, kind: "org" as const }))];
  const owners = admin ? all : mine;
  useEffect(() => {
    if (!admin) return;
    let live = true;
    codeApi.owners().then(
      (list) => live && setOwners(list),
      () => live && setOwners([]),
    );
    return () => {
      live = false;
    };
  }, [admin]);
  const pick = (to: string) => {
    if (!admin || scopedOrg(orgs)) return showOwner(to);
    chooseOwner(to);
    if (new URLSearchParams(window.location.search).has("owner")) showOwner(null);
  };
  // Until the list is in, the shown owner alone (so the trigger names it).
  const options: PickerOption[] = owners
    ? owners.map((o) => ({ id: o.name, label: o.name, icon: o.kind === "org" ? "group" : "user" }))
    : [{ id: owner, label: owner, icon: "user" }];
  if (!admin && !mine.some((o) => o.name !== owner))
    return orgs.orgs.length ? (
      <span title={`${owner}'s agents`} className="flex h-7 shrink-0 items-center gap-1.5 px-1.5 text-[12.5px] text-muted">
        <Portrait name={owner} size={18} /> <span className="@max-[1010px]/agents-header:hidden">{owner}</span>
      </span>
    ) : null;
  return (
    <Picker
      label="Owner"
      searchPlaceholder="Find an owner…"
      options={options}
      recents="owners"
      value={owner}
      onChange={(v) => v && v !== owner && pick(v)}
      className={className}
      face={owner ? { ...FACE, picture: <Portrait name={owner} org={owners?.find((o) => o.name === owner)?.kind === "org"} size={20} /> } : undefined}
    />
  );
}
