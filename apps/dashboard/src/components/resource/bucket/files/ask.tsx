import { useState } from "react";
import { ShellDialog } from "@/components/lazy-dialogs";
import { Button } from "../../states";
import { CopyIt } from "../copy";
import { why } from "../data";

/** Something said before it's done. `run` closes it, or says what went wrong. */
export type Question = { title: string; says: string; does: string; danger?: boolean; command?: string; run?: () => Promise<void>; /** Another way to do it. */ or?: { does: string; run: () => Promise<void> } };
export function Ask({ of, open, close, gone }: { of: Question; open: boolean; close: () => void; gone: () => void }) {
  const [state, set] = useState<{ busy?: boolean; wrong?: string }>({});
  const go = (run: () => Promise<void>) => {
    set({ busy: true });
    run().then(close, (e) => set({ wrong: why(e) }));
  };
  return (
    <ShellDialog
      open={open}
      onClose={close}
      onExited={gone}
      busy={state.busy}
      title={of.title}
      footer={
        <>
          {/* What it's asked for waits for more than another Enter. */}
          <Button disabled={state.busy} autoFocus onClick={close}>
            {of.run ? "Cancel" : "Close"}
          </Button>
          {of.or && (
            <Button disabled={state.busy} onClick={() => go(of.or!.run)}>
              {of.or.does}
            </Button>
          )}
          {of.run && (
            <Button
              className="bx-yes"
              data-main={!of.danger || undefined}
              data-danger={of.danger || undefined}
              disabled={state.busy}
              onClick={() => go(of.run!)}
            >
              {of.does}
            </Button>
          )}
        </>
      }
    >
      <div className="bx-ask">
        <p>{of.says}</p>
        {of.command && (
          <pre>
            <code>{of.command}</code>
            <CopyIt text={of.command}>Copy</CopyIt>
          </pre>
        )}
        {state.wrong && <p data-wrong>{state.wrong}</p>}
      </div>
    </ShellDialog>
  );
}
