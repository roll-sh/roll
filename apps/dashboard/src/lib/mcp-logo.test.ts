import { expect, it } from "vitest";
import { KNOWN_SERVERS } from "./mcp-catalogue";
import { mcpLogo } from "./mcp-logo";

it("gives every server roll knows its logo, and nobody else's address one", () => {
  expect(KNOWN_SERVERS.filter((s) => !mcpLogo(s.url)).map((s) => s.name)).toEqual([]);
  for (const other of ["https://mcp.stripe.com.example.org/mcp", "https://notstripe.com", "https://mcp.acme.com/stripe.com", "stripe"]) expect(mcpLogo(other)).toBeUndefined();
});
