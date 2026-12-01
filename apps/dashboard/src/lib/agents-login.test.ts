import { describe, expect, it } from "vitest";
import { plainText, readLogin, signInCommand } from "./agents-login";

const AUTHORIZE =
  "https://claude.com/cai/oauth/authorize?code=true&client_id=9d1c250a-e61b-44d9-88ed-5944d1962f5e&response_type=code&redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback&scope=user%3Ainference&code_challenge=4_AhM&code_challenge_method=S256&state=ekix";

// What `claude auth login` 2.1 prints in a terminal: the link is an OSC 8 hyperlink around itself.
const CLAUDE = `Opening browser to sign in…\r\nIf the browser didn't open, visit: \x1b]8;;${AUTHORIZE}\x1b\\${AUTHORIZE}\x1b]8;;\x1b\\\r\nPaste code here if prompted > `;

// What `codex login --device-auth` prints (colours included).
const CODEX = `\x1b[1mWelcome to Codex\x1b[0m\r\n\r\nFollow these steps to sign in with ChatGPT using device code authorization:\r\n\r\n1. Open this link in your browser and sign in to your account\r\n   \x1b[94mhttps://auth.openai.com/codex/device\x1b[0m\r\n\r\n2. Enter this one-time code \x1b[90m(expires in 15 minutes)\x1b[0m\r\n   \x1b[94mDIWY-D7JO4\x1b[0m\r\n`;

describe("signing a provider in without its terminal", () => {
  it("runs a plain login: never Claude Code's first-run screens, and Codex's device code on a sandbox", () => {
    expect(signInCommand({ id: "claude" })).toBe("claude auth login");
    expect(signInCommand({ id: "codex" }, true)).toBe("codex login --device-auth");
    expect(signInCommand({ id: "codex" })).toBe("codex login");
    expect(signInCommand({ id: "acp:gemini" })).toBe("gemini auth login");
  });

  it("reads Claude's link once and that it waits for the code", () => {
    expect(plainText(CLAUDE)).toContain(`visit: ${AUTHORIZE}\n`);
    expect(readLogin("claude", CLAUDE)).toEqual({ url: AUTHORIZE, code: null, wantsCode: true, error: null });
    expect(readLogin("claude", `${CLAUDE}abc\r\nOAuth error: Invalid code\r\n`).error).toBe("OAuth error: Invalid code");
  });

  it("reads Codex's page and one-time code, and its error when device sign-in fails", () => {
    expect(readLogin("codex", CODEX)).toEqual({ url: "https://auth.openai.com/codex/device", code: "DIWY-D7JO4", wantsCode: false, error: null });
    const failed = "Error logging in with device code: error sending request for url (https://auth.openai.com/api/accounts/deviceauth/usercode)\r\n";
    expect(readLogin("codex", failed).error).toMatch(/^Error logging in with device code/);
  });
});
