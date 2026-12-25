import { signOut } from "@/lib/accounts-session";
import { unfinished } from "@/lib/whose-tab";
import { confirmAction } from "./confirm-dialog";

/** Signs out, on to `to` (this page without it), wherever that's pressed. Nothing in the tab outlives it, so with something unsaved or still running it asks first. False: they stay. */
export async function signOutHere(to?: string): Promise<boolean> {
  if (unfinished() && !(await confirmAction("Sign out? Something in this tab isn't saved or finished yet. It's lost when you sign out.", { danger: true, action: "Sign out" }))) return false;
  await signOut(to);
  return true;
}
