import { Suspense, useEffect, useMemo, useState, useSyncExternalStore } from "react";
import { AgentsLayer } from "@/components/agents/ui/layer";
import { onDemand } from "@/components/on-demand";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { Here, type Address } from "../../resource/address";
import type { Environs } from "./environments";
import { SettingsFrame } from "./frame";
import { asksSettings } from "./open";

/** Most of the page, loaded once the canvas is up. */
export const Sections = onDemand(() => import(".").then((m) => m.Sections));

/** `?place=settings`: the project's settings, over its canvas or whichever page of it is open. */
export function SettingsOver({ address, project, ...environs }: { address: Address; project: WorkspaceProject } & Partial<Environs>) {
  const now = useSyncExternalStore(address.subscribe, address.get, address.get);
  const open = asksSettings(now);
  // Kept while it fades out.
  const [search, keep] = useState(open ? now : "");
  if (open && search !== now) keep(now);
  useEffect(() => {
    if (open) return;
    const id = setTimeout(() => keep(""), 140);
    return () => clearTimeout(id);
  }, [open]);
  const here = useMemo(() => ({ address, search }), [address, search]);
  if (!search) return null;
  return (
    <SettingsFrame address={address} project={project} leaving={!open}>
      <Here value={here}>
        <AgentsLayer>
          <Suspense fallback={null}>
            <Sections address={address} project={project} open={open} {...environs} />
          </Suspense>
        </AgentsLayer>
      </Here>
    </SettingsFrame>
  );
}
