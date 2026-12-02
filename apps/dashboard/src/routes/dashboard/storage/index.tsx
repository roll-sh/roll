import { createFileRoute } from "@tanstack/react-router";
import { StorageHome } from "@/components/storage/home";
import { pageHead } from "@/lib/head";
import { prefetchVia } from "@/lib/prefetch";

export const Route = createFileRoute("/dashboard/storage/")({
  head: () => pageHead({ title: "Storage" }),
  loader: () => prefetchVia(() => import("@/lib/storage-session"), (m) => m.prefetchStorage("/v1/storage", "/v1/storage/buckets")),
  component: StorageHome,
});
