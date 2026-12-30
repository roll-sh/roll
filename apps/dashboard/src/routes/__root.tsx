import { createRootRoute, HeadContent, isNotFound, Outlet, Scripts, useRouter } from "@tanstack/react-router";
import { lazy, Suspense, useEffect, useState, useSyncExternalStore, type ReactNode } from "react";
import geistMono from "@fontsource-variable/geist-mono/files/geist-mono-latin-wght-normal.woff2?url";
import geistSans from "@fontsource-variable/geist/files/geist-latin-wght-normal.woff2?url";
import { RouteBusy } from "@/components/nav-progress";
import { MarkStateProvider } from "@/components/mark-state";
import { shellPresence } from "@/lib/bots-panel";
import { NotFound } from "@/components/not-found";
import { titled } from "@/lib/head";
import { drawnSignedIn, signedInHint } from "@/lib/public-pages";
import { sheetReady } from "@/components/sheet/frame";
import { bootGuardScript } from "@/lib/boot-guard";
import { DESKTOP_MARK } from "@/lib/desktop-frame";
import { osMark } from "@/lib/desktop-os";
import { asksScript } from "@/lib/html-asks";
import { TOKEN_KEY } from "@/lib/code-token";
import { anySearch } from "@/lib/search";
import css from "../globals.css?url";

export const Route = createRootRoute({
  validateSearch: anySearch,
  beforeLoad: ({ location }) => (import.meta.env.SSR ? undefined : sheetReady(location.pathname, signedInHint())),
  head: ({ matches }) => {
    // A 404: a loader's `notFound()`, or a path no route matches (`_notFound`, the router's own mark).
    const missing = matches.some((m) => m._notFound || isNotFound(m.error));
    return {
      meta: [
        { charSet: "utf-8" },
        { name: "viewport", content: "width=device-width, initial-scale=1" },
        // A page's own title replaces this one; a 404 has none of its own.
        { title: missing ? titled("Not found") : "roll" },
        { name: "description", content: "Serverless infrastructure for everything." },
        ...(missing ? [{ name: "robots", content: "noindex" }] : []),
      ],
      links: [
        { rel: "preload", href: geistSans, as: "font", type: "font/woff2", crossOrigin: "anonymous" },
        { rel: "preload", href: geistMono, as: "font", type: "font/woff2", crossOrigin: "anonymous" },
        { rel: "stylesheet", href: css },
        { rel: "icon", href: "/icon.svg", sizes: "any", type: "image/svg+xml" },
      ],
    };
  },
  shellComponent: Document,
  component: Outlet,
  notFoundComponent: NotFound,
});

/** Only the server writes it: by the time the page's code runs, so has this, and React leaves it be. */
const HEAD_SCRIPT = import.meta.env.SSR ? `${DESKTOP_MARK};${osMark()};${bootGuardScript()}` : "";
const headScript = () => (import.meta.env.SSR ? HEAD_SCRIPT + asksScript(TOKEN_KEY) : "");

function Document({ children }: { children: ReactNode }) {
  // This response's nonce (start.ts); the browser hides it after parsing, hence no hydration warning.
  const nonce = useRouter().options.ssr?.nonce;
  return (
    // The desktop app marks <html> before React arrives (DESKTOP_MARK).
    <html lang="en" className="h-full antialiased" data-signed-in={drawnSignedIn() ? "" : undefined} suppressHydrationWarning>
      <head>
        {/* Before the page's code: a script or stylesheet of it that doesn't arrive (lib/boot-guard.ts). */}
        <script nonce={nonce} suppressHydrationWarning dangerouslySetInnerHTML={{ __html: headScript() }} />
        <HeadContent />
      </head>
      <body className="min-h-full flex flex-col font-sans">
        <MarkStateProvider>
          <RouteBusy />
          {children}
          <DesktopControls />
          <Teammate />
          <Desks />
        </MarkStateProvider>
        <Scripts />
      </body>
    </html>
  );
}

/** The desktop app's window controls: only the app loads them (their room is kept by globals.css). */
const WindowControls = lazy(() => import("@/components/window-controls").then((m) => ({ default: m.WindowControls })));
const never = () => () => {};

function DesktopControls() {
  const here = useSyncExternalStore(never, () => "rollDesktop" in window, () => false);
  return here ? (
    <Suspense fallback={null}>
      <WindowControls />
    </Suspense>
  ) : null;
}

/** The teammate panel's host (components/bots/teammate-host.tsx): its code loads the first time a
 *  dashboard frame is on the page, never with every page (a public page never needs it), and stays
 *  mounted from then on, so the panel outlives every navigation. */
const TeammateHost = lazy(() => import("@/components/bots/teammate-host").then((m) => ({ default: m.TeammateHost })));

function Teammate() {
  const present = useSyncExternalStore(shellPresence.subscribe, shellPresence.get, () => false);
  const [seen, setSeen] = useState(false);
  useEffect(() => {
    if (present) setSeen(true);
  }, [present]);
  return seen ? (
    <Suspense fallback={null}>
      <TeammateHost />
    </Suspense>
  ) : null;
}

/** The desks' host (components/desks/desk-host.tsx), as the teammate panel's: what a swipe between two draws outlives both their pages. */
const DeskHost = lazy(() => import("@/components/desks/desk-host").then((m) => ({ default: m.DeskHost })));

function Desks() {
  const present = useSyncExternalStore(shellPresence.subscribe, shellPresence.get, () => false);
  const [seen, setSeen] = useState(false);
  useEffect(() => {
    if (present) setSeen(true);
  }, [present]);
  return seen ? (
    <Suspense fallback={null}>
      <DeskHost />
    </Suspense>
  ) : null;
}
