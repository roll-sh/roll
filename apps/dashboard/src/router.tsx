import { createRouter } from "@tanstack/react-router";
import { RouteError } from "./components/error-page";
import { NotFound } from "./components/not-found";
import { parseSearch, stringifySearch } from "./lib/search";
import { installStaleBuildReload, isStaleChunkError, reloadForNewBuild } from "./lib/stale-build";
import { routeTree } from "./routeTree.gen";

export function getRouter() {
  const router = createRouter({
    routeTree,
    parseSearch,
    stringifySearch,
    defaultErrorComponent: RouteError,
    defaultNotFoundComponent: NotFound,
    defaultPreload: "intent",
    scrollRestoration: true,
    // A route's chunk from a build a deploy replaced (lib/stale-build.ts).
    defaultOnCatch: (error) => {
      if (isStaleChunkError(error)) reloadForNewBuild(destination());
    },
  });
  // Where the tab is going: during a navigation, `location` is already the new one.
  const destination = () => router.state.location.href;
  installStaleBuildReload(destination);
  return router;
}

declare module "@tanstack/react-router" {
  interface Register {
    router: ReturnType<typeof getRouter>;
  }
}
