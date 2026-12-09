import { createRootRoute, HeadContent, isNotFound, Outlet, Scripts, useRouter } from "@tanstack/react-router";
import { lazy, Suspense, useEffect, useState, useSyncExternalStore, type ReactNode } from "react";
import geistMono from "@fontsource-variable/geist-mono/files/geist-mono-latin-wght-normal.woff2?url";
import geistSans from "@fontsource-variable/geist/files/geist-latin-wght-normal.woff2?url";
import { RouteBusy } from "@/components/loading";
import { MarkStateProvider } from "@/components/mark-state";
import { shellPresence } from "@/lib/bots-panel";
import { NotFound } from "@/components/not-found";
import { titled } from "@/lib/head";
import { BOOT_GUARD } from "@/lib/boot-guard";
import { anySearch } from "@/lib/search";
import css from "../globals.css?url";

export const Route = createRootRoute({
  validateSearch: anySearch,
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

function Document({ children }: { children: ReactNode }) {
  // This response's nonce (start.ts); the browser hides it after parsing, hence no hydration warning.
  const nonce = useRouter().options.ssr?.nonce;
  return (
    <html lang="en" className="h-full antialiased">
      <head>
        {/* Before the page's code: a script or stylesheet of it that doesn't arrive (lib/boot-guard.ts). */}
        <script nonce={nonce} suppressHydrationWarning dangerouslySetInnerHTML={{ __html: BOOT_GUARD }} />
        <HeadContent />
      </head>
      <body className="min-h-full flex flex-col font-sans">
        <MarkStateProvider>
          <RouteBusy />
          {children}
          <Teammate />
        </MarkStateProvider>
        <Scripts />
      </body>
    </html>
  );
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
