/**
 * MCP servers roll knows by name (docs/mcp.md, "Known servers"): vendors that publish an official
 * remote MCP server with OAuth. An entry only fills in the register form (`POST /v1/mcp/upstreams`:
 * name, URL, auth); the server is reviewed and pinned like any other, and nothing is trusted
 * because it's here. Each URL is as the vendor's own page writes it (the comment above it).
 *
 * `crates/roll-cli/src/mcp_catalogue.rs` is the same list for `roll mcp upstream add --from`;
 * change both together (a test there reads this file, one field per line).
 */

export interface KnownServer {
  /** What it's registered as: its tools are listed as `<id>__<tool>`. */
  id: string;
  /** The vendor's own name for it. */
  name: string;
  /** Its Streamable HTTP endpoint. */
  url: string;
  transport: "streamable-http";
  /** Each person signs in with their own account there. */
  auth: "oauth";
  /**
   * How roll gets its client at the vendor's authorization server. `auto`: roll registers itself
   * when someone first connects (a client metadata document or dynamic registration, whichever
   * the server takes). `operator`: the vendor takes neither, so the operator registers an app
   * there and enters its client ID and secret.
   */
  client: "auto" | "operator";
  /** The vendor's page about its MCP server. */
  docs: string;
  /** What it's for, in a few words. */
  about: string;
}

export const KNOWN_SERVERS: readonly KnownServer[] = [
  // https://github.com/github/github-mcp-server/blob/main/docs/host-integration.md
  // ("Dynamic Client Registration is NOT supported"; each host configures a GitHub App or OAuth App)
  {
    id: "github",
    name: "GitHub",
    url: "https://api.githubcopilot.com/mcp/",
    transport: "streamable-http",
    auth: "oauth",
    client: "operator",
    docs: "https://github.com/github/github-mcp-server",
    about: "Repositories, issues, pull requests and Actions.",
  },
  // https://linear.app/docs/mcp (OAuth 2.1 with dynamic client registration)
  {
    id: "linear",
    name: "Linear",
    url: "https://mcp.linear.app/mcp",
    transport: "streamable-http",
    auth: "oauth",
    client: "auto",
    docs: "https://linear.app/docs/mcp",
    about: "Find, create and update issues, projects and comments.",
  },
  // https://mcp.sentry.dev/ (docs.sentry.io/product/sentry-mcp/ points there; "All connections use OAuth")
  {
    id: "sentry",
    name: "Sentry",
    url: "https://mcp.sentry.dev/mcp",
    transport: "streamable-http",
    auth: "oauth",
    client: "auto",
    docs: "https://mcp.sentry.dev/",
    about: "Search errors, read traces and triage issues.",
  },
  // https://support.atlassian.com/atlassian-rovo-mcp-server/docs/getting-started-with-the-atlassian-remote-mcp-server/
  // (v2 is current; OAuth 2.1)
  {
    id: "atlassian",
    name: "Atlassian",
    url: "https://mcp.atlassian.com/v2/mcp",
    transport: "streamable-http",
    auth: "oauth",
    client: "auto",
    docs: "https://support.atlassian.com/atlassian-rovo-mcp-server/docs/getting-started-with-the-atlassian-remote-mcp-server/",
    about: "Search and work across Jira, Confluence and Bitbucket.",
  },
  // https://developers.notion.com/guides/mcp/build-mcp-client (OAuth with PKCE; dynamic registration or a client metadata document)
  {
    id: "notion",
    name: "Notion",
    url: "https://mcp.notion.com/mcp",
    transport: "streamable-http",
    auth: "oauth",
    client: "auto",
    docs: "https://developers.notion.com/guides/mcp/get-started-with-mcp",
    about: "Search the workspace, and write pages and databases.",
  },
  // https://docs.stripe.com/mcp (OAuth per the MCP authorization spec)
  {
    id: "stripe",
    name: "Stripe",
    url: "https://mcp.stripe.com",
    transport: "streamable-http",
    auth: "oauth",
    client: "auto",
    docs: "https://docs.stripe.com/mcp",
    about: "The Stripe API, and search over Stripe's docs.",
  },
  // https://developers.cloudflare.com/agents/model-context-protocol/mcp-servers-for-cloudflare/
  // (the Cloudflare API server, "the only MCP server you need"; OAuth)
  {
    id: "cloudflare",
    name: "Cloudflare",
    url: "https://mcp.cloudflare.com/mcp",
    transport: "streamable-http",
    auth: "oauth",
    client: "auto",
    docs: "https://developers.cloudflare.com/agents/model-context-protocol/mcp-servers-for-cloudflare/",
    about: "The Cloudflare API, and Cloudflare's docs.",
  },
  // https://supabase.com/docs/guides/getting-started/mcp (OAuth with dynamic client registration by default)
  {
    id: "supabase",
    name: "Supabase",
    url: "https://mcp.supabase.com/mcp",
    transport: "streamable-http",
    auth: "oauth",
    client: "auto",
    docs: "https://supabase.com/docs/guides/getting-started/mcp",
    about: "Query and manage your Supabase projects.",
  },
];

export const knownServer = (id: string): KnownServer | undefined => KNOWN_SERVERS.find((k) => k.id === id);
