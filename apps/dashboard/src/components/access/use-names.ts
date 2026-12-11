import { useEffect, useState } from "react";
import { loadInventory, resourcesByProduct } from "@/lib/workspace-resources";
import { useWorkspace } from "@/lib/workspace-store";

/** Names for the ids rules and approvals hold: projects', and each product's resources'. An unknown id stays as it is. */
/** One read of every product's resources for everything on the page that names them (each
 *  approval card asked for its own), again after a minute. */
let shared: { at: number; names: Promise<Record<string, { id: string; name: string }[]>> } | null = null;
function names() {
  if (!shared || Date.now() - shared.at > 60_000) shared = { at: Date.now(), names: loadInventory().then(resourcesByProduct) };
  return shared.names;
}

export function useResourceNames() {
  const ws = useWorkspace();
  const [inventory, setInventory] = useState<Record<string, { id: string; name: string }[]>>({});
  useEffect(() => {
    let live = true;
    names().then(
      (n) => live && setInventory(n),
      () => {
        shared = null;
      },
    );
    return () => {
      live = false;
    };
  }, []);
  const projectName = (p: string) => ws.projects.find((x) => x.id === p)?.name ?? p;
  const resourceName = (product: string, r: string) => inventory[product]?.find((x) => x.id === r)?.name ?? (product === "workspace" ? projectName(r) : r);
  return { projectName, resourceName };
}
