import { createRouter } from "@tanstack/react-router";
import { RouteError } from "./components/error-page";
import { NotFound } from "./components/not-found";
import { parseSearch, stringifySearch } from "./lib/search";
import { installStaleBuildReload, isStaleChunkError, reloadForNewBuild } from "./lib/stale-build";
import { routeTree } from "./routeTree.gen";

export function getRouter() {
  installStaleBuildReload();
  return createRouter({
    routeTree,
    parseSearch,
    stringifySearch,
    defaultErrorComponent: RouteError,
    defaultNotFoundComponent: NotFound,
    defaultPreload: "intent",
    scrollRestoration: true,
    // A route's chunk from a build a deploy replaced (lib/stale-build.ts).
    defaultOnCatch: (error) => {
      if (isStaleChunkError(error)) reloadForNewBuild();
    },
  });
}

declare module "@tanstack/react-router" {
  interface Register {
    router: ReturnType<typeof getRouter>;
  }
}
