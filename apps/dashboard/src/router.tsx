import { onStoppedDrawing } from "@roll/brand";
import { createRouter } from "@tanstack/react-router";
import { getGlobalStartContext } from "@tanstack/react-start";
import { RouteError } from "./components/error-page";
import { NotFound } from "./components/not-found";
import { markBooted } from "./lib/boot-guard";
import { browserHistory } from "./lib/browser-history";
import { reportFor, sendReport } from "./lib/client-errors";
import { sheetMove } from "./lib/public-sheet";
import { drawnSignedIn } from "./lib/public-pages";
import { sheetReady } from "./components/sheet/frame";
import { wantedIn } from "./lib/html-asks";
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

if (import.meta.env.SSR)
  wantedIn(() => {
    try {
      return getGlobalStartContext()?.asks;
    } catch {
      return undefined;
    }
  });

export function getRouter() {
  const router = createRouter({
    history: browserHistory,
    routeTree,
    parseSearch,
    stringifySearch,
    defaultErrorComponent: RouteError,
    defaultNotFoundComponent: NotFound,
    defaultPreload: "intent",
    scrollRestoration: true,
    // lib/public-sheet.ts: a public page slides over the dashboard page it's opened from.
    defaultViewTransition:
      typeof window !== "undefined" && window.CSS?.supports?.("selector(:active-view-transition-type(a))")
        ? { types: ({ fromLocation, toLocation }) => sheetMove(fromLocation?.pathname, toLocation.pathname) }
        : undefined,
    // The page the server drew for someone signed in: its frame's code first, so nothing is drawn twice.
    hydrate: () => sheetReady(window.location.pathname, drawnSignedIn()),
    // The dashboard's panel, which scrolls instead of the page in the desktop app (app-shell.tsx).
    scrollToTopSelectors: ['[data-scroll-restoration-id="page"]'],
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
    markBooted();
    onStoppedDrawing((error) => sendReport(reportFor("drawing", error, window.location.pathname, false)));
  }
  return router;
}

declare module "@tanstack/react-router" {
  interface Register {
    router: ReturnType<typeof getRouter>;
  }
}
