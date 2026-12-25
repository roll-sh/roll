import { createFileRoute } from "@tanstack/react-router";
import { StorageRoles } from "@/components/storage/roles-page";
import { pageHead } from "@/lib/head";

export const Route = createFileRoute("/dashboard/storage/-/roles")({
  head: () => pageHead({ title: "Roles · Storage" }),
  component: StorageRoles,
});
