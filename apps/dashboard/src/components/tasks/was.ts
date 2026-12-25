/**
 * What the lists and records of today's Tasks server hold and these pages show: contents and all. A later server
 * leaves them out, and by then the new page is there, which asks for them one at a time (lib/tasks-api.ts). This goes with these pages.
 */
import * as now from "@/lib/tasks-api";
import type { FunctionDef, Message as NowMessage, MessageDetail as NowDetail, MessageFilter, Page, PublishRequest, Run as NowRun, RunDetail as NowRunDetail, RunStatus, Schedule as NowSchedule, ScheduleRequest, ScheduleUpdate, Step as NowStep, TaskEvent as NowEvent, Topic as NowTopic } from "@/lib/tasks-api";

export * from "@/lib/tasks-api";

export interface TopicEndpoint {
  url: string;
  name?: string;
}
export type Topic = Omit<NowTopic, "endpoints"> & { endpoints: TopicEndpoint[] };
export type TaskEvent = NowEvent & { data?: unknown; user?: unknown; dedup_id?: string };
export type Step = NowStep & { data?: unknown };
type Given = { id?: string; name?: string; data?: unknown; user?: unknown; ts?: number };
export type Run = Omit<NowRun, "events" | "error"> & { events: Given[]; output?: unknown; error?: unknown };
export type RunDetail = Omit<NowRunDetail, "events" | "error" | "steps" | "messages"> & { events: Given[]; output?: unknown; error?: unknown; steps: Step[]; messages: Message[] };
type Sent = { target: { type: string; headers?: [string, string][] }; dedup_id?: string; group?: string; flows?: (now.Flow & { key: string })[] };
export type Message = Omit<NowMessage, "flows"> & Omit<Sent, "target">;
export type MessageDetail = Omit<NowDetail, "flows" | "attempts_log" | "target"> &
  Omit<Sent, "target"> & {
    target: Exclude<now.Target, { type: "http" }> | (Extract<now.Target, { type: "http" }> & { headers?: [string, string][] });
    attempts_log: (now.Attempt & { response?: string })[];
    body?: string;
    body_base64?: string;
  };
export type ScheduleTarget = { type: "publish"; request: PublishRequest } | { type: "event"; name: string; data?: unknown } | { type: "function"; function_id: string };
export type Schedule = Omit<NowSchedule, "target"> & { target: ScheduleTarget };

type As<T> = Promise<T>;
const api = now.tasks;
export const tasks = {
  ...api,
  messages: (f?: MessageFilter) => api.messages(f) as unknown as As<Page<Message>>,
  dlq: (f?: MessageFilter) => api.dlq(f) as unknown as As<Page<Message>>,
  message: (id: string) => api.message(id) as unknown as As<MessageDetail>,
  topics: () => api.topics() as As<Topic[]>,
  /** By its address, which this server answers whole. */
  removeEndpoints: (name: string, urls: string[]) => api.removeEndpoints(name, urls) as As<Topic>,
  schedules: () => api.schedules() as As<Schedule[]>,
  createSchedule: (req: ScheduleRequest) => api.createSchedule(req) as As<Schedule>,
  updateSchedule: (id: string, u: ScheduleUpdate) => api.updateSchedule(id, u) as As<Schedule>,
  events: (f?: { name?: string; cursor?: string; limit?: number }) => api.events(f) as As<Page<TaskEvent>>,
  event: (id: string) => api.event(id) as As<TaskEvent>,
  syncApp: (url: string, move = false) => api.syncApp({ url, move }),
  runs: (f?: { function?: string; status?: RunStatus | "all"; cursor?: string; limit?: number }) => api.runs(f) as As<Page<Run>>,
  run: (id: string) => api.run(id) as As<RunDetail>,
};
