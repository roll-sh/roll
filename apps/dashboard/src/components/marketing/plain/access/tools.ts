/** Some of roll's tools by their real names (crates/roll-mcp/src/tools.rs), with the words people have for what they do. */
const TOOLS: Record<string, string> = {
  redis_create_database: "make new create redis cache database",
  redis_command: "run command redis key",
  redis_create_branch: "copy branch redis",
  redis_restore: "restore back redis hour earlier undo",
  redis_delete_database: "delete remove redis",
  redis_usage: "redis cost much usage",
  apps_create_service: "make new app website host",
  apps_deploy: "deploy online live ship publish release put app website",
  apps_wait_deploy: "deploy online ready put",
  apps_rollback_previous: "back undo last previous version rollback broke",
  apps_list_deploys: "versions deploys last list history",
  apps_logs: "logs failing broken why wrong error app",
  apps_errors: "errors failing broken why crash wrong app",
  apps_explain_deploy: "why failed failing deploy broken wrong",
  apps_metrics: "slow memory cpu busy visitors traffic",
  apps_analytics: "visitors who visiting traffic people came website",
  apps_add_domain: "domain address own name website",
  apps_set_variables: "variable setting environment",
  apps_restart: "restart app stuck again",
  apps_run_cron: "cron run job schedule",
  previews_create: "preview try change see",
  previews_share: "share preview link send friend",
  previews_list_notes: "notes feedback preview said",
  previews_reset: "reset preview data fresh",
  previews_ask_bot: "fix bot note preview",
  search_create_cluster: "make new create search",
  search_query: "search find look",
  search_put_synonyms: "synonyms search words mean",
  search_slowlog: "slow search",
  secrets_list: "secrets keys list",
  secrets_set: "secret save store key password",
  secrets_rotate: "rotate secret password change new leaked",
  secrets_find: "where key used secret find",
  secrets_scan: "scan leaked committed secret",
  workspace_create_project: "make new project",
  workspace_invite_member: "invite add friend teammate colleague person someone",
  workspace_list_members: "who team members people list",
  workspace_get_org_billing: "bill cost much pay spend money month",
  agents_create_sandbox: "computer sandbox machine make new",
  agents_run_sandbox_command: "run command sandbox computer tests",
  agents_list_threads: "agents doing working list",
  code_search: "search code find function",
  code_read_file: "read file code",
  code_blame: "who wrote line code",
  code_log: "history commits code changed",
  access_whoami: "who am allowed may",
  access_activity: "what happened did activity agent",
  access_request_access: "ask allowed permission more",
};
export const NAMES = Object.keys(TOOLS);

const SMALL = new Set(["a", "an", "the", "my", "is", "it", "to", "of", "for", "in", "on", "and", "me", "i", "please", "can", "you", "are", "s", "t", "do", "does", "did", "how", "with", "that", "this"]);

/** The three drawers a wish opens: the ones that share the most words with it, near ones only. */
export function toolsFor(wish: string): string[] {
  const words = wish.toLowerCase().split(/[^a-z]+/).filter((w) => w && !SMALL.has(w));
  if (!words.length) return [];
  const scored = NAMES.map((name) => {
    const own = [...name.split("_"), ...TOOLS[name].split(" ")];
    let points = 0;
    for (const w of words) if (own.some((o) => o === w)) points += 2;
      else if (w.length > 3 && own.some((o) => o.length > 3 && (o.startsWith(w) || w.startsWith(o)))) points += 1.5;
    return { name, points };
  }).filter((t) => t.points);
  const best = Math.max(0, ...scored.map((t) => t.points));
  return scored.filter((t) => t.points >= best * 0.6).sort((a, b) => b.points - a.points).slice(0, 3).map((t) => t.name);
}
