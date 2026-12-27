import { useRouter } from "@tanstack/react-router";
import { Suspense, useCallback, useEffect, useMemo, useState } from "react";
import { AppShell } from "@/components/app-shell";
import { Link } from "@/components/link";
import { LoadFailed, SkeletonCrumb } from "@/components/loading";
import { useMarkBusy } from "@/components/mark-state";
import type { Service } from "@/lib/apps-api";
import { servicesApi } from "@/lib/apps-services";
import { useKnown } from "@/lib/known";
import { useTitle } from "@/lib/use-title";
import { isViewerAdmin, useViewer } from "@/lib/viewer";
import { RESOURCE_KINDS, type WorkspaceProject } from "@/lib/workspace-api";
import { KIND_LABEL, type ResourceView } from "@/lib/workspace-resources";
import { keepUp, knowEarly, loadWorkspace, useWorkspace } from "@/lib/workspace-store";
import { onDemand } from "../on-demand";
import { Address, askedOf, cardHref, openHref } from "./address";
import { cardOfAddress, Coming } from "./coming";
import { opensPage, type PageCard } from "./page";
import { CardSidebar } from "./side";
import { whereIs } from "./where";

const ResourcePages = onDemand(() => import("./pages").then((m) => m.ResourcePages));
const AddToProject = onDemand(() => import("./add-to-project").then((m) => m.AddToProject));
const none: WorkspaceProject[] = [];
const nothing: ReadonlyMap<string, PageCard> = new Map();
const NOWHERE = "Not in a project";

/** `/dashboard/open/<kind>/<ref>`: opens it wherever it is now, on its project's canvas or by itself. */
export function OpenPage({ kind, of }: { kind: string; of: string }) {
  const router = useRouter();
  const card = `${kind}:${of}`;
  const address = useMemo(() => new Address(router, card), [router, card]);
  const ws = useWorkspace();
  const is = RESOURCE_KINDS.find((k) => k === kind && of);
  const loads = !!is && ws.status === "loading";
  const waits = loads || (!!is && !!ws.coming?.has(is));
  // Beside all the rest, so what's on a canvas doesn't wait for every product's list.
  const soon = useKnown<WorkspaceProject[]>(loads ? "/v1/workspace/projects" : null).value;
  const projects = ws.status === "loading" ? (soon ?? none) : ws.projects;
  const at = useMemo(() => (is ? whereIs(card, projects, ws.inventory) : undefined), [is, card, projects, ws.inventory]);

  // Its tools and its connections know a queue host by its name.
  const host = kind === "queue" && !at ? [...ws.inventory.values()].find((v) => v.kind === "queue" && (v.name === of || (of === "/" && v.name.startsWith("/ "))))?.ref : undefined;

  const to = useMemo(() => {
    const { card: _, ...asked } = askedOf(address.get());
    if (host) return openHref(`queue:${host}`, asked);
    if (!at) return;
    const here = at.branch ? { ...asked, branch: at.branch } : asked;
    if (at.project) return cardHref(at.project, at.card, here);
    if (at.card !== card) return openHref(at.card, here);
    return opensPage(at.view!.kind) ? undefined : at.view!.href;
  }, [at, host, address, card]);
  const early = loads ? projects.find((p) => p.id === at?.project) : undefined;
  useEffect(() => {
    if (early) knowEarly(early);
    // In place of this address, so Back doesn't come here again. What a link looks for stands behind its #, which no server is told.
    if (to) void router.navigate({ href: to + window.location.hash, replace: true });
  }, [to, early, router]);

  const unread = is && (ws.status === "error" || ws.unread?.has(is)) ? KIND_LABEL[is] : undefined;
  // Made a moment ago, or in a storage account just switched to: everything is read once more before it's said to be gone.
  const [looked, setLooked] = useState("");
  const looks = !!is && ws.status === "ready" && !at && !host && !unread && !ws.refused?.has(is) && looked !== card;
  useEffect(() => {
    if (looks) void keepUp().finally(() => setLooked(card));
  }, [looks, card]);

  const coming = waits || looks || !!to;
  useMarkBusy(coming);
  const shows = coming && !!cardOfAddress(card, "");
  useEffect(() => {
    if (shows) ResourcePages.warm();
  }, [shows]);
  const view = coming ? undefined : at?.view;
  useTitle(coming || view ? null : (unread ?? "Not found"));
  return (
    <AppShell bleed sidebar={<CardSidebar address={address} id="" cards={coming || view ? undefined : nothing} />} crumb={coming ? <SkeletonCrumb /> : view ? NOWHERE : (unread ?? "Not found")}>
      {coming ? (
        shows && <Coming address={address} id="" />
      ) : view ? (
        <Alone key={card} address={address} view={view} />
      ) : (
        <div className="rise mx-auto w-full max-w-[420px] px-4 py-20 text-center">
          {unread ? (
            <LoadFailed what={unread} error={ws.error ?? "roll couldn't read it just now."} onRetry={() => void loadWorkspace()} />
          ) : (
            <>
              <h1 className="text-[18px] font-semibold tracking-[-0.045em]">Not found</h1>
              <p className="mt-1.5 text-[13px] text-muted">It isn&apos;t here any more, or you can&apos;t see it.</p>
              <Link href="/dashboard" className="mt-5 inline-flex h-8 items-center rounded-lg border border-line-2 bg-raised px-3 text-[12.5px] font-medium inset-shadow-highlight transition-colors hover:border-line-3">
                Home
              </Link>
            </>
          )}
        </div>
      )}
    </AppShell>
  );
}

/** Its page with no canvas behind it. */
function Alone({ address, view }: { address: Address; view: ResourceView }) {
  const { off } = useWorkspace();
  const admin = isViewerAdmin(useViewer());
  // An app of some project can use it all the same.
  const services = useKnown<Service[]>(off?.has("service") ? null : "/v1/apps/services", { every: 60_000, read: () => servicesApi.services() }).value;
  // An app always has one. Where this person doesn't see that project, its page still asks by it.
  const id = view.project ?? "";
  const project = useMemo((): WorkspaceProject => ({ id, name: NOWHERE, description: "", icon: null, created_at: 0, resources: [], role: admin ? undefined : "viewer" }), [id, admin]);
  const key = address.only!;
  const cards = useMemo(() => new Map<string, PageCard>([[key, { ...view, key }]]), [key, view]);
  const [adding, setAdding] = useState(false);
  const add = useCallback(() => setAdding(true), []);
  return (
    <>
      <Suspense fallback={<Coming address={address} id="" project={project} />}>
        <ResourcePages address={address} project={project} cards={cards} services={services} add={id ? undefined : add} />
      </Suspense>
      {!id && (
        <Suspense fallback={null}>
          <AddToProject view={view} open={adding} close={() => setAdding(false)} />
        </Suspense>
      )}
    </>
  );
}
