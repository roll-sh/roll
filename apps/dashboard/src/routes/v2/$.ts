import { createFileRoute } from "@tanstack/react-router";
import { proxyOci } from "@/lib/oci-proxy";

/** roll's registry (`/v2/<name>/…`, `/v2/token`) on the dashboard's host, in development. */
export const Route = createFileRoute("/v2/$")({
  server: {
    handlers: {
      ANY: ({ request, params }) => proxyOci(request, params._splat ?? ""),
    },
  },
});
