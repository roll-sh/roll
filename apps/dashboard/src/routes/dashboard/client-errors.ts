import { createFileRoute } from "@tanstack/react-router";
import { receiveReport } from "@/lib/client-errors";
import { methodNotAllowed } from "@/lib/git-proxy";

/** A broken page's report, logged as one line (lib/client-errors.ts). POST only. */
export const Route = createFileRoute("/dashboard/client-errors")({
  server: {
    handlers: {
      POST: ({ request }) => receiveReport(request),
      ANY: methodNotAllowed("POST"),
    },
  },
});
