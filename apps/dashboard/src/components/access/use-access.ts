import { useCallback, useEffect, useRef, useState } from "react";
import { approvalsApi } from "@/lib/access-approvals";
import { getToken, operatorHeaders, subscribeToken } from "@/lib/code-token";
import { ApiError } from "@/lib/roll-api";

/**
 * Poll `fn` every `ms` while the page is visible, again when the signed-in token changes or `key`
 * does (what `fn` asks for: a list's page or search): what every access view shows is live (an
 * approval waits on it). Only the newest call's answer is kept.
 */
export function usePoll<T>(fn: () => Promise<T>, ms: number, key = "") {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);
  // The read answered 404: what it reads isn't there (revoked and removed, or a wrong link).
  const [missing, setMissing] = useState(false);
  const fnRef = useRef(fn);
  fnRef.current = fn;
  const latest = useRef(0);
  const refresh = useCallback(async () => {
    const call = ++latest.current;
    try {
      const d = await fnRef.current();
      if (call !== latest.current) return;
      setData(d);
      setError(null);
      setMissing(false);
    } catch (e) {
      if (call !== latest.current) return;
      setError(e instanceof Error ? e.message : String(e));
      setMissing(e instanceof ApiError && e.status === 404);
    }
  }, []);
  useEffect(() => {
    let alive = true;
    let timer: ReturnType<typeof setTimeout>;
    const loop = async () => {
      if (document.visibilityState === "visible") await refresh();
      if (alive) timer = setTimeout(loop, ms);
    };
    void loop();
    const off = subscribeToken(() => void refresh());
    return () => {
      alive = false;
      clearTimeout(timer);
      off();
    };
  }, [ms, refresh, key]);
  return { data, error, missing, refresh };
}

/** The approvals waiting right now (the tab's and the header's badge), polled while the operator's. */
export function usePending(ms = 5000) {
  const [can, setCan] = useState(mayManageAccess);
  useEffect(() => subscribeToken(() => setCan(mayManageAccess())), []);
  const { data } = usePoll(() => (can ? approvalsApi.approvals("pending") : Promise.resolve([])), ms);
  return can ? (data ?? []) : [];
}

export const usePendingCount = (ms = 5000) => usePending(ms).length;

/**
 * Whether this browser acts as the operator: signed in with the operator's token, or not signed
 * in at all (an open daemon). A roll code owner token never asks for approvals (it'd only get 401s).
 */
function mayManageAccess() {
  return !getToken() || Object.keys(operatorHeaders()).length > 0;
}

