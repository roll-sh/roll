import { HorizonMark } from "@roll/brand";
import { useInShell } from "./shell-context";
import { useLocation, useRouter, useRouterState, type ErrorComponentProps } from "@tanstack/react-router";
import { Component, lazy, Suspense, useEffect, useState, type ReactNode } from "react";
import { useMarkActions, useMarkStateValue } from "./mark-state";
import { PublicShell } from "./repo/public-header";
import { reportFor, sendReport, type ReportKind } from "@/lib/client-errors";
import { isStaleChunkError } from "@/lib/stale-build";
import { copyPlain } from "@/lib/copy-plain";

/**
 * How the dashboard fails (docs/dashboard-polish.md, "Failing"): a page that broke shows what
 * happened in its content area, in words, with Try again and Reload; the sidebar and the header
 * stay, so the rest of roll is a click away. Every Horizon mark shows `error` while it's up. What
 * the error said is behind Details, never a raw red box.
 *
 * Two places catch: {@link ContentBoundary} inside {@link AppShell} (a page's own render), and
 * {@link RouteError}, the router's default error component (a loader, or a route's code that didn't
 * arrive). A tab on a build a deploy replaced reloads once first (lib/stale-build.ts); this is
 * what shows when that didn't help, and then it offers only Reload: the browser remembers a module
 * that failed to load, so trying again in the same tab can't work.
 */

/** The dashboard's frame, loaded only when a route's own page couldn't draw it. */
const Shell = lazy(() => import("./app-shell").then((m) => ({ default: m.AppShell })));

/** Catches what its children throw while rendering; `resetKey` changing clears it (a navigation). */
export class Catch extends Component<{ resetKey?: unknown; fallback: (error: unknown, reset: () => void) => ReactNode; children: ReactNode }, { error: unknown; caught: boolean }> {
  state = { error: null as unknown, caught: false };
  static getDerivedStateFromError(error: unknown) {
    return { error, caught: true };
  }
  componentDidUpdate(prev: { resetKey?: unknown }) {
    if (this.state.caught && prev.resetKey !== this.props.resetKey) this.reset();
  }
  reset = () => this.setState({ error: null, caught: false });
  render() {
    return this.state.caught ? this.props.fallback(this.state.error, this.reset) : this.props.children;
  }
}

/** A dashboard page's content, inside the frame: if it throws, the error takes its place. */
export function ContentBoundary({ children }: { children: ReactNode }) {
  const pathname = useLocation({ select: (l) => l.pathname });
  return (
    <Catch resetKey={pathname} fallback={(error, reset) => <ErrorPanel kind="content" error={error} onRetry={reset} />}>
      {children}
    </Catch>
  );
}

/**
 * Inside the dashboard's frame on a dashboard path, under the public header elsewhere (as a repo's
 * 404 is): `children` is what goes in the content area. If even the dashboard frame's code won't
 * load (the deploy case), the page stands alone.
 */
export function InFrame({ crumb, children }: { crumb: string; children: ReactNode }) {
  const dashboard = useLocation({ select: (l) => l.pathname === "/dashboard" || l.pathname.startsWith("/dashboard/") });
  const inShell = useInShell();
  const alone = <div className="flex min-h-svh flex-1 items-center justify-center bg-bg px-4 py-16">{children}</div>;
  // Already inside the dashboard's frame (a page under a layout that drew it): only the content area.
  if (inShell) return <div className="flex flex-1 items-center justify-center px-4 py-16">{children}</div>;
  if (!dashboard)
    return (
      <PublicShell>
        <main className="mx-auto flex w-full max-w-6xl flex-1 justify-center px-4 py-12">{children}</main>
      </PublicShell>
    );
  return (
    <Catch fallback={() => alone}>
      <Suspense fallback={null}>
        <Shell crumb={crumb}>{children}</Shell>
      </Suspense>
    </Catch>
  );
}

/** The router's error component for every route: a loader that threw, or a page that didn't load. */
export function RouteError({ error }: ErrorComponentProps) {
  const router = useRouter();
  // The page's own title ("Code", "Project") says where you are; its head is in the route tree,
  // not in the code that didn't arrive.
  const title = useRouterState({ select: (s) => pageTitle(s.matches.at(-1)?.meta) });
  return (
    <InFrame crumb={title ?? "Error"}>
      <ErrorPanel kind="route" error={error} onRetry={() => void router.invalidate()} />
    </InFrame>
  );
}

/** What broke, said calmly: the mark in `error`, a line of what happened, Try again and Reload, Details. */
export function ErrorPanel({ kind, error, onRetry }: { kind: ReportKind; error: unknown; onRetry: () => void }) {
  const stale = isStaleChunkError(error);
  const { setState } = useMarkActions();
  const state = useMarkStateValue();
  useEffect(() => {
    setState("error");
    return () => setState("idle");
  }, [setState]);
  useReported(kind, error, stale);

  return (
    <section role="alert" className="arrive mx-auto flex w-full max-w-md flex-col items-center py-16 text-center">
      <HorizonMark state={state} size={44} />
      <h1 className="mt-6 text-[20px] font-semibold tracking-[-0.04em] text-fg">This page didn&apos;t load</h1>
      <p className="mt-2 text-[13.5px] leading-relaxed text-muted">
        {stale
          ? "Part of it didn't arrive. roll was probably updated since this tab opened, or the connection dropped. Reload to get the latest version."
          : "Something went wrong while opening it; the rest of roll still works. Try again, or reload if roll was just updated."}
      </p>
      <div className="mt-6 flex gap-2">
        {!stale && (
          <button type="button" onClick={onRetry} className="inline-flex h-8 items-center rounded-lg bg-fg px-3 text-[13px] font-medium text-bg transition hover:opacity-85">
            Try again
          </button>
        )}
        <button
          type="button"
          onClick={() => window.location.reload()}
          className={`inline-flex h-8 items-center rounded-lg px-3 text-[13px] font-medium transition ${
            stale ? "bg-fg text-bg hover:opacity-85" : "border border-line-2 text-fg hover:bg-fg/[0.05]"
          }`}
        >
          Reload
        </button>
      </div>
      <Details error={error} />
    </section>
  );
}

/** The error's own words and where it came from, folded away; Copy for a bug report. */
function Details({ error }: { error: unknown }) {
  const pathname = useLocation({ select: (l) => l.pathname });
  const [copied, setCopied] = useState(false);
  const text = describe(error, pathname);
  return (
    <details className="group mt-8 w-full text-left">
      <summary className="mx-auto w-fit cursor-pointer list-none rounded-md px-2 py-1 text-[12px] text-subtle transition-colors hover:text-fg [&::-webkit-details-marker]:hidden">
        Details
      </summary>
      <div className="mt-2 rounded-xl border border-line-2 bg-sheet inset-shadow-highlight">
        <pre className="max-h-56 overflow-auto px-3.5 py-3 font-mono text-[11.5px] leading-relaxed whitespace-pre-wrap break-words text-muted">{text}</pre>
        <div className="flex justify-end border-t border-line px-2 py-1.5">
          <button
            type="button"
            onClick={() => void copyPlain(text).then(() => setCopied(true), () => {})}
            className="inline-flex h-6 items-center rounded-md px-2 text-[12px] text-muted transition-colors hover:bg-fg/[0.05] hover:text-fg"
          >
            {copied ? "Copied" : "Copy"}
          </button>
        </div>
      </div>
    </details>
  );
}

/** The error as text: its name and message, the page, and the first lines of its stack. */
export function describe(error: unknown, pathname: string): string {
  const head = error instanceof Error ? `${error.name}: ${error.message}` : String(error);
  const stack = error instanceof Error && error.stack ? error.stack.split("\n").filter((l) => !l.startsWith(head)).slice(0, 12) : [];
  return [head, `on ${pathname}`, ...stack.map((l) => l.trimEnd())].join("\n");
}

/** A route's title from its head, without the site's suffix ("Code · roll" is "Code"). */
function pageTitle(meta: unknown[] | undefined): string | undefined {
  const tag = meta?.find((m): m is { title: string } => typeof (m as { title?: unknown })?.title === "string");
  const title = tag?.title.replace(/ · roll$/, "");
  return title && title !== "roll" ? title : undefined;
}

const reported = new WeakSet<object>();

/** Tells the server once per error (lib/client-errors.ts): the page, its words, not who you are. */
export function useReported(kind: ReportKind, error: unknown, stale: boolean) {
  useEffect(() => {
    const key = typeof error === "object" && error !== null ? error : null;
    if (key && reported.has(key)) return;
    if (key) reported.add(key);
    sendReport(reportFor(kind, error, window.location.pathname, stale));
  }, [kind, error, stale]);
}
