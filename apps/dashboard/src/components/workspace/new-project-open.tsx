import { Suspense, useEffect, useState, useSyncExternalStore } from "react";
import { onDemand, useWarm } from "../on-demand";

// Whether "New project" is open, from anywhere (the sidebar's +, Home, an empty sidebar). It's kept
// apart from the dialog, whose code (the repository picker, roll code's names) every page would
// otherwise download: that loads when the dialog first opens, or once the page is idle.
let open = false;
const listeners = new Set<() => void>();
export const setNewProjectOpen = (v: boolean) => {
  open = v;
  for (const l of listeners) l();
};
export const openNewProject = () => setNewProjectOpen(true);
export const useNewProjectOpen = () =>
  useSyncExternalStore(
    (l) => (listeners.add(l), () => listeners.delete(l)),
    () => open,
    () => false,
  );

/** `?new=project`: back from connecting GitHub (the repository list sent the person there). */
export const RESUME = "new";
let resume = false;
/** Whether the dialog opens where it was left (its draft, the repository list); asked once. */
export const resuming = () => resume;
export const resumed = () => {
  const was = resume;
  resume = false;
  return was;
};

const NewProject = onDemand(() => import("./new-project").then((m) => m.NewProjectDialog));
const WARM = [NewProject];

/** Mounted once, by the app shell: the dialog, from its first opening on. */
export function NewProjectHost() {
  const shown = useNewProjectOpen();
  const [opened, setOpened] = useState(false);
  useEffect(() => {
    const url = new URL(window.location.href);
    if (url.searchParams.get(RESUME) !== "project") return;
    url.searchParams.delete(RESUME);
    window.history.replaceState(window.history.state, "", url);
    resume = true;
    setNewProjectOpen(true);
  }, []);
  useEffect(() => {
    if (shown) setOpened(true);
  }, [shown]);
  useWarm(WARM, true);
  // Kept once opened, so closing plays the dialog's exit.
  return shown || opened ? (
    <Suspense fallback={null}>
      <NewProject />
    </Suspense>
  ) : null;
}
