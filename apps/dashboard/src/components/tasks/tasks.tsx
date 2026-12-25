import { DotField, HorizonMark } from "@roll/brand";
import { Suspense, useCallback, useEffect, useState } from "react";
import { tasks, TASKS_API, TasksApiError, type TasksHealth } from "@/lib/tasks-api";
import { AppShell } from "../app-shell";
import { SkeletonPanel } from "../loading";
import { onDemand, useWarm } from "../on-demand";
import { OverviewTab } from "./overview";
import { ActionsProvider, DetailProvider, useActions, type Detail } from "./ui";
import { AdminsOnly, Connecting, Offline as SharedOffline } from "../ui";

// Every tab but Overview, and the drawers a row opens, load when first shown or once the page is
// idle.
const MessagesTab = onDemand(() => import("./messages").then((m) => m.MessagesTab));
const MessageDrawer = onDemand(() => import("./messages").then((m) => m.MessageDrawer));
const QueuesTab = onDemand(() => import("./queues").then((m) => m.QueuesTab));
const TopicsTab = onDemand(() => import("./topics").then((m) => m.TopicsTab));
const SchedulesTab = onDemand(() => import("./schedules").then((m) => m.SchedulesTab));
const DlqTab = onDemand(() => import("./dlq").then((m) => m.DlqTab));
const FunctionsTab = onDemand(() => import("./functions").then((m) => m.FunctionsTab));
const RunDrawer = onDemand(() => import("./functions").then((m) => m.RunDrawer));
const EventsTab = onDemand(() => import("./events").then((m) => m.EventsTab));
const EventDrawer = onDemand(() => import("./events").then((m) => m.EventDrawer));
const SettingsTab = onDemand(() => import("./settings").then((m) => m.SettingsTab));
const TAB_CODE = [MessagesTab, MessageDrawer, QueuesTab, TopicsTab, SchedulesTab, DlqTab, FunctionsTab, RunDrawer, EventsTab, EventDrawer, SettingsTab];

const TABS = [
  { id: "overview", label: "Overview" },
  { id: "messages", label: "Messages" },
  { id: "queues", label: "Queues" },
  { id: "topics", label: "Topics" },
  { id: "schedules", label: "Schedules" },
  { id: "dlq", label: "Dead letters" },
  { id: "functions", label: "Functions" },
  { id: "events", label: "Events" },
  { id: "settings", label: "Settings" },
] as const;

export type Tab = (typeof TABS)[number]["id"];

const HEALTH_MS = 5000;

type Conn = "connecting" | "online" | "offline" | "unauthorized" | "admins";

export function Tasks() {
  return (
    <ActionsProvider>
      <TasksConsole />
    </ActionsProvider>
  );
}

function TasksConsole() {
  const { error, setError } = useActions();
  const [tab, setTabState] = useState<Tab>("overview");
  const [conn, setConn] = useState<Conn>("connecting");
  const [health, setHealth] = useState<TasksHealth | null>(null);
  const [detail, setDetail] = useState<Detail | null>(null);
  useWarm(TAB_CODE, conn === "online");

  // The tab lives in the URL hash so reloads and links keep it.
  useEffect(() => {
    const read = () => {
      const h = window.location.hash.slice(1);
      if (TABS.some((t) => t.id === h)) setTabState(h as Tab);
    };
    read();
    window.addEventListener("hashchange", read);
    return () => window.removeEventListener("hashchange", read);
  }, []);

  const setTab = useCallback(
    (t: Tab) => {
      setTabState(t);
      setError(null);
      window.history.replaceState(null, "", `#${t}`);
    },
    [setError],
  );

  useEffect(() => {
    let alive = true;
    let timer: ReturnType<typeof setTimeout>;
    let sleeping = false;
    const loop = async () => {
      sleeping = false;
      // A hidden tab reads nothing; shown again, it reads at once.
      if (document.visibilityState === "hidden") {
        if (alive) {
          sleeping = true;
          timer = setTimeout(loop, HEALTH_MS);
        }
        return;
      }
      try {
        const h = await tasks.health();
        // /health is open; probe an authenticated route when the server wants a token.
        if (h.auth) await tasks.stats();
        if (!alive) return;
        setHealth(h);
        setConn("online");
      } catch (e) {
        if (!alive) return;
        setConn(e instanceof TasksApiError && e.status === 401 ? "unauthorized" : e instanceof TasksApiError && e.status === 403 ? "admins" : "offline");
      }
      if (alive) {
        sleeping = true;
        timer = setTimeout(loop, HEALTH_MS);
      }
    };
    loop();
    const back = () => {
      // Only a loop that's waiting: one mid-read goes on as it is.
      if (document.visibilityState !== "visible" || !sleeping) return;
      clearTimeout(timer);
      void loop();
    };
    document.addEventListener("visibilitychange", back);
    return () => {
      alive = false;
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", back);
    };
  }, []);

  const close = useCallback(() => setDetail(null), []);

  return (
    <DetailProvider value={setDetail}>
      <AppShell crumb="Tasks">
        <div className="flex flex-wrap items-end justify-between gap-3">
          <div>
            <h1 className="text-2xl font-semibold tracking-[-0.04em]">Tasks</h1>
            <p className="mt-1 text-[13px] text-muted">
              Durable messages, queues, schedules and workflows over HTTP — retried until they land.
            </p>
          </div>
          {health && (
            <p className="font-mono text-[11px] text-subtle">
              tasks {health.version} · {health.store && `${health.store.split(" ")[0]} · `}
              {health.auth ? "token auth" : "open"}
            </p>
          )}
        </div>

        <nav className="mt-6 flex gap-1 overflow-x-auto scroll-fade-x border-b border-line" aria-label="Tasks sections">
          {TABS.map((t) => (
            <button
              key={t.id}
              onClick={() => setTab(t.id)}
              aria-current={tab === t.id ? "page" : undefined}
              className={`-mb-px shrink-0 border-b px-2.5 pt-1 pb-2.5 text-[13px] transition ${
                tab === t.id ? "border-fg text-fg" : "border-transparent text-muted hover:text-fg"
              }`}
            >
              {t.label}
            </button>
          ))}
        </nav>

        {error && (
          <div role="alert" className="rise mt-4 flex items-start gap-2 rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-[13px] text-danger">
            <span className="min-w-0 flex-1">{error}</span>
            <button type="button" onClick={() => setError(null)} aria-label="Dismiss" className="shrink-0 text-[12px] text-danger/80 hover:text-danger">
              Dismiss
            </button>
          </div>
        )}

        {/* Once it has loaded, the page keeps its data while rolld is away (the shell says so). */}
        {conn === "admins" ? (
          <AdminsOnly what="Tasks" />
        ) : conn === "offline" && !health ? (
          <Offline />
        ) : conn === "unauthorized" ? (
          <Unauthorized />
        ) : conn === "connecting" ? (
          <Connecting shape="list" />
        ) : (
          <div className="mt-6" key={tab}>
            <Suspense fallback={<SkeletonPanel rows={6} />}>
              {tab === "overview" && <OverviewTab go={setTab} />}
              {tab === "messages" && <MessagesTab />}
              {tab === "queues" && <QueuesTab />}
              {tab === "topics" && <TopicsTab />}
              {tab === "schedules" && <SchedulesTab />}
              {tab === "dlq" && <DlqTab />}
              {tab === "functions" && <FunctionsTab />}
              {tab === "events" && <EventsTab />}
              {tab === "settings" && <SettingsTab />}
            </Suspense>
          </div>
        )}

        <Suspense fallback={null}>
          {detail?.kind === "message" && <MessageDrawer key={detail.id} id={detail.id} onClose={close} />}
          {detail?.kind === "run" && <RunDrawer key={detail.id} id={detail.id} onClose={close} />}
          {detail?.kind === "event" && <EventDrawer key={detail.id} id={detail.id} onClose={close} />}
        </Suspense>
      </AppShell>
    </DetailProvider>
  );
}

function Offline() {
  return (
    <SharedOffline what="roll tasks" api={TASKS_API}>
      <p>
        Or run tasks on its own with <code className="font-mono">cargo run -p tasks --bin roll-tasks</code> and point <code className="font-mono">VITE_ROLL_API</code> at it.
      </p>
    </SharedOffline>
  );
}

function Unauthorized() {
  return (
    <section className="relative isolate mt-6 overflow-hidden rounded-2xl border border-line bg-panel">
      <DotField spacing={18} radius={90} className="-z-10 text-fg" />
      <div className="flex flex-col items-start gap-3 p-8">
        <HorizonMark state="error" size={40} />
        <h2 className="text-[15px] font-medium">The tasks API wants a token</h2>
        <p className="max-w-md text-[13px] text-muted">
          The dashboard signs in with rolld&apos;s operator token. Start rolld with{" "}
          <code className="font-mono text-fg">ROLL_ADMIN_TOKEN</code> (it takes the place of{" "}
          <code className="font-mono text-fg">ROLL_TASKS_TOKEN</code> here, which keeps working for API clients) and sign in
          with it from the header.
        </p>
      </div>
    </section>
  );
}
