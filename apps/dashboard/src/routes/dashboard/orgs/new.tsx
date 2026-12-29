import { createFileRoute, useNavigate } from "@tanstack/react-router";
import { AppShell } from "@/components/app-shell";
import { NewOrg } from "@/components/orgs/new-org";
import { openOrg } from "@/components/orgs/org-sheet-open";
import { setScope, type Scope } from "@/lib/org-scope";
import { pageHead } from "@/lib/head";

/** Making an organisation (docs/orgs.md) by its address: links from public pages and ⌘K. In the app it's a sheet (`OrgSheet`). */
export const Route = createFileRoute("/dashboard/orgs/new")({
  head: () => pageHead({ title: "New organisation" }),
  component: function NewOrgRoute() {
    const navigate = useNavigate();
    return (
      <AppShell crumb="New organisation">
        <div className="mx-auto w-full max-w-lg pt-6">
          <h1 className="text-2xl font-semibold tracking-[-0.04em]">New organisation</h1>
          <p className="mt-1 mb-6 text-[13px] text-muted">Share projects and bots with other people.</p>
          <NewOrg
            onMade={(org) => {
              setScope(org.id as Scope);
              openOrg(org.id);
              void navigate({ href: "/dashboard" });
            }}
          />
        </div>
      </AppShell>
    );
  },
});
