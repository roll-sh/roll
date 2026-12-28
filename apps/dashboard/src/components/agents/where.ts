/**
 * The space's pages in words, for a bot asked from one (`useSayHere`) and for an orchestrator given
 * a goal there (`useLaunchGoal`): what the page is, where it runs, and what's at work on it now.
 */
import { isBusy, type Thread } from "@/lib/agents-api";
import { waitingOnYou, type AgentsData } from "@/lib/agents-store";
import type { SpacePage } from "@/lib/agents-surface";
import { pageTitle } from "./space-place";
import { threadStatusLabel } from "./shared";

/** Conversations named before it's "and 4 more". */
const NAMED = 6;

type Data = Pick<AgentsData, "machines" | "projects" | "threads" | "requests">;

function threads(data: Data, of: (t: Thread, machine: string) => boolean): string {
  const waiting = waitingOnYou(data);
  const line = (t: Thread) => `"${t.title}" (${t.id}${waiting.has(t.id) ? ", waiting for an answer" : ""})`;
  // A bot's chat is its person's alone, and so are the agents it starts.
  const list = [...data.threads.values()].filter((r) => !r.value.private_to && (isBusy(r.value.status) || waiting.has(r.value.id)) && of(r.value, r.machine)).map((r) => r.value);
  list.sort((a, b) => Number(waiting.has(b.id)) - Number(waiting.has(a.id)) || b.updated_at - a.updated_at);
  if (!list.length) return "";
  return `At work there now: ${list.slice(0, NAMED).map(line).join(", ")}${list.length > NAMED ? ` and ${list.length - NAMED} more` : ""}`;
}

const said = (...parts: (string | false | null | undefined)[]) => parts.filter(Boolean).join(". ");
const on = (data: Data, machine: string) => data.machines.get(machine)?.value.name ?? "a machine";

/** "a project on ada-mbp, acme/api, on branch main. At work there now: …" */
export function projectWords(data: Data, id: string): string | undefined {
  const r = data.projects.get(id);
  if (!r) return undefined;
  const p = r.value;
  const repo = p.repo ? `${p.repo.owner}/${p.repo.repo}` : p.path;
  return said(`a project on ${on(data, r.machine)}, ${repo}${p.git?.branch ? `, on branch ${p.git.branch}` : ""}`, threads(data, (t) => t.project === id));
}

/** What a page of the space is called and shows, or the conversation open over it. */
export function whereWords(data: Data, page: SpacePage, open?: string): { name: string; what: string } | null {
  const thread = open ? data.threads.get(open) : undefined;
  if (thread) {
    const t = thread.value;
    const project = data.projects.get(t.project)?.value.name;
    return { name: t.title, what: `a conversation with an agent (${t.id})${project ? ` in the project ${project}` : ""} on ${on(data, thread.machine)}, ${threadStatusLabel[t.status].toLowerCase()}` };
  }
  const name = pageTitle(page, data);
  switch (page.kind) {
    case "project": {
      const what = projectWords(data, page.project);
      return what ? { name, what } : null;
    }
    case "machines": {
      if (!page.machine) return { name, what: `the machines and sandboxes agents run on: ${[...data.machines.values()].map((m) => m.value.name).join(", ")}` };
      const projects = [...data.projects.values()].filter((p) => p.machine === page.machine).map((p) => p.value.name);
      return { name, what: said(`a machine agents run on (${page.machine})${projects.length ? `, with the projects ${projects.join(", ")}` : ""}`, threads(data, (_, m) => m === page.machine)) };
    }
    case "needs":
      return { name, what: said("the agents waiting for this person's answer", threads(data, (t) => waitingOnYou(data).has(t.id))) };
    default:
      return { name, what: said("this person's agents, projects and machines", threads(data, () => true)) };
  }
}
