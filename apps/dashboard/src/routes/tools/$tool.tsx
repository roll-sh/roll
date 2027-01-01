import { createFileRoute, notFound } from "@tanstack/react-router";

/** Every tool has a route of its own, so any other name under /tools is a real 404. */
export const Route = createFileRoute("/tools/$tool")({
  beforeLoad: () => {
    throw notFound();
  },
});
