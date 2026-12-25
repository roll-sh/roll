import { createFileRoute } from "@tanstack/react-router";
import { OpenPage } from "@/components/resource/open-page";
import { pageHead } from "@/lib/head";

/** One address for anything there is: `/dashboard/open/postgres/prj_…`, `/dashboard/open/repo/acme/shop`. */
export const Route = createFileRoute("/dashboard/open/$kind/$")({
  head: () => pageHead({ title: "Project" }),
  component: function Open() {
    const { kind, _splat = "" } = Route.useParams();
    return <OpenPage kind={kind} of={_splat} />;
  },
});
