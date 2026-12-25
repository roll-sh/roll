import { useRunsRoll } from "@/lib/runs-roll";
import { ForIamUser } from "@/components/storage/console";
import { createFileRoute } from "@tanstack/react-router";
import { StorageHome } from "@/components/storage/home";
import { pageHead } from "@/lib/head";
import { prefetchVia } from "@/lib/prefetch";

export const Route = createFileRoute("/dashboard/storage/")({
  head: () => pageHead({ title: "Storage" }),
  loader: () => prefetchVia(() => import("@/lib/storage-session"), (m) => m.getSession() && m.prefetchStorage("/v1/storage", "/v1/storage/buckets")),
  component: function StorageHomePage() {
    const runs = useRunsRoll();
    return (
      <ForIamUser to={runs === undefined ? undefined : runs ? "/dashboard/storage/-/all" : "/dashboard"}>
        <StorageHome />
      </ForIamUser>
    );
  },
});
