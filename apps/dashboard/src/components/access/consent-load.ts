import { useEffect, useState } from "react";
import { accessApi, catalogFor, type Catalog, type Me } from "@/lib/access-api";
import { refreshSession } from "@/lib/accounts-api";
import { requestSignIn, subscribeToken } from "@/lib/code-token";

export type Loaded<T> =
  | { state: "loading" }
  | { state: "signed-out" }
  | { state: "error"; error: string }
  /** `cli`: the catalogue with roll's CLI's own presets, for its consent only. */
  | { state: "ready"; me: Me; catalog: Catalog; cli: Catalog; value: T };

/**
 * What a consent page needs, loaded as the signed-in person: who they are, the catalogue they
 * may build from, and the page's own thing (the client, the device). Signed out, it asks them
 * to sign in and loads again once they have.
 */
export function useSignedInLoad<T>(load: () => Promise<T>, deps: unknown[]): Loaded<T> {
  const [loaded, setLoaded] = useState<Loaded<T>>({ state: "loading" });
  useEffect(() => {
    const run = async () => {
      try {
        // The session too: its CSRF token goes with Allow. This page opens outside the app's
        // shell (the CLI's or an MCP client's link), and nothing else here loads it.
        const [me, catalog, value] = await Promise.all([accessApi.me(), accessApi.catalog(), load(), refreshSession()]);
        setLoaded({ state: "ready", me, catalog: catalogFor(catalog, me), cli: catalogFor(catalog, me, true), value });
      } catch (e) {
        const msg = e instanceof Error ? e.message : String(e);
        if (/token|401|unauthori/i.test(msg)) {
          setLoaded({ state: "signed-out" });
          requestSignIn();
        } else setLoaded({ state: "error", error: msg });
      }
    };
    void run();
    return subscribeToken(() => void run());
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, deps);
  return loaded;
}
