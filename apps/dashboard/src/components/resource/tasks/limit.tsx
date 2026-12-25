import { ShellDialog } from "@/components/lazy-dialogs";
import { Button } from "../states";

const FEW = 6;

/** What limiting a service's full key asks first. `left`: what nobody is known to have made, so no service changes it from then on. */
export type Limit = { name: string; left: readonly { what: string; name: string }[]; answer: (yes: boolean) => void };

export function LimitAsk({ of: { name, left, answer }, open, gone }: { of: Limit; open: boolean; gone: () => void }) {
  const shown = left.slice(0, left.length > FEW + 1 ? FEW : left.length);
  return (
    <ShellDialog
      open={open}
      onClose={() => answer(false)}
      onExited={gone}
      title={`Limit the key of ${name}?`}
      lead="It can then change only its own functions, schedules and queues, and only hears how its own functions' runs end. It's deployed again with a new key, and the full one ends once nothing uses it."
      className="w-[min(460px,100%)]"
      footer={
        <>
          <Button autoFocus onClick={() => answer(false)}>
            Cancel
          </Button>
          <Button data-main="" onClick={() => answer(true)}>
            Limit it
          </Button>
        </>
      }
    >
      {left.length > 0 && (
        <div className="tk-left">
          <p>From then on only people can change {left.length === 1 ? "this, because roll can't tell who made it" : "these, because roll can't tell who made them"}:</p>
          <ul>
            {shown.map((l) => (
              <li key={`${l.what} ${l.name}`}>
                <span title={l.name}>{l.name}</span>
                <small>{l.what}</small>
              </li>
            ))}
            {shown.length < left.length && <li>{left.length - shown.length} more</li>}
          </ul>
        </div>
      )}
    </ShellDialog>
  );
}
