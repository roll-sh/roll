import { useEffect, useRef } from "react";
import { offer, type Offer } from "@/lib/opened";
import { useTitle } from "@/lib/use-title";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { manages } from "@/lib/workspace-members";
import { useWorkspace } from "@/lib/workspace-store";
import type { Address } from "../../resource/address";
import { SettingsPage, useKept, type Section } from "../../resource/settings";
import "../../resource/values.css";
import "../../resource/service/service.css";
import { About } from "./about";
import { Deleted } from "./deleted";
import { Environments, type Environs } from "./environments";
import { cutOff } from "./going";
import { useGone } from "./gone";
import { Logs } from "./logs";
import { Notifications } from "./notifications";
import { Offers, useOffers } from "./offers";
import { openSettings } from "./open";
import { Remove } from "./remove";
import { Signing } from "./signing";
import { costsMore, Spending } from "./spending";
import { Status } from "./status";
import type { Of } from "./parts";

/** What's on the page, whatever it's over. Apart from its frame, which is there before this is. */
export function Sections({ address, project, open, services, secrets, may: rights }: { address: Address; project: WorkspaceProject; open: boolean } & Partial<Environs>) {
  const { status, kinds, refused, inventory, coming } = useWorkspace();
  // Its deletion was cut off by a closed tab: that comes first, for as long as this is open.
  const cut = useRef<boolean>(undefined);
  if (status === "ready" && !coming) cut.current ??= !!cutOff(project, inventory);
  const kept = useKept();
  const may = manages(project.role);
  const apps = kinds.has("service");
  const has = project.resources.some((r) => r.kind === "service");
  const runs = apps && has;
  // An app can be offered to a project that has none.
  const offers = useOffers(project, apps && may);
  const offered: Section = { id: "offered", title: "Offered to this project", children: <Offers project={project} may={may} kept={kept} address={address} offers={offers} /> };
  const asks = offers.waiting.length + offers.taken.length > 0;
  const gone = useGone(project);
  const of: Of = { project, may, kept };
  const last: Section[] = project.role === undefined || project.role === "owner" ? [{ id: "delete", title: "Delete", last: !cut.current, children: <Remove key={String(!coming)} project={project} address={address} /> }] : [];
  const sections: Section[] = [
    ...(cut.current ? last : []),
    ...(asks ? [offered] : []),
    { id: "project", title: "Project", children: <About {...of} address={address} apps={apps} runs={runs} /> },
    ...(runs && services && rights ? [{ id: "environments", title: "Environments", children: <Environments project={project} kept={kept} services={services} secrets={secrets} may={rights} /> }] : []),
    // Whoever may not read the apps still says what of their mail they want.
    ...(runs || (has && refused?.has("service")) ? [{ id: "notifications", title: "Notifications", children: <Notifications {...of} services={services} /> }] : []),
    ...(runs || costsMore(project) ? [{ id: "spending", title: "Spending", children: <Spending {...of} address={address} services={services} runs={runs} /> }] : []),
    ...(runs ? [{ id: "logs", title: "Logs", children: <Logs {...of} address={address} services={services} rights={rights} /> }] : []),
    ...(runs ? [{ id: "status", title: "Status page", children: <Status {...of} address={address} services={services} rights={rights} /> }] : []),
    ...(runs ? [{ id: "signing", title: "Signed images", children: <Signing {...of} /> }] : []),
    // That there may be some isn't the first thing somebody has to read.
    ...(offers.failed && !asks ? [offered] : []),
    { id: "deleted", title: "Recently deleted", children: <Deleted {...of} address={address} gone={gone} /> },
    ...(cut.current ? [] : last),
  ];
  useTitle(open ? `Settings · ${project.name}` : null);
  useOffered(open, address, sections);
  return <SettingsPage sections={sections} kept={kept} />;
}

/** Its sections are in ⌘K while it's open, and the canvas's letters wait. */
function useOffered(open: boolean, address: Address, sections: readonly Section[]) {
  const listed = JSON.stringify(sections.map((s) => [s.id, s.title]));
  const latest = useRef(address);
  latest.current = address;
  useEffect(() => {
    if (!open) return;
    const all = JSON.parse(listed) as [string, string][];
    return offer("page", { name: "Settings", offers: all.map(([id, name]): Offer => ({ id, name, run: () => openSettings(latest.current, id) })) });
  }, [open, listed]);
}
