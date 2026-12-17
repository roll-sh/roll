import { secretsApi } from "./secrets-api";
import { workspaceApi } from "./workspace-api";

/**
 * A secret a bot asked to keep in its person's profile (docs/code/bots.md §7.9), written by the
 * person, in their own session, to the roll secrets project named `profile` in their own space
 * (made on the first save; docs/secrets.md). The value goes nowhere else: not to roll code, the
 * bot or the org. Its first environment holds it.
 */
export async function saveProfileSecret(name: string, value: string): Promise<void> {
  const projects = await workspaceApi.projects();
  const own = projects.find((p) => p.name === "profile" && p.owner?.startsWith("usr_")) ?? (await workspaceApi.create("profile", { description: "Your own secrets: what your bots keep for you." }));
  const s = secretsApi(own.id);
  const env = (await s.environments())[0]?.slug;
  if (!env) throw new Error("Your profile project has no environment to keep it in yet.");
  await s.set(env, name, { value });
}
