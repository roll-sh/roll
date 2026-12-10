import { DotField, HorizonMark } from "@roll/brand";
import { useLocation } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { Link } from "@/components/link";
import { ROLL_API } from "@/lib/queues-api";
import { AppShell } from "../app-shell";
import { useMarkState } from "../mark-state";
import { useLoadingMark } from "./hooks";
import { ErrorNote } from "./ui";
import { AdminsOnly, adminsOnlyText, Connecting, Offline as SharedOffline } from "../ui";

const tabs = [
  { label: "Overview", href: "/dashboard/queues" },
  { label: "Vhosts", href: "/dashboard/queues/vhosts" },
  { label: "Queues", href: "/dashboard/queues/queues" },
  { label: "Exchanges", href: "/dashboard/queues/exchanges" },
  { label: "Connections", href: "/dashboard/queues/connections" },
  { label: "Policies", href: "/dashboard/queues/policies" },
  { label: "Users", href: "/dashboard/queues/users" },
  { label: "Usage", href: "/dashboard/queues/usage" },
  { label: "Migrate", href: "/dashboard/queues/migrate" },
];

function Tabs() {
  const pathname = useLocation({ select: (l) => l.pathname });
  return (
    <nav className="-mx-1 mt-5 flex gap-1 overflow-x-auto scroll-fade-x border-b border-line" aria-label="Queues sections">
      {tabs.map((t) => {
        const active = t.href === "/dashboard/queues" ? pathname === t.href : pathname.startsWith(t.href);
        return (
          <Link
            key={t.href}
            href={t.href}
            aria-current={active ? "page" : undefined}
            className={`-mb-px shrink-0 border-b px-2.5 pt-1 pb-2.5 text-[13px] transition ${
              active ? "border-fg text-fg" : "border-transparent text-muted hover:text-fg"
            }`}
          >
            {t.label}
          </Link>
        );
      })}
    </nav>
  );
}

/** Frame shared by every queues page: app shell, title, section tabs, offline and error states. */
export function QueuesShell({
  title,
  description,
  crumb,
  actions,
  meta,
  loading = false,
  offline = false,
  error,
  onDismissError,
  children,
}: {
  title: ReactNode;
  description?: ReactNode;
  crumb?: string;
  actions?: ReactNode;
  meta?: ReactNode;
  loading?: boolean;
  offline?: boolean;
  error?: string | null;
  onDismissError?: () => void;
  children: ReactNode;
}) {
  useLoadingMark(loading && !offline);
  return (
    <AppShell crumb={crumb ? `Queues / ${crumb}` : "Queues"} actions={offline || adminsOnlyText(error) ? undefined : actions}>
      <div className="flex flex-wrap items-end justify-between gap-3">
        <div className="min-w-0">
          <h1 className="truncate text-2xl font-semibold tracking-[-0.04em]">{title}</h1>
          {description && <p className="mt-1 text-[13px] text-muted">{description}</p>}
        </div>
        {meta && <div className="font-mono text-[11px] text-subtle">{meta}</div>}
      </div>
      <Tabs />
      {/* A person roll's gate refuses: what's true, not its raw sentence over a console that can't work. */}
      {adminsOnlyText(error) ? (
        <div className="mt-6">
          <AdminsOnly what="Queues" />
        </div>
      ) : (
        <>
          {error && (
            <div className="mt-4">
              <ErrorNote error={error} onClose={onDismissError} />
            </div>
          )}
          {offline ? (
            <QueuesOffline />
          ) : loading ? (
            <Connecting shape="list" />
          ) : (
            <div className="mt-6 space-y-4">{children}</div>
          )}
        </>
      )}
    </AppShell>
  );
}

/** Shown when rolld (and so the queues API) can't be reached. */
export function QueuesOffline() {
  return (
    <SharedOffline what="roll queues">
      <p>
        Queues start with rolld (AMQP on <span className="font-mono">127.0.0.1:55672</span>, user <span className="font-mono">guest</span>). Running it elsewhere? Set <code className="font-mono">ROLL_API=host:port</code> for rolld and <code className="font-mono">VITE_ROLL_API=http://host:port</code> for the dashboard, and check queues aren&apos;t off (<code className="font-mono">--no-queues</code>, <code className="font-mono">ROLL_QUEUES_DISABLED</code>).
      </p>
    </SharedOffline>
  );
}
