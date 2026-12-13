import { createRouter } from "@tanstack/react-router";
import { getGlobalStartContext } from "@tanstack/react-start";
import { RouteError } from "./components/error-page";
import { NotFound } from "./components/not-found";
import { bindAgentsHistory } from "./lib/agents-surface";
import { markBooted } from "./lib/boot-guard";
import { parseSearch, stringifySearch } from "./lib/search";
import { installStaleBuildReload, isStaleChunkError, reloadForNewBuild } from "./lib/stale-build";
import { routeTree } from "./routeTree.gen";

/** The nonce start.ts made for this request; none outside one (a test, a router made early). */
function requestNonce(): string | undefined {
  try {
    return getGlobalStartContext()?.nonce;
  } catch {
    return undefined;
  }
}

export function getRouter() {
  const router = createRouter({
    routeTree,
    parseSearch,
    stringifySearch,
    defaultErrorComponent: RouteError,
    defaultNotFoundComponent: NotFound,
    defaultPreload: "intent",
    scrollRestoration: true,
    // This response's nonce (start.ts) on the inline scripts the server renders; the browser reads
    // it back from the page.
    ssr: typeof document === "undefined" ? { nonce: requestNonce() } : undefined,
    // A route's chunk from a build a deploy replaced (lib/stale-build.ts).
    defaultOnCatch: (error) => {
      if (isStaleChunkError(error)) reloadForNewBuild(destination());
    },
  });
  // Where the tab is going: during a navigation, `location` is already the new one.
  const destination = () => router.state.location.href;
  installStaleBuildReload(destination);
  // The app runs: from here a chunk that fails is Vite's to report, not the boot guard's.
  if (typeof window !== "undefined") {
    bindAgentsHistory(router.history);
    markBooted();
  }
  return router;
}

declare module "@tanstack/react-router" {
  interface Register {
    router: ReturnType<typeof getRouter>;
  }
}
