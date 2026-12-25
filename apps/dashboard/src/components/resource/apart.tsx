import { useContext, useSyncExternalStore, type ReactNode } from "react";
import { Catch, ErrorPanel } from "@/components/error-page";
import { Looking } from "@/lib/known";

const itself = (said: ReactNode) => said;
/**
 * Keeps what breaks in it to itself: one place of a page, or one card's page, and everything around it
 * goes on. Nothing is said while it's only drawn ahead, and opening it tries again.
 */
export function Apart({ children, around = itself }: { children: ReactNode; around?: (said: ReactNode) => ReactNode }) {
  const look = useContext(Looking);
  const up = useSyncExternalStore(look.subscribe, () => look.now, () => true);
  return (
    <Catch resetKey={up} fallback={(error, again) => around(
          up && (
            <div className="rp-broken">
              <ErrorPanel kind="content" error={error} onRetry={again} />
            </div>
          ),
        )}>
      {children}
    </Catch>
  );
}
