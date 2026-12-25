/** Where a project's Secrets card stood in this browser before the project itself kept that (`secrets_at`). */
export function secretsSpot(project: string): { x: number; y: number } | null {
  try {
    return (JSON.parse(localStorage.getItem("roll.workspace.secrets-card") ?? "{}") as Record<string, { x: number; y: number }>)[project] ?? null;
  } catch {
    return null;
  }
}

const readers = new Set<() => void>();
/** Something about the secrets was changed on their page: the card counts again. */
export const secretsChanged = () => readers.forEach((read) => read());
export function onSecretsChanged(read: () => void) {
  readers.add(read);
  return () => void readers.delete(read);
}
