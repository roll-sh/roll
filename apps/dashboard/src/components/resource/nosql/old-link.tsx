import { useLayoutEffect } from "react";
import { useRouter } from "@tanstack/react-router";
import { AppShell } from "@/components/app-shell";
import { SkeletonCrumb } from "@/components/loading";
import { hrefNow } from "./old-links";

/** The address a database's page had before. Its tab stands behind the `#`, which no server is told, so it leads on from here. */
export function OldLink({ id }: { id: string }) {
  const router = useRouter();
  useLayoutEffect(() => void router.navigate({ href: hrefNow(window.location.hash, id), replace: true }), [router, id]);
  return (
    <AppShell bleed crumb={<SkeletonCrumb />}>
      {null}
    </AppShell>
  );
}
