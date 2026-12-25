import { accessApi } from "@/lib/access-api";
import { useKnown } from "@/lib/known";

/** Whether whoever is looking decides for the whole deployment (roll's admins and its operator); null until roll says. */
export function useIsAdmin(): boolean | null {
  const { value } = useKnown<{ kind: string }>("/v1/access", { read: accessApi.me });
  return value ? value.kind === "operator" : null;
}
