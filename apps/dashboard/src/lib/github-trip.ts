/**
 * A trip to GitHub and back (docs/code/http-api.md, "GitHub"): authorizing roll's App, installing
 * it, or changing what it reaches. rolld ties each trip to the roll owner and this browser and
 * brings it back to the dashboard path it started from, with `github=<outcome>`; this reads that
 * answer once.
 */

export type GithubReturn =
  /** Authorized or connected; or installed, or changed what the App reaches. */
  | { outcome: "connected" | "installed" }
  /** Connecting an owner's GitHub found several installations: pick one (`pending`). */
  | { outcome: "pick" }
  /** An organisation's owners were asked to approve roll's App. */
  | { outcome: "requested" }
  | { outcome: "error"; problem: string };

const PROBLEMS: Record<string, string> = {
  denied: "GitHub wasn't connected: the authorization was declined.",
  state: "That GitHub sign-in expired or was started in another tab. Continue again.",
  github: "GitHub didn't finish the sign-in. Continue again.",
  sealing: "roll couldn't keep the authorization. Continue again.",
  not_admin: "Only an owner of the GitHub account can connect it. Ask one of them, or connect an account you own.",
  bound_elsewhere: "That GitHub account is connected to another roll account. One of its admins disconnects it there first.",
  not_installed: "roll's GitHub App isn't installed there for you. Install it, then connect again.",
};

/** What the last trip came back with (`?github=…&reason=…`), if this page is its way back. */
export function githubReturn(search: string): GithubReturn | null {
  const q = new URLSearchParams(search);
  const outcome = q.get("github");
  if (outcome === "connected" || outcome === "installed" || outcome === "requested" || outcome === "pick") return { outcome };
  if (outcome === "error") return { outcome, problem: PROBLEMS[q.get("reason") ?? ""] ?? "Connecting GitHub didn't finish. Continue again." };
  return null;
}

/** The address without the trip's answer, once it has been read. */
export function tidyGithubReturn() {
  const url = new URL(window.location.href);
  if (!url.searchParams.has("github")) return;
  url.searchParams.delete("github");
  url.searchParams.delete("reason");
  window.history.replaceState(window.history.state, "", url);
}

/** Off to GitHub, in this tab: the trip comes back to the path it was started with. */
export function leaveFor(url: string) {
  window.location.assign(url);
}
