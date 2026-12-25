import { useSyncExternalStore } from "react";
import { Link } from "@/components/link";
import { useKnown } from "@/lib/known";
import { accountsApi, getAccount, getSession, subscribe, type StorageAccount } from "@/lib/storage-session";

const acting = () => (getSession() ? null : getAccount());
/** Whose buckets these are, where that isn't the default account: Accounts keeps the choice in this browser until it's changed back. */
export function Acting() {
  const id = useSyncExternalStore(subscribe, acting, () => null);
  const of = useKnown<StorageAccount>(id && `/v1/storage/accounts/${id}`, { read: () => accountsApi.get(id!) }).value;
  if (!id) return null;
  const name = of?.alias ?? of?.name;
  return (
    <p className="rp-note" role="status">
      <span>{name ? `You're in the storage account ${name} (${id})` : `You're in the storage account ${id}`}</span>
      <Link href="/dashboard/storage/-/accounts" className="rp-app">
        Change
      </Link>
    </p>
  );
}
