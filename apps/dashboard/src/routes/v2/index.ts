import { createFileRoute } from "@tanstack/react-router";
import { proxyOci } from "@/lib/oci-proxy";

/** The registry's base (`GET /v2/`): the first request of every `docker login`. */
export const Route = createFileRoute("/v2/")({
  server: {
    handlers: {
      ANY: ({ request }) => proxyOci(request, ""),
    },
  },
});
