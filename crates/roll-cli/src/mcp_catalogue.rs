//! MCP servers roll knows by name (docs/mcp.md, "Known servers"), for `roll mcp upstream add
//! --from <id>`: it only fills in what's registered (name, URL, auth). The server is reviewed and
//! pinned like any other; nothing is trusted because it's here.
//!
//! The dashboard's list is `apps/dashboard/src/lib/mcp-catalogue.ts`, where each entry names the
//! vendor's page it was read from. Change both together: a test below reads that file.

/// How roll gets its client at the vendor's authorization server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Client {
    /// roll registers itself when someone first connects (a client metadata document or dynamic
    /// registration, whichever the server takes).
    Auto,
    /// The vendor takes neither: the operator registers an app there and gives its client ID and
    /// secret (`--client-id`, `--client-secret-stdin`).
    Operator,
}

/// One server, always Streamable HTTP and each person's own sign-in (`oauth`).
pub struct Known {
    /// What it's registered as: its tools are listed as `<id>__<tool>`.
    pub id: &'static str,
    pub name: &'static str,
    pub url: &'static str,
    pub client: Client,
    /// The vendor's page about its MCP server.
    pub docs: &'static str,
    pub about: &'static str,
}

pub const KNOWN: &[Known] = &[
    Known { id: "github", name: "GitHub", url: "https://api.githubcopilot.com/mcp/", client: Client::Operator, docs: "https://github.com/github/github-mcp-server", about: "Repositories, issues, pull requests and Actions." },
    Known { id: "linear", name: "Linear", url: "https://mcp.linear.app/mcp", client: Client::Auto, docs: "https://linear.app/docs/mcp", about: "Find, create and update issues, projects and comments." },
    Known { id: "sentry", name: "Sentry", url: "https://mcp.sentry.dev/mcp", client: Client::Auto, docs: "https://mcp.sentry.dev/", about: "Search errors, read traces and triage issues." },
    Known {
        id: "atlassian",
        name: "Atlassian",
        url: "https://mcp.atlassian.com/v2/mcp",
        client: Client::Auto,
        docs: "https://support.atlassian.com/atlassian-rovo-mcp-server/docs/getting-started-with-the-atlassian-remote-mcp-server/",
        about: "Search and work across Jira, Confluence and Bitbucket.",
    },
    Known { id: "notion", name: "Notion", url: "https://mcp.notion.com/mcp", client: Client::Auto, docs: "https://developers.notion.com/guides/mcp/get-started-with-mcp", about: "Search the workspace, and write pages and databases." },
    Known { id: "stripe", name: "Stripe", url: "https://mcp.stripe.com", client: Client::Auto, docs: "https://docs.stripe.com/mcp", about: "The Stripe API, and search over Stripe's docs." },
    Known {
        id: "cloudflare",
        name: "Cloudflare",
        url: "https://mcp.cloudflare.com/mcp",
        client: Client::Auto,
        docs: "https://developers.cloudflare.com/agents/model-context-protocol/mcp-servers-for-cloudflare/",
        about: "The Cloudflare API, and Cloudflare's docs.",
    },
    Known { id: "supabase", name: "Supabase", url: "https://mcp.supabase.com/mcp", client: Client::Auto, docs: "https://supabase.com/docs/guides/getting-started/mcp", about: "Query and manage your Supabase projects." },
];

pub fn find(id: &str) -> Option<&'static Known> {
    KNOWN.iter().find(|k| k.id == id)
}

/// What `--from` takes, one server a line, for an error that says so.
pub fn listing() -> String {
    KNOWN.iter().map(|k| format!("\n  {:<12}{}", k.id, k.about)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The dashboard's list (apps/dashboard/src/lib/mcp-catalogue.ts) and this one must agree,
    /// field by field and in order.
    #[test]
    fn known_servers_match_the_dashboard() {
        let ts = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/dashboard/src/lib/mcp-catalogue.ts")).expect("mcp-catalogue.ts");
        let list = &ts[ts.find("KNOWN_SERVERS: readonly KnownServer[] = [").expect("KNOWN_SERVERS")..];
        let theirs: Vec<(String, String)> = list
            .lines()
            .filter_map(|l| {
                let (key, value) = l.trim().split_once(": ")?;
                let value = value.trim_end_matches(',').strip_prefix('"')?.strip_suffix('"')?;
                ["id", "name", "url", "transport", "auth", "client", "docs", "about"].contains(&key).then(|| (key.to_string(), value.to_string()))
            })
            .collect();
        let ours: Vec<(String, String)> = KNOWN
            .iter()
            .flat_map(|k| {
                let client = match k.client {
                    Client::Auto => "auto",
                    Client::Operator => "operator",
                };
                [("id", k.id), ("name", k.name), ("url", k.url), ("transport", "streamable-http"), ("auth", "oauth"), ("client", client), ("docs", k.docs), ("about", k.about)]
            })
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        assert_eq!(ours, theirs, "crates/roll-cli/src/mcp_catalogue.rs and apps/dashboard/src/lib/mcp-catalogue.ts differ");
    }
}
