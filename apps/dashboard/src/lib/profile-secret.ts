import type { ProfileSecretRequest } from "./bots-api";
import { secretsApi } from "./secrets-api";

/**
 * A secret a bot asked to keep in its person's profile (docs/code/bots.md §7.9), written by the
 * person, in their own session, to the project and environment the card names (their own
 * `profile` project). The value goes nowhere else: not to roll code, the bot or the org.
 */
export async function saveProfileSecret(at: ProfileSecretRequest, value: string): Promise<void> {
  await secretsApi(at.project).set(at.environment, at.name, { value });
}

/** The names kept there, never their values. */
export async function profileSecretNames(at: { project: string; environment: string }): Promise<string[]> {
  return (await secretsApi(at.project).secrets(at.environment)).map((s) => s.key).sort();
}

/** Forget one: the person's own delete, in their own project. */
export async function forgetProfileSecret(at: { project: string; environment: string }, name: string): Promise<void> {
  await secretsApi(at.project).remove(at.environment, name);
}
