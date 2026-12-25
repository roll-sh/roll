import { useState, type ReactNode } from "react";
import { ShellDialog } from "@/components/lazy-dialogs";
import { useProjectPeople } from "@/components/workspace/team";
import { CostOf, mark, onlyAdmins, useCost } from "@/components/workspace/team/cost";
import type { ResourceKind } from "@/lib/workspace-api";
import { useOpenCard } from "./open";
import { Button } from "./states";

type Props = {
  /** The branch that's picked, where it has some. */
  of: { kind: ResourceKind; ref: string; name: string };
  open: boolean;
  close: () => void;
  onExited?: () => void;
  /** `along(true)` marks the branches that were ticked too, `along(false)` opens them again. */
  protect: (along: (to: boolean) => Promise<void>) => void;
  /** Said where nobody loses it. */
  else?: string;
  /** What else can go with it. */
  children?: ReactNode;
};
/** Asks before something with a mark of its own is protected, and names who and what stops. The same question as when somebody is invited. */
export function Protecting({ of, open, close, onExited, protect, else: other, children }: Props) {
  const { project } = useOpenCard();
  const { people } = useProjectPeople(project);
  const cost = useCost(open ? of : undefined, project, people);
  const [too, take] = useState(false);
  const ready = !!cost.heard || cost.failed;
  const go = () => {
    const ids = too ? (cost.heard?.branches.map((b) => b.id) ?? []) : [];
    close();
    protect(async (to) => {
      const { why } = await mark(of.kind, ids, to);
      if (why) throw new Error(`${of.name} is ${to ? "protected" : "open again"}, but not all of its branches. ${why}`);
    });
  };
  return (
    <ShellDialog
      open={open}
      onClose={close}
      onExited={() => (take(false), onExited?.())}
      title={`Protect ${of.name}?`}
      lead={onlyAdmins(of.kind)}
      className="w-[min(440px,100%)]"
      footer={
        <>
          <Button autoFocus onClick={close}>
            Cancel
          </Button>
          <Button data-main="" aria-disabled={!ready || undefined} onClick={() => ready && go()}>
            Protect it
          </Button>
        </>
      }
    >
      <div className="rs-protect">
        <CostOf cost={cost} kind={of.kind} project={project.id} else={other} too={too} take={take} />
        {children}
      </div>
    </ShellDialog>
  );
}
