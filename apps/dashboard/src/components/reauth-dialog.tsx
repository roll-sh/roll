import { Suspense, useEffect, useState } from "react";
import { onReauthRequired, type ReauthReason } from "@/lib/reauth";
import { onDemand, useWarm } from "./on-demand";

/** A call that waits for a proof: why, which call it was, what the person pressed (`toDo`), and how to let it go on or refuse it. */
export interface Asked {
  id: number;
  why: ReauthReason;
  asked?: string;
  what?: string;
  resolve: () => void;
  reject: (e: Error) => void;
}

const Box = onDemand(() => import("./reauth-box").then((m) => m.ReauthBox));
const WARM = [Box];
let asks = 0;

/**
 * Sudo mode (docs/accounts.md): when a change to how the account is reached needs a recent proof,
 * or a protected environment's step-up does (docs/secrets.md), this asks the person to confirm it's
 * them, then the call runs again on its own. Mounted once, by the app shell or by a page that has
 * none around it (the consent screen, a device's code); the box itself (reauth-box.tsx) loads once
 * the page is idle, or when it's first asked for.
 */
export function ReauthDialog() {
  const [pending, setPending] = useState<Asked | null>(null);
  useWarm(WARM, true);
  useEffect(() => {
    onReauthRequired((why, asked, what) => new Promise<void>((resolve, reject) => setPending({ id: ++asks, why, asked, what, resolve, reject })));
    return () => onReauthRequired(null);
  }, []);
  if (!pending) return null;
  return (
    <Suspense fallback={null}>
      <Box key={pending.id} pending={pending} onGone={() => setPending((p) => (p === pending ? null : p))} />
    </Suspense>
  );
}
