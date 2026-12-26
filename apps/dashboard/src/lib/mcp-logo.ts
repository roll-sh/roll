import type { Logo } from "./logos";

const vendors: Record<string, Logo> = {
  "githubcopilot.com": "github",
  "github.com": "github",
  "linear.app": "linear",
  "sentry.dev": "sentry",
  "sentry.io": "sentry",
  "atlassian.com": "atlassian",
  "notion.com": "notion",
  "stripe.com": "stripe",
  "cloudflare.com": "cloudflare",
  "supabase.com": "supabase",
};

/** The logo of whose MCP server this is, by its address and never by the name somebody gave it: one called "stripe" elsewhere isn't Stripe's. */
export function mcpLogo(address: string): Logo | undefined {
  if (!URL.canParse(address)) return undefined;
  const host = new URL(address).hostname;
  return Object.entries(vendors).find(([domain]) => host === domain || host.endsWith("." + domain))?.[1];
}
