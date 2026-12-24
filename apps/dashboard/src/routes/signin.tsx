import { createFileRoute } from "@tanstack/react-router";
import { useEffect } from "react";
import { SignInPage } from "@/components/signin";
import { pageHead } from "@/lib/head";

export const Route = createFileRoute("/signin")({
  head: () => pageHead({ title: "Sign in" }),
  component: Page,
});

function Page() {
  const s = Route.useSearch() as Record<string, string | undefined>;
  if (s.step === "confirmed") return <Confirmed />;
  return <SignInPage invite={s.invite} link={s.link} step={s.step} returnTo={s.return_to} error={s.error} />;
}

/** Where the small window of a confirmation ends up (components/reauth-dialog.tsx). */
function Confirmed() {
  useEffect(() => window.close(), []);
  return <main className="grid min-h-svh place-items-center bg-bg px-4 text-center text-[14px] text-muted">Confirmed. You can close this window.</main>;
}
