import { RollMark } from "@roll/brand";
import { createFileRoute } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { pageHead } from "@/lib/head";
import { sandboxesApi } from "@/lib/sandboxes-api";

/**
 * A sandbox's preview sends a visitor it doesn't know here (`?to=&state=`): signed in to roll, the
 * page asks for a one-use ticket to `to` as them (bound to the browser that came, by `state`) and
 * goes on with it; the preview's own host trades the ticket for its session (docs/code/agents.md,
 * "Previews").
 */
export const Route = createFileRoute("/dashboard/agents/visit")({
  head: () => pageHead({ title: "Opening" }),
  component: function SandboxVisitRoute() {
    const { to, state } = Route.useSearch() as { to?: string; state?: string };
    const [error, setError] = useState<string | null>(null);
    useEffect(() => {
      if (!to || !state) {
        setError("This link doesn't say where to go.");
        return;
      }
      let live = true;
      sandboxesApi
        .visit(to, state)
        .then((r) => {
          if (live && /^https?:\/\//.test(r.url)) window.location.replace(r.url);
        })
        .catch((e: unknown) => live && setError(e instanceof Error ? e.message : String(e)));
      return () => {
        live = false;
      };
    }, [to, state]);
    return (
      <div className="grid min-h-[60vh] place-items-center px-4">
        <div className="flex max-w-sm flex-col items-center gap-5 text-center">
          <RollMark state={error ? "error" : "thinking"} size={96} className="text-fg" label={error ? "roll mark, error" : "roll mark, thinking"} />
          {error ? (
            <>
              <p className="text-[15px] font-semibold tracking-[-0.04em]">You can't open this one</p>
              <p className="text-[13px] text-muted">{error}</p>
            </>
          ) : (
            <p className="shimmer text-[13px] text-muted">Signing you in to {to ? new URL(to, "http://x").host : "it"}…</p>
          )}
        </div>
      </div>
    );
  },
});
