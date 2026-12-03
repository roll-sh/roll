/**
 * Where a project's Secrets card sits on its canvas. The workspace stores a spot per product
 * resource, and a project's secrets aren't one (every project has them): the card's spot is kept in
 * this browser, as staged additions are.
 */

const KEY = "roll.workspace.secrets-card";

export interface SecretsSpot {
  x: number;
  y: number;
  /** Put there by the person (dragged, or added from the list): it stays on a canvas with nothing else on it. */
  pinned?: boolean;
}

function all(): Record<string, SecretsSpot> {
  try {
    const raw = typeof localStorage === "undefined" ? null : localStorage.getItem(KEY);
    return raw ? (JSON.parse(raw) as Record<string, SecretsSpot>) : {};
  } catch {
    return {};
  }
}

export const secretsSpot = (project: string): SecretsSpot | null => all()[project] ?? null;

export function saveSecretsSpot(project: string, spot: SecretsSpot) {
  try {
    localStorage.setItem(KEY, JSON.stringify({ ...all(), [project]: spot }));
  } catch {
    // Private mode or no storage: the spot lasts until the page closes.
  }
}
