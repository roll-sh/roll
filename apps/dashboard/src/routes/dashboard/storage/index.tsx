import { createFileRoute } from "@tanstack/react-router";
import { StorageHome } from "@/components/storage/home";
import { pageHead } from "@/lib/head";
import { prefetchStorage } from "@/lib/storage-session";

export const Route = createFileRoute("/dashboard/storage/")({
  head: () => pageHead({ title: "Storage" }),
  loader: () => prefetchStorage("/v1/storage", "/v1/storage/buckets"),
  component: StorageHome,
});
