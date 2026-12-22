import { afterEach, describe, expect, it, vi } from "vitest";
import { accountsApi, activityText, peopleCsv, onReauthRequired, phishingResistant, sessionMethod, findPeople, dormant, testers, type Activity, type Invite, type User } from "./accounts-api";

describe("testers", () => {
  it("lists people still to sign in first, and marks accounts the allowed domains stop", () => {
    const user = (email: string, more: Partial<User> = {}): User => ({ id: `usr_${email}`, email, handle: email.split("@")[0], name: "", admin: false, disabled: false, created_at: 1, totp: false, identities: [], ...more });
    const invite = (email: string, more: Partial<Invite> = {}): Invite => ({ id: `inv_${email}`, email, admin: false, handle: null, created_by: "operator", created_at: 1, expires_at: 2_000, used_at: null, used_by: null, claims: false, ...more });
    const list = testers(
      [user("ada@roll.sh", { admin: true }), user("old@example.com"), user("gone@roll.sh", { disabled: true })],
      // One still open, one run out, one used, and one whose person signed in another way since.
      [invite("new@roll.sh"), invite("late@roll.sh", { expires_at: 500 }), invite("ada@roll.sh", { used_at: 3 }), invite("gone@roll.sh")],
      { domains: ["roll.sh"], open: false },
      1_000,
    );
    expect(list.map((t) => [t.email, t.state])).toEqual([
      ["new@roll.sh", "waiting"],
      ["late@roll.sh", "expired"],
      ["ada@roll.sh", "active"],
      ["old@example.com", "outside"],
      ["gone@roll.sh", "off"],
    ]);
    // In the beta the domains stop nobody.
    expect(testers([user("old@example.com")], [], { domains: ["roll.sh"], open: false, beta: true })[0].state).toBe("active");
  });
});

describe("activityText", () => {
  const e = (a: Partial<Activity>): Activity => ({ at: 0, action: "sign_in", actor: "usr_me", ok: true, status: 200, ...a });
  it("says what happened to your account, and by whom", () => {
    expect(activityText(e({ detail: { method: "github" } }), "usr_me")).toBe("Signed in with GitHub");
    expect(activityText(e({ detail: { method: "email", second_factor: "owed" } }), "usr_me")).toBe("Signed in with a link or code by email, then asked for your second factor");
    expect(activityText(e({ ok: false, detail: { method: "sso:sso_1", refused: "sso_required" } }), "usr_me")).toBe("A sign-in with your company's sign-in was refused (sso required)");
    expect(activityText(e({ action: "PATCH /v1/accounts/users/{id}", actor: "operator", detail: { set: { disabled: true } } }), "usr_me")).toBe("Your account was disabled by the operator");
    expect(activityText(e({ action: "PATCH /v1/accounts/users/{id}", actor: "usr_admin", detail: { set: { admin: true } } }), "usr_me")).toBe("An admin made you an admin");
    expect(activityText(e({ action: "scim.update", actor: "scim:sso_1", detail: { active: false } }), "usr_me")).toBe("Your company's provider deactivated your account");
    expect(activityText(e({ action: "DELETE /v1/accounts/me/totp" }), "usr_me")).toBe("Your authenticator app was turned off");
  });
});

describe("an export in the security log", () => {
  it("says so", () => {
    expect(activityText({ at: 0, action: "account.export", actor: "usr_me", ok: true, status: 200 }, "usr_me")).toBe("You exported your data");
  });
});

describe("second-factor resets in the security log", () => {
  const e = (a: Partial<Activity>): Activity => ({ at: 0, action: "sign_in", actor: "usr_me", ok: true, status: 200, ...a });
  it("say who asked and who decided", () => {
    expect(activityText(e({ action: "recovery.request" }), "usr_me")).toBe("You asked an admin to reset your second factor");
    expect(activityText(e({ action: "recovery.approve", actor: "usr_admin" }), "usr_me")).toBe("Your second factor was reset by an admin");
    expect(activityText(e({ action: "recovery.deny", actor: "operator" }), "usr_me")).toBe("The operator declined to reset your second factor");
  });
});

describe("refused changes in the security log", () => {
  const e = (a: Partial<Activity>): Activity => ({ at: 0, action: "sign_in", actor: "usr_me", ok: true, status: 200, ...a });
  it("say what was refused, never what it would have done", () => {
    expect(activityText(e({ action: "DELETE /v1/accounts/me/passkeys/{id}" }), "usr_me")).toBe("A passkey was removed");
    expect(activityText(e({ action: "DELETE /v1/accounts/me/passkeys/{id}", ok: false, status: 403 }), "usr_me")).toBe("Removing a passkey was refused");
    expect(activityText(e({ action: "POST /v1/accounts/me/totp", ok: false, status: 403 }), "usr_me")).toBe("Setting up an authenticator app was refused");
    expect(activityText(e({ action: "PATCH /v1/accounts/users/{id}", actor: "usr_admin", ok: false, status: 403, detail: { set: { admin: true } } }), "usr_me")).toBe("Making you an admin was refused");
  });
});

describe("sudo mode", () => {
  afterEach(() => {
    onReauthRequired(null);
    vi.unstubAllGlobals();
  });
  const answers = (...bodies: [number, unknown][]) => {
    const f = vi.fn();
    for (const [status, body] of bodies) f.mockResolvedValueOnce(new Response(JSON.stringify(body), { status }));
    vi.stubGlobal("fetch", f);
    return f;
  };
  it("asks the person to confirm, then runs the change once more", async () => {
    const f = answers([403, { error: "confirm it's you first", code: "reauth_required" }], [200, { id: "pk_1", name: "Phone" }]);
    const confirm = vi.fn(async () => {});
    onReauthRequired(confirm);
    await expect(accountsApi.renamePasskey("pk_1", "Phone")).resolves.toMatchObject({ name: "Phone" });
    expect(confirm).toHaveBeenCalledOnce();
    expect(f).toHaveBeenCalledTimes(2);
  });
  it("changes nothing when the person doesn't confirm, or nobody can ask", async () => {
    const f = answers([403, { error: "confirm it's you first", code: "reauth_required" }]);
    onReauthRequired(async () => {
      throw new Error("Not confirmed: nothing changed.");
    });
    await expect(accountsApi.removePasskey("pk_1")).rejects.toThrow("Not confirmed");
    expect(f).toHaveBeenCalledOnce();
    onReauthRequired(null);
    answers([403, { error: "confirm it's you first", code: "reauth_required" }]);
    await expect(accountsApi.removePasskey("pk_1")).rejects.toMatchObject({ code: "reauth_required" });
  });
});

describe("a provider's logout in the security log", () => {
  it("says the provider signed the person out", () => {
    expect(activityText({ at: 0, action: "session.end", actor: "sso:sso_okta", ok: true, status: 200 }, "usr_me")).toBe("Your company's provider signed you out (its back-channel logout)");
  });
});

describe("sessions", () => {
  it("say how they signed in, and which are phishing-resistant", () => {
    expect(sessionMethod({ method: "github" })).toBe("GitHub");
    expect(sessionMethod({ method: null })).toBeNull();
    expect([{ method: "email" }, { method: "email", passkey: true }, { method: "sso" }, { method: "passkey" }].map((s) => phishingResistant(s as never))).toEqual([false, true, true, true]);
  });
});

describe("findPeople", () => {
  const p = (handle: string, o: Partial<{ admin: boolean; disabled: boolean; totp: boolean; passkeys: number; last_active_at: number }> = {}) => ({ name: handle.toUpperCase(), handle, email: `${handle}@acme.test`, admin: false, disabled: false, totp: false, passkeys: 0, created_at: 0, last_active_at: Date.now(), ...o });
  const all = [p("ada", { admin: true, totp: true }), p("bob"), p("cy", { disabled: true }), p("dee", { passkeys: 1, last_active_at: 0 })];
  it("finds by name, handle or address, and filters", () => {
    expect(findPeople(all, "ACME.test", "everyone").length).toBe(4);
    expect(findPeople(all, "bo", "everyone").map((u) => u.handle)).toEqual(["bob"]);
    expect(findPeople(all, "", "admins").map((u) => u.handle)).toEqual(["ada"]);
    expect(findPeople(all, "", "no-second-factor").map((u) => u.handle)).toEqual(["bob"]);
    expect(findPeople(all, "", "turned-off").map((u) => u.handle)).toEqual(["cy"]);
    expect(findPeople(all, "", "dormant").map((u) => u.handle)).toEqual(["dee"]);
  });
});

describe("dormant", () => {
  it("is 90 days without using roll; unknown activity isn't dormant", () => {
    const day = 24 * 3600 * 1000, now = 1000 * day;
    expect(dormant({ last_active_at: now - 89 * day, created_at: 0, disabled: false }, now)).toBe(false);
    expect(dormant({ last_active_at: now - 91 * day, created_at: 0, disabled: false }, now)).toBe(true);
    expect(dormant({ last_active_at: null, created_at: now - 91 * day, disabled: false }, now)).toBe(false);
    expect(dormant({ last_active_at: now - 91 * day, created_at: 0, disabled: true }, now)).toBe(false);
  });
});

describe("peopleCsv", () => {
  it("is a row each, with formulas defused", () => {
    const u = { id: "usr_1", handle: "eve", name: "=HYPERLINK(\"x\")", email: "eve@acme.test", admin: false, disabled: false, created_at: 0, last_active_at: null, totp: true, passkeys: 2, identities: [] };
    const csv = peopleCsv([u]);
    const [head, row] = csv.trim().split("\n");
    expect(head).toBe("handle,name,email,admin,turned_off,authenticator_app,passkeys,dormant,last_active,created");
    expect(row).toBe(`"eve","'=HYPERLINK(""x"")","eve@acme.test","false","false","true","2","false","","1970-01-01T00:00:00.000Z"`);
  });
});
