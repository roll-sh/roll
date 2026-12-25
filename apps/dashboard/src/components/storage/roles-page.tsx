import { Link } from "@/components/link";
import { AppShell } from "../app-shell";
import { AdminsOnly, Connecting, ErrorNote, Offline } from "../ui";
import { OperatorOnlyNote, StorageIdentity, useConsoleSession } from "./console";
import { RolesTab } from "./roles";
import { useStorage } from "./shared";

/** Operator: roles of every bucket, for short-lived access. One bucket's are in its settings too, by name. */
export function StorageRoles() {
  const session = useConsoleSession();
  const { buckets, offline, denied, admins } = useStorage();
  return (
    <AppShell
      crumb={
        <>
          <Link href="/dashboard/storage/-/all" className="text-muted hover:text-fg">
            Storage
          </Link>{" "}
          <span className="text-subtle">/</span> roles
        </>
      }
    >
      <div className="mb-6 flex flex-wrap items-end justify-between gap-3">
        <div>
          <h1 className="text-2xl font-semibold tracking-[-0.04em]">Roles</h1>
          <p className="mt-1 text-[13px] text-muted">A role gives an app, a job or a browser access for a while, in place of a key that lasts.</p>
        </div>
        <StorageIdentity />
      </div>
      {session ? <OperatorOnlyNote what="Managing roles" /> : admins ? <AdminsOnly what="Storage" /> : offline && !buckets ? <Offline /> : !buckets ? <Connecting /> : denied ? <ErrorNote error={denied} /> : <RolesTab buckets={buckets} />}
    </AppShell>
  );
}
