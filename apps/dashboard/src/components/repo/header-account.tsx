import { Suspense } from "react";
import { Link } from "@/components/link";
import { appHref } from "@/lib/app-path";
import { useSigninHref } from "@/lib/signin-href";
import { useViewer } from "@/lib/viewer";
import { ACTION_GO, ACTION_QUIET } from "../header-actions";
import { onDemand } from "../on-demand";
import { Portrait } from "./avatar";

const AvatarMenu = onDemand(() => import("./avatar-menu").then((m) => m.AvatarMenu));

/**
 * The public header's right end, as the marketing header has it (components/header-actions.ts):
 * Sign in and Get started for someone signed out; Dashboard and their portrait's menu (profile,
 * organisations, the app, settings, sign out) once signed in. While the browser's hint says
 * someone's there and the API hasn't answered, the portrait keeps its place (no shift when it
 * arrives); the menu's code loads for someone signed in only, behind the portrait itself.
 */
export function HeaderAccount() {
  const viewer = useViewer();
  const signin = useSigninHref();
  if (viewer.status === "anonymous") {
    return (
      <div className="flex shrink-0 items-center gap-2">
        <Link href={signin} className={ACTION_QUIET}>
          Sign in
        </Link>
        <Link href={appHref()} className={`${ACTION_GO} max-sm:hidden`}>
          Get started
        </Link>
      </div>
    );
  }
  return (
    <div className="flex shrink-0 items-center gap-2.5">
      <Link href={appHref()} className={`${ACTION_QUIET} max-sm:hidden`}>
        Dashboard
      </Link>
      {viewer.status === "signed_in" ? (
        <Suspense fallback={<Portrait name={viewer.handle ?? (viewer.user?.name || "Operator")} size={28} />}>
          <AvatarMenu viewer={viewer} />
        </Suspense>
      ) : (
        <span aria-hidden className="size-7 rounded-full bg-panel-2" />
      )}
    </div>
  );
}
