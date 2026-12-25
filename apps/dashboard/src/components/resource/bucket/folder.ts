import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { askedOf, type PageAddress } from "../address";

/** Which folder Files shows (`""` is the bucket itself), and how to go to another one. */
export type Step = { folder: string; /** `along`: the address changes with it, which is a step already. */ visit: (folder: string, along?: boolean) => void };
export const Folder = createContext<Step | null>(null);
export function useFolder() {
  const at = useContext(Folder);
  if (!at) throw new Error("useFolder is for the bucket's own page");
  return at;
}

/** After the address, which takes the same two frames (`Address.visit`). */
const soon = (run: () => void) => requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(run)));
const inFiles = () => askedOf(window.location.search).place === "files";
/** The browser's own, which the router doesn't hear. */
const put = (how: "pushState" | "replaceState", state: object) => History.prototype[how].call(window.history, state, "", window.location.href);

/**
 * A folder's name is something somebody stored, so it isn't in the address. It's kept with the step in the
 * browser's history: Back, Forward and a reload find it, and nobody else does. "Copy link to this folder" is
 * the one that says it, and it's taken out of the address as soon as it was read.
 */
export function useFolderStep({ asked, go }: PageAddress): Step {
  const [folder, set] = useState(() => asked.folder ?? (typeof window !== "undefined" && inFiles() ? window.history.state?.folder : undefined) ?? "");
  const here = asked.place === "files";
  const now = useRef({ folder, here });
  now.current = { folder, here };

  const link = asked.folder;
  useEffect(() => {
    if (link === undefined) return;
    set(link);
    go({ folder: null }, true);
  }, [link, go]);
  // The step one is on says which folder it was.
  useEffect(() => {
    if (!here) return;
    soon(() => {
      const { folder: at, here: still } = now.current;
      if (still && inFiles() && (window.history.state?.folder ?? "") !== at) put("replaceState", { ...window.history.state, folder: at });
    });
  }, [here, folder, asked]);
  useEffect(() => {
    const back = () => void (inFiles() && set(window.history.state?.folder ?? ""));
    window.addEventListener("popstate", back);
    return () => window.removeEventListener("popstate", back);
  }, []);

  const visit = useCallback((to: string, along?: boolean) => {
    if (to === now.current.folder) return;
    set(to);
    // From another place its own step comes with the address.
    if (along || !now.current.here) return;
    soon(() => {
      const key = Math.random().toString(36).slice(2, 10);
      put("pushState", { key, __TSR_key: key, __TSR_index: (window.history.state?.__TSR_index ?? 0) + 1, folder: to });
    });
  }, []);
  return useMemo(() => ({ folder, visit }), [folder, visit]);
}

/** The last part of a path: "2026" of `reviews/2026/`. */
export const nameOf = (path: string) => path.slice(path.lastIndexOf("/", path.length - 2) + 1).replace(/\/$/, "");
/** The folder something is in. */
export const within = (path: string) => path.slice(0, path.lastIndexOf("/", path.length - 2) + 1);
/** A folder and every one it's in, from the top. */
export const trail = (folder: string) => folder.split("/").slice(0, -1).map((_, i, all) => all.slice(0, i + 1).join("/") + "/");
