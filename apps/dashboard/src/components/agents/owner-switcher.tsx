/**
 * An admin's owner switcher (roll code dashboard: an admin sees every owner's repos; here, whose
 * agents and settings show). The shared picker over the server's owners: searchable, keyboard
 * throughout, recent picks first. A pick shows that owner everywhere at once (`chooseOwner`: the
 * agents, the header's crumb, the sidebar). Owners and open servers see their own owner only.
 */

import { useEffect, useState } from "react";
import { codeApi, type Owner } from "@/lib/code-api";
import { Portrait } from "../repo/avatar";
import { Picker, type PickerOption } from "./ui/picker";
import { chooseOwner } from "./use-connection";

/** Where the agents' header is too narrow for everything, their picture alone: a square like the icon buttons beside it. */
const FACE = {
  only: "@max-[1010px]/agents-header:grid @max-[1010px]/agents-header:size-7 @max-[1010px]/agents-header:min-h-0 @max-[1010px]/agents-header:place-items-center @max-[1010px]/agents-header:border-transparent @max-[1010px]/agents-header:bg-transparent @max-[1010px]/agents-header:p-0 @max-[1010px]/agents-header:shadow-none @max-[1010px]/agents-header:inset-shadow-none @max-[1010px]/agents-header:[&>:not(:first-child)]:hidden",
  hidden: "@min-[1010px]/agents-header:hidden",
};

export function OwnerSwitcher({ owner, className }: { owner: string; className?: string }) {
  const [owners, setOwners] = useState<readonly Owner[] | null>(null);
  useEffect(() => {
    let live = true;
    codeApi.owners().then(
      (list) => live && setOwners(list),
      () => live && setOwners([]),
    );
    return () => {
      live = false;
    };
  }, []);
  // Until the list is in, the shown owner alone (so the trigger names it).
  const options: PickerOption[] = owners
    ? owners.map((o) => ({ id: o.name, label: o.name, hint: o.kind === "org" ? "organisation" : undefined, icon: o.kind === "org" ? "group" : "user" }))
    : [{ id: owner, label: owner, icon: "user" }];
  return (
    <Picker
      label="Owner"
      searchPlaceholder="Find an owner…"
      options={options}
      recents="owners"
      value={owner}
      onChange={(v) => v && v !== owner && chooseOwner(v)}
      className={className}
      face={owner ? { ...FACE, picture: <Portrait name={owner} org={owners?.find((o) => o.name === owner)?.kind === "org"} size={20} /> } : undefined}
    />
  );
}
