import type { CodeInfo } from "@/lib/code-api";
import { Dialog } from "../agents/ui/dialog";
import { ConnectAgent } from "../code/connect-agent";

/** "Connect an agent" from a repo page; loaded on first open (the dialog brings the motion library). */
export default function ConnectDialog({ open, onClose, owner, info, manage }: { open: boolean; onClose: () => void; owner: string; info: CodeInfo | null; manage: boolean }) {
  return (
    <Dialog open={open} onClose={onClose} title="Connect an agent">
      <ConnectAgent bare owner={owner} info={info} manage={manage} />
    </Dialog>
  );
}
