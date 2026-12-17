import { createFileRoute } from "@tanstack/react-router";
import { AppShell } from "@/components/app-shell";
import { ProfilePage } from "@/components/bots/my-profile";
import { pageHead } from "@/lib/head";

/** What the signed-in person's bots keep for them (docs/code/bots.md §7.9): theirs alone. */
export const Route = createFileRoute("/dashboard/settings/profile")({
  head: () => pageHead({ title: "Your profile" }),
  component: function ProfileRoute() {
    return (
      <AppShell crumb="Your profile">
        <ProfilePage />
      </AppShell>
    );
  },
});
