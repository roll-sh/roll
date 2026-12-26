import { useSyncExternalStore } from "react";
import { signOut } from "@/lib/accounts-session";
import { getToken, operatorHeaders } from "@/lib/code-token";
import { errorText, inWords } from "@/lib/error-text";
import { sayFailed, showNotice } from "@/lib/notice";
import { unfinished } from "@/lib/whose-tab";
import { confirmAction } from "./confirm-dialog";

let going = false;
const subs = new Set<() => void>();
const tell = (now: boolean) => {
  going = now;
  showNotice(now ? { text: "Signing out…", busy: true } : null);
  for (const f of subs) f();
};
const subscribe = (f: () => void) => {
  subs.add(f);
  return () => void subs.delete(f);
};
/** They're being signed out, until the next page is here. */
export const useSigningOut = () => useSyncExternalStore(subscribe, () => going, () => false);

/** Signs out, on to `to` (this page without it), wherever that's pressed. Nothing in the tab outlives it, so with something unsaved or still running it asks first. False: they stay, and have been told why (`says`, on the page unless it's given) where it wasn't their choice. */
export async function signOutHere(to?: string, says = sayFailed): Promise<boolean> {
  if (going) return false;
  if (unfinished() && !(await confirmAction("Sign out? Something in this tab isn't saved or finished yet. It's lost when you sign out.", { danger: true, action: "Sign out" }))) return false;
  const token = operatorHeaders().authorization ? "The operator's token" : getToken() && "Your token";
  const out = signOut(to);
  tell(true); // After the token has gone, which takes a notice away.
  try {
    await out;
  } catch (e) {
    tell(false);
    // The browser's own word for no connection ("Failed to fetch") says nothing to anybody.
    says(`Couldn't sign you out: ${e instanceof TypeError ? "roll can't be reached" : inWords(errorText(e))}. ${token ? `${token} is out of this browser, but you` : "You"} may still be signed in.`);
    return false;
  }
  tell(true); // Who's signed in has changed, which took the notice away.
  return true;
}
