/**
 * Every machine picker's options, grouped by role (docs/code/agents.md, "Roles"): Management,
 * Development, Gateway, Checks & previews, Temporary, custom roles by name, then "Other". Each row
 * has the machine's colour as a dot.
 */

import type { ReactNode } from "react";
import type { Machine } from "@/lib/agents-api";
import { groupByRole } from "@/lib/machine-roles";
import { machineTint } from "@/lib/agents-identity";
import { tint } from "./identity";
import type { SelectOption } from "./ui/select";

type Pickable = Pick<Machine, "id" | "name" | "appearance">;

/** A machine's colour as a dot (its pickers' rows): never text, a button or a state. */
export function MachineDot({ machine, className = "size-2" }: { machine: Pick<Machine, "id" | "appearance">; className?: string }) {
  return <span aria-hidden data-machine-dot className={`inline-block shrink-0 rounded-full bg-(--tint) ${className}`} style={tint(machineTint(machine))} />;
}

/** Options for `Select`, in role groups (no headings when no machine has a role). */
export function machineOptions<M extends Pickable>(machines: readonly M[], extra: (m: M) => { hint?: ReactNode; disabled?: boolean } = () => ({})): SelectOption[] {
  return groupByRole(machines).flatMap((g) =>
    g.machines.map((m) => ({ value: m.id, label: m.name, icon: <MachineDot machine={m} />, group: g.label || undefined, ...extra(m) })),
  );
}
