import { AgentsControl } from "@/components/agents/agents-control";
import { AgentsPage } from "@/components/agents/agents-page";
import { useAgentsSurface } from "@/lib/agents-surface";

/** The shell control and the page it opens, without loading the rest of the dashboard. */
export function AgentsRoute() {
  const { open } = useAgentsSurface();
  return open ? (
    <main>
      <AgentsControl pill={false} />
      <AgentsPage />
    </main>
  ) : <AgentsControl />;
}
