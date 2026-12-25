import { useCallback, useEffect, useMemo, useState } from "react";
import { AddMachineDialog } from "@/components/agents/add-machine";
import { Launcher } from "@/components/agents/new-agent";
import { ProjectDialogs } from "@/components/agents/project-actions";
import { useSandboxes } from "@/components/agents/sandbox";
import { ADD_MACHINE_EVENT } from "@/components/agents/settings-ui";
import { useKept } from "@/components/agents/ui/kept";
import { AgentsLayer } from "@/components/agents/ui/layer";
import { AgentsContext, useAgentsSnapshot, type AgentsCtx } from "@/components/agents/use-agents";
import type { AgentsClient } from "@/lib/agents-client";
import { closeProjectDialog, openProjectDialog } from "@/lib/agents-project-dialogs";
import type { AgentsServices } from "@/lib/agents-services";
import { showAgents } from "@/lib/agents-surface";
import { useModelPrefsSync, useOwnerSettings } from "@/lib/owner-settings";
import { useNarrow } from "@/lib/use-narrow";

type Props = {
  client: AgentsClient;
  services: AgentsServices | null;
  demo: boolean;
  /** `owner/name`. */
  of: string;
  /** Where it's already checked out. */
  ready?: string;
  /** Counts up with every click. */
  asked: number;
};
/**
 * The agents' own launcher over the repository's page. With no machine it says so and offers one, and
 * with the repository on none of them it asks where to put it first. Whoever started one stays here:
 * it's in the list behind it.
 */
export default function Launch({ client, services: some, demo, of, ready, asked }: Props) {
  const services = some ?? undefined;
  const { data } = useAgentsSnapshot(client)!;
  const [at, go] = useState<{ project?: string } | null>(null);
  const [adding, add] = useState(false);
  const launcher = useKept(at);
  const machine = useKept(adding);
  const sandboxes = useSandboxes(services, client.owner, data);
  const prefs = useOwnerSettings(services?.settings, client.owner, data.settings?.revision ?? 0);
  useModelPrefsSync(prefs, services ? prefs.save : null);
  const phone = useNarrow();

  const place = useCallback(() => {
    const [owner, repo] = of.split("/");
    openProjectDialog({ kind: "place", repo: { owner, repo }, name: repo });
  }, [of]);
  useEffect(() => {
    if (ready || !client.data.machines.size) go({ project: ready });
    else place();
    // Once a click: what's read later doesn't move it.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [asked]);
  useEffect(() => () => void closeProjectDialog(), []);
  useEffect(() => {
    const more = () => add(true);
    window.addEventListener(ADD_MACHINE_EVENT, more);
    return () => window.removeEventListener(ADD_MACHINE_EVENT, more);
  }, []);

  const close = useCallback(() => go(null), []);
  const made = useCallback(() => {
    go(null);
    add(false);
    place();
  }, [place]);
  const ctx = useMemo<AgentsCtx>(
    () => ({
      client,
      owner: client.owner,
      demo,
      services,
      sandboxes,
      prefs,
      phone,
      close,
      openThread: close,
      startNew: (project) => go({ project }),
      // The launcher only asks for a machine it just made.
      focus: (key) => (key.startsWith("m:") ? made() : showAgents({ kind: "canvas" })),
    }),
    [client, demo, services, sandboxes, prefs, phone, close, made],
  );
  return (
    <AgentsLayer>
      <AgentsContext.Provider value={ctx}>
        <ProjectDialogs />
        {launcher.value && <Launcher key={launcher.key} open={launcher.open} onExited={launcher.onExited} project={launcher.value.project} onClose={close} />}
        {machine.value && <AddMachineDialog key={machine.key} open={machine.open} onExited={machine.onExited} onClose={() => add(false)} onCreated={made} />}
      </AgentsContext.Provider>
    </AgentsLayer>
  );
}
