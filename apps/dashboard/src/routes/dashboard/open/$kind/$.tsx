import { createFileRoute } from "@tanstack/react-router";
import { OpenPage } from "@/components/resource/open-page";
import type { CardKind } from "@/components/resource/page";
import { cardAsks, openAsks } from "@/lib/first-asks";
import { pageHead } from "@/lib/head";
import { prefetchVia } from "@/lib/prefetch";
import { prefetchOnce } from "@/lib/roll-api";

/** One address for anything there is: `/dashboard/open/postgres/prj_…`, `/dashboard/open/repo/acme/shop`. */
export const Route = createFileRoute("/dashboard/open/$kind/$")({
  head: () => pageHead({ title: "Project" }),
  loader: ({ params: { kind, _splat = "" } }) => {
    if (import.meta.env.SSR) return prefetchOnce(...openAsks, ...cardAsks(kind, _splat));
    if (cardAsks(kind, _splat).length) return prefetchVia(() => import("@/components/resource/page"), (m) => m.linked(kind as CardKind, _splat));
  },
  component: function Open() {
    const { kind, _splat = "" } = Route.useParams();
    return <OpenPage kind={kind} of={_splat} />;
  },
});
