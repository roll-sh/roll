import { createFileRoute } from "@tanstack/react-router";
import { ConnectSite } from "@/components/access/site";
import { pageHead } from "@/lib/head";

/** Let a website connect to roll: its address is all it takes. */
export const Route = createFileRoute("/dashboard/access/site")({
  head: () => pageHead({ title: "Connect a website · Connections" }),
  component: ConnectSite,
});
