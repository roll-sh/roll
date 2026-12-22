import { describe, expect, it } from "vitest";
import { deepLinkFromArgv, deepLinkPath, parseDeepLink } from "./deeplink.ts";
import { decideNavigation, decideTrip, externalUrl, httpOrigin, isInApp, permissionAllowed, type Origins } from "./policy.ts";

const origins: Origins = { app: "https://roll.sh", extra: ["https://accounts.example.com"], api: "https://api.roll.sh" };

describe("navigation policy", () => {
  it("keeps the app's own origin in the window", () => {
    expect(decideNavigation(origins, "https://roll.sh/dashboard/agents/thr_1", false)).toEqual({ action: "allow" });
    expect(decideNavigation(origins, "https://accounts.example.com/login", false)).toEqual({ action: "allow" });
  });

  it("sends other web pages to the system browser", () => {
    for (const url of [
      "https://evil.example/",
      "http://roll.sh/dashboard", // a different scheme is a different origin
      "https://roll.sh.evil.example/",
      "https://roll.sh:8443/",
      "https://api.roll.sh/v1/code",
    ]) {
      expect(decideNavigation(origins, url, false)).toEqual({ action: "external", url: new URL(url).href });
    }
    expect(decideNavigation(origins, "mailto:hi@example.com", false).action).toBe("external");
  });

  it("never opens new windows: the app's own pages show in the main window, the rest outside", () => {
    expect(decideNavigation(origins, "https://roll.sh/dashboard/code/ada/site/changes/2", true)).toEqual({ action: "main", url: "https://roll.sh/dashboard/code/ada/site/changes/2" });
    expect(decideNavigation(origins, "https://github.com/ada/site/pull/2", true)).toEqual({ action: "external", url: "https://github.com/ada/site/pull/2" });
  });

  it("keeps a trip that comes back to roll in the app: its cookie is this session's", () => {
    const callback = encodeURIComponent("https://api.roll.sh/v1/accounts/oauth/github/callback");
    for (const url of [
      `https://github.com/login/oauth/authorize?client_id=a&state=s&redirect_uri=${callback}`,
      `https://idp.example/authorize?response_type=code&redirect_uri=${encodeURIComponent("https://roll.sh/slack/callback")}&state=s`,
      "https://github.com/apps/roll-sh/installations/new?state=s",
    ]) {
      expect(decideNavigation(origins, url, false)).toEqual({ action: "trip", url });
      expect(decideNavigation(origins, url, true).action).toBe("external");
    }
    // Someone else's sign-in, a page that only happens to have a state, one without it.
    for (const url of [
      `https://github.com/login/oauth/authorize?state=s&redirect_uri=${encodeURIComponent("https://evil.example/cb")}`,
      "https://github.com/ada/site/issues?state=open",
      `https://github.com/login/oauth/authorize?redirect_uri=${callback}`,
    ]) {
      expect(decideNavigation(origins, url, false).action).toBe("external");
    }
  });

  it("ends a trip back at the app, and lets it cross the providers and the API's callback", () => {
    expect(decideTrip(origins, "https://roll.sh/dashboard?github=connected")).toBe("back");
    expect(decideTrip(origins, "https://api.roll.sh/v1/accounts/oauth/github/callback?code=c&state=s")).toBe("allow");
    expect(decideTrip(origins, "https://github.com/session")).toBe("allow");
    expect(decideTrip(origins, "file:///etc/passwd")).toBe("deny");
  });

  it("drops anything that isn't a web link", () => {
    for (const url of ["file:///etc/passwd", "javascript:alert(1)", "data:text/html,hi", "roll://agents", "smb://host/share", "not a url", "chrome://settings"]) {
      expect(decideNavigation(origins, url, false)).toEqual({ action: "deny" });
      expect(externalUrl(url)).toBeNull();
    }
  });

  it("does not treat credentials in a URL as the app", () => {
    expect(httpOrigin("https://user:pw@roll.sh/")).toBeNull();
    expect(isInApp(origins, "https://user@roll.sh/")).toBe(false);
  });
});

describe("permissions", () => {
  it("grants only notifications, clipboard writes and fullscreen, to the app's top frame", () => {
    expect(permissionAllowed(origins, "notifications", "https://roll.sh/dashboard/agents", true)).toBe(true);
    expect(permissionAllowed(origins, "clipboard-sanitized-write", "https://roll.sh/x", true)).toBe(true);
    expect(permissionAllowed(origins, "fullscreen", "https://roll.sh/x", true)).toBe(true);
  });

  it("denies everything else", () => {
    for (const p of ["media", "geolocation", "midi", "hid", "serial", "usb", "display-capture", "openExternal", "clipboard-read", "pointerLock", "unknown"]) {
      expect(permissionAllowed(origins, p, "https://roll.sh/x", true)).toBe(false);
    }
    expect(permissionAllowed(origins, "notifications", "https://github.com/", true)).toBe(false);
    expect(permissionAllowed(origins, "notifications", "https://roll.sh/x", false)).toBe(false);
    expect(permissionAllowed(origins, "notifications", "", true)).toBe(false);
  });
});

describe("deep links", () => {
  it("parses the four link shapes", () => {
    expect(parseDeepLink("roll://agents")).toEqual({ kind: "agents" });
    expect(parseDeepLink("roll://agents/")).toEqual({ kind: "agents" });
    expect(parseDeepLink("roll://agents/thread/thr_01JX9")).toEqual({ kind: "thread", thread: "thr_01JX9" });
    expect(parseDeepLink("roll://agents/new")).toEqual({ kind: "new" });
    expect(parseDeepLink("roll://agents/connect?code=ABCD-EFGH")).toEqual({ kind: "connect", code: "ABCD-EFGH" });
  });

  it("rejects anything else", () => {
    for (const raw of [
      "roll://code/thread/t1",
      "roll://agents/thread",
      "roll://agents/thread/t1/extra",
      "roll://agents/thread/..%2F..%2Fsettings",
      "roll://agents/thread/a%20b",
      "roll://agents/connect",
      "roll://agents/connect?code=<script>",
      "roll://user:pw@agents/thread/t1",
      "https://roll.sh/agents/thread/t1",
      "roll://agents/nope",
      "roll://agents/new/x",
      "roll://agents/thread/new/x",
      `roll://agents/thread/${"a".repeat(3000)}`,
      "",
    ]) {
      expect(parseDeepLink(raw), raw).toBeNull();
    }
  });

  it("maps links to dashboard paths with escaped values", () => {
    expect(deepLinkPath({ kind: "agents" })).toBe("/dashboard/agents");
    expect(deepLinkPath({ kind: "thread", thread: "t_1" })).toBe("/dashboard/agents/t_1");
    expect(deepLinkPath({ kind: "new" })).toBe("/dashboard/agents/new");
    expect(deepLinkPath({ kind: "connect", code: "AB-CD" })).toBe("/dashboard/agents/connect?code=AB-CD");
  });

  it("finds the link in a second instance's argv", () => {
    expect(deepLinkFromArgv(["/opt/roll/roll-desktop", "--no-sandbox", "roll://agents/thread/t9"])).toEqual({ kind: "thread", thread: "t9" });
    expect(deepLinkFromArgv(["/opt/roll/roll-desktop", "roll://bad", "roll://agents"])).toEqual({ kind: "agents" });
    expect(deepLinkFromArgv(["/opt/roll/roll-desktop"])).toBeNull();
  });
});
