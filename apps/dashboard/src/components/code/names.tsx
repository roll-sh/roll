import { Check, LoaderCircle, X } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { codeApi, isNotFound, validOwnerName, validRepoName } from "@/lib/code-api";

export type NameState = "idle" | "checking" | "available" | "taken" | "reserved" | "invalid" | "kept_for" | "unknown";

export interface NameStatus {
  state: NameState;
  message: string | null;
  /** `kept_for`: the domain whose owner the name is for. */
  domain?: string | null;
}

const DEBOUNCE_MS = 300;

/** Debounced availability: a local syntax check first, then `check` once typing pauses. */
function useAvailability(key: string, valid: boolean, invalidMessage: string, check: () => Promise<NameStatus>) {
  const [status, setStatus] = useState<NameStatus>({ state: "idle", message: null });
  const [round, setRound] = useState(0);
  useEffect(() => {
    if (!key) {
      setStatus({ state: "idle", message: null });
      return;
    }
    if (!valid) {
      setStatus({ state: "invalid", message: invalidMessage });
      return;
    }
    let alive = true;
    setStatus({ state: "checking", message: null });
    const t = setTimeout(() => {
      check().then(
        (s) => alive && setStatus(s),
        () => alive && setStatus({ state: "unknown", message: "Couldn't check right now" }),
      );
    }, DEBOUNCE_MS);
    return () => {
      alive = false;
      clearTimeout(t);
    };
  }, [key, valid, invalidMessage, round]);
  /** Ask again about the same name. */
  const again = useCallback(() => setRound((n) => n + 1), []);
  return { ...status, again };
}

/** Owner names share one global namespace with roll's own routes. */
export function useOwnerName(name: string) {
  return useAvailability(name, validOwnerName(name), "only a–z, 0–9 and single hyphens, up to 39", async () => {
    const r = await codeApi.checkName(name);
    if (r.available) return { state: "available", message: null };
    const state = r.reason ?? "taken";
    return {
      state,
      domain: r.domain,
      message: r.message ?? (state === "reserved" ? "reserved by roll" : state === "taken" ? "already taken" : null),
    };
  });
}

/** Repo names are unique per owner, case-insensitively. */
export function useRepoName(owner: string, name: string) {
  return useAvailability(
    owner ? `${owner}/${name}` : "",
    !!name && validRepoName(name),
    "only letters, digits, ., - and _ (not ending in .git)",
    async () => {
      try {
        const r = await codeApi.repo(`${owner}/${name}`);
        return { state: "taken", message: `${r.full_name} already exists` };
      } catch (e) {
        if (isNotFound(e)) return { state: "available", message: null };
        throw e;
      }
    },
  );
}

/** One crisp line under a name field. */
export function NameHint({ status, available = "available" }: { status: NameStatus; available?: string }) {
  const { state, message } = status;
  if (state === "idle") return <span className="block h-4" />;
  if (state === "checking")
    return (
      <span className="flex h-4 items-center gap-1 text-[11px] text-subtle">
        <LoaderCircle className="size-3.5 animate-spin motion-reduce:animate-none" /> checking
      </span>
    );
  if (state === "available")
    return (
      <span className="flex h-4 items-center gap-1 text-[11px] text-ok">
        <Check className="size-3.5" /> {available}
      </span>
    );
  if (state === "unknown") return <span className="block h-4 text-[11px] text-subtle">{message}</span>;
  return (
    <span className="flex h-4 items-center gap-1 text-[11px] text-danger">
      <X className="size-3.5" />
      <span className="truncate">{message ?? state}</span>
    </span>
  );
}
