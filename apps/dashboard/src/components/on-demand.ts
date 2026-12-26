import { createElement, lazy, useEffect, type ComponentType } from "react";
import { savesData } from "@/lib/early";

/**
 * A tab loaded when it opens or once the page is idle (`useWarm`), so a page's first load carries
 * only what it shows. Render it under a `Suspense`; once its code is here it renders at once,
 * without passing through Suspense.
 */
export function onDemand<P extends object>(load: () => Promise<ComponentType<P>>) {
  let ready: ComponentType<P> | null = null;
  let coming: Promise<ComponentType<P>> | null = null;
  // Asked for once, however many ask; again after it failed.
  const get = () =>
    (coming ??= load().then(
      (c) => (ready = c),
      (e: unknown) => {
        coming = null;
        throw e;
      },
    ));
  const Lazy = lazy(() => get().then((c) => ({ default: c })));
  const View = (props: P) => createElement((ready ?? Lazy) as ComponentType<P>, props);
  return Object.assign(View, {
    warm: () => void get().catch(() => {}),
    /** The same, for who waits for it or says that it failed. */
    load: get as () => Promise<unknown>,
    /** Its code has come: it renders at once. */
    here: () => !!ready,
  });
}

/**
 * Load `views`' code a few seconds after `when` turns true (the page has its data) and once the
 * browser is idle, as the agents canvas is: the page's own first load never shares the network
 * with it, and opening a tab later is instant. Not while the browser saves data: they load when they open.
 */
export function useWarm(views: readonly { warm: () => void }[], when: boolean) {
  useEffect(() => {
    if (!when || savesData()) return;
    const warm = () => views.forEach((v) => v.warm());
    let idle = 0;
    const t = setTimeout(() => {
      if ("requestIdleCallback" in window) idle = window.requestIdleCallback(warm, { timeout: 4000 });
      else warm();
    }, 3000);
    return () => {
      clearTimeout(t);
      if (idle) window.cancelIdleCallback(idle);
    };
  }, [views, when]);
}
