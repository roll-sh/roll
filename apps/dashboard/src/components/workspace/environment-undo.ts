import { appsApi } from "@/lib/apps-api";
import { secretsApi } from "@/lib/secrets-api";
import { some } from "./settings/words";

export const UNSURE = "roll can't tell whether it was changed since";
/** Why an app's new environment isn't to be taken back: something happened in it besides its making. */
export async function touchedApp(app: string, env: string): Promise<string | undefined> {
  const [now, log] = await Promise.all([appsApi.environment(app, env), appsApi.activity(app)]);
  if (now.latest || now.active) return "It was deployed since";
  // Newest first. One that had this name before was deleted, and what's older was in that one.
  const all = log.filter((e) => e.environment === env);
  const before = all.findIndex((e) => e.kind === "audit.environment.removed");
  const here = before < 0 ? all : all.slice(0, before);
  // Its making is an entry itself. Without that one nobody can tell.
  if (here.length === 1 && here[0].kind === "audit.environment") return;
  return here.length ? "It was changed since" : UNSURE;
}

/** The same of the one in Secrets. `readers`: the apps that read it anyway, by their ids. */
export async function touchedSecrets(project: string, env: string, readers: readonly string[]): Promise<string | undefined> {
  const { secrets, breaks, confirm, needs_request } = await secretsApi(project).environmentDeletion(env);
  if (secrets) return `There ${secrets === 1 ? "is" : "are"} ${some(secrets, "value")} in it by now`;
  const other = breaks.find((b) => b.via !== "service" || b.environment !== env || !readers.includes(b.id ?? ""));
  if (other) return other.via === "service" && other.name ? `The app ${other.name} reads it` : "Something else uses it by now";
  if (needs_request || (confirm && !breaks.length)) return "It was protected since";
}
