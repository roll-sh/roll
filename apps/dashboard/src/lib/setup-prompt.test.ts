import { describe, expect, it } from "vitest";
import { setupPrompt } from "./setup-prompt";

describe("the setup prompt", () => {
  const token = "rlt_s3cretS3cretS3cret";
  const prompt = setupPrompt({
    origin: "https://roll.example/",
    api: "https://api.roll.example/",
    token,
    grant: { id: "grt_1", name: "agent setup 2026-11-30", expires_at: Date.UTC(2026, 11, 30) },
    allows: "Read and write everywhere.",
  });

  it("gives the agent the API, the MCP server in search mode and the installer, and the token in one place only", () => {
    expect(prompt).toContain("API: https://api.roll.example\n");
    // Search mode: a handful of tools, never the whole list.
    expect(prompt).toContain("MCP server: https://api.roll.example/v1/mcp?tools=search\n");
    expect(prompt).toContain("https://roll.example/install.sh");
    expect(prompt).toContain("ROLL_API_URL=https://api.roll.example\n");
    expect(prompt).toContain("https://roll.example/dashboard/access/tokens/grt_1");
    expect(prompt).toContain("stops working on 2026-12-30T00:00:00.000Z");
    // Once, on its own line: never in a URL, a command or the env file's example.
    expect(prompt.split(token)).toHaveLength(2);
    expect(prompt).toContain(`\nToken: ${token}\n`);
  });
});
