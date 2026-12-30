import { accountsApi, type Session } from "./accounts-api";
import { type DesktopOs, desktopOs } from "./desktop-os";

const CLOSED = "roll.app-offer.closed";

/** Whether one of a person's sessions is the desktop app's on this kind of computer. The app is Electron and says so. */
export const appSignedIn = (sessions: Pick<Session, "user_agent">[], os: DesktopOs) => sessions.some((s) => /\bElectron\//.test(s.user_agent) && desktopOs(s.user_agent) === os);

/**
 * The system to offer the desktop app for here, or null: on a computer (`html[data-os]`, which the app itself and a
 * phone don't have), to somebody who isn't signed in with it on one like it, until they close the offer in this browser.
 */
export async function offersApp(): Promise<DesktopOs | null> {
  const os = document.documentElement.dataset.os as DesktopOs | undefined;
  if (!os) return null;
  try {
    if (localStorage.getItem(CLOSED)) return null;
  } catch {
    // It couldn't be closed for good, so it isn't offered.
    return null;
  }
  return appSignedIn(await accountsApi.sessions(), os) ? null : os;
}

export function closeOffer() {
  try {
    localStorage.setItem(CLOSED, "1");
  } catch {
    // Closed on this page.
  }
}
