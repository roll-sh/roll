import type { Environment } from "@/lib/secrets-api";
import type { ResourceView } from "@/lib/workspace-resources";

/** What the canvas knows of the project's secrets: its standard environments in order, and what's wrong. */
export interface SecretsSummary {
  envs: Environment[];
  /** What can't wait, as its page counts it: what Health found, and the syncs that don't get there. */
  serious: number;
}

/** What the card says of them, and the top row of their page. */
export function secretsSay({ envs, serious }: SecretsSummary): Pick<ResourceView, "sub" | "state" | "stateLabel"> {
  const total = envs.reduce((n, e) => n + e.secrets, 0);
  return {
    sub: "Variables and secrets",
    state: serious ? "failed" : total ? "online" : "idle",
    stateLabel: serious ? `${serious} to fix` : total ? "Nothing to fix" : "No secrets yet",
  };
}
