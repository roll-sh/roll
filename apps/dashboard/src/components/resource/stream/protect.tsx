import { useState } from "react";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { ShellDialog } from "@/components/lazy-dialogs";
import { useKnown } from "@/lib/known";
import { ApiError, call } from "@/lib/roll-api";
import { AskAdmins } from "../people";
import { useOpenCard } from "../open";
import { Setting, type useKept } from "../settings";
import { Button, Heard } from "../states";
import { useReach, useRolesCount } from "../who-can";
import { Quiet, useMay } from "./parts";
import { listed, many, whyOf, type Opens } from "./words";

type Props<A> = {
  kept: ReturnType<typeof useKept>;
  /** `/v1/streams/st_1`. */
  at: string;
  /** Missing: a server that has no such mark. */
  on?: boolean;
  /** "keys" */
  things: readonly [one: string, more: string];
  /** What only admins do then: "open its messages, send any and change its topics". */
  does: string;
  opens: (heard: A) => Opens;
  /** It's one or the other now, and which it is is shown. */
  show: (on: boolean) => void;
  /** Reads again what can be ended here. */
  again: () => Promise<void>;
};

/** Whether developers work with it as they do with what isn't production. */
export function Protected<A>(props: Props<A>) {
  const { kept, at, on, does, show } = props;
  const { card } = useOpenCard();
  const may = useMay();
  const [asking, ask] = useState(false);
  // The people below and the keys: one answer, and another one once this is changed.
  const who = useReach("reveal");
  // While a role in the project opens none of these, there's nobody to protect it from.
  const counts = useRolesCount();
  if (on === undefined || !counts) return null;
  const set = async (to: boolean) => {
    await call("PATCH", at, { protected: to });
    show(to);
    void who.again();
  };
  return (
    <>
      <Setting
        name="Protected"
        hint={
          <>
            {on ? `Only admins ${does}. ` : `Developers ${does} too. `}
            {on && may.known && !may.manage && <AskAdmins />}
          </>
        }
        control={
          <Switch
            checked={on}
            disabled={!may.manage}
            aria-label="Protected"
            onCheckedChange={async (v) => {
              if (v) return ask(true);
              if (await confirmAction(`Open ${card.name} to developers? They ${does}.`, { action: "Open it", danger: false })) void kept.save(() => set(false), { say: `Developers can open ${card.name} now`, undo: () => set(true) });
            }}
          />
        }
      />
      <Question {...props} open={asking} close={() => ask(false)} set={set} />
    </>
  );
}

const all = (n: number, [one, more]: Props<unknown>["things"]) => many(n, one, more);
/** What went wrong with some of it, once it's protected. */
export async function endAll(ends: readonly { name: string; does: () => Promise<unknown> }[]) {
  const said = await Promise.all(ends.map(({ name, does }) => does().then(() => null, (e) => (e instanceof ApiError && e.status === 404 ? null : `${name}: ${whyOf(e)}`))));
  return said.filter((s) => s !== null);
}
function Question<A>({ open, close, set, kept, at, things, does, opens, again }: Props<A> & { open: boolean; close: () => void; set: (on: boolean) => Promise<void> }) {
  const { card } = useOpenCard();
  const heard = useKnown<A>(`${at}/access`, { still: !open });
  const [ends, tick] = useState<readonly string[]>([]);
  const [too, take] = useState(false);
  const now = heard.value && opens(heard.value);
  const protect = () => {
    if (!now) return;
    const gone = now.goes.filter((g) => ends.includes(g.end));
    const more = too ? (now.open ?? []) : [];
    close();
    void kept.save(
      async () => {
        await set(true);
        // After it, so nobody who may not open it any more can make another.
        const left = await endAll([...more.map((b) => ({ name: b.name, does: () => call("PATCH", b.at, { protected: true }) })), ...gone.map((g) => ({ name: g.name, does: () => call("DELETE", g.end) }))]);
        if (gone.length) void again();
        if (left.length) throw new Error(`${card.name} is protected, but not everything went with it. ${left.join(" ")}`);
      },
      gone.length || more.length
        ? { say: `Only admins open ${card.name} now${gone.length ? `, and ${all(gone.length, things)} ended` : ""}` }
        : { say: `Only admins open ${card.name} now`, undo: () => set(false) },
    );
  };
  const n = now?.goes.length ?? 0;
  return (
    <ShellDialog
      open={open}
      onClose={close}
      onExited={() => (tick([]), take(false))}
      title={`Protect ${card.name}?`}
      lead={`Only admins ${does} then.`}
      className="w-[min(460px,100%)]"
      footer={
        <>
          <Button autoFocus onClick={close}>
            Cancel
          </Button>
          <Button data-main="" disabled={!now} onClick={protect}>
            Protect it
          </Button>
        </>
      }
    >
      <div className="fl-protect">
        <Heard of={heard} what="what opens it">
          {() => (
            <>
              {n > 0 && (
                <fieldset>
                  <legend>
                    {n === 1 ? `This ${things[0]} goes` : `These ${all(n, things)} go`} on opening it. Tick what should end.
                  </legend>
                  <ul>
                    {now!.goes.map((g) => (
                      <li key={g.end}>
                        <label>
                          <input type="checkbox" checked={ends.includes(g.end)} onChange={(e) => tick(e.target.checked ? [...ends, g.end] : ends.filter((x) => x !== g.end))} />
                          <span>
                            <b>{g.name}</b>
                            {g.says && <small>{g.says}</small>}
                          </span>
                        </label>
                      </li>
                    ))}
                  </ul>
                  {ends.length > 0 && <Quiet>An app that signs in with {ends.length === 1 ? "it" : "one"} is refused from then on, and it can&apos;t be brought back.</Quiet>}
                </fieldset>
              )}
              {now!.also.map((s) => (
                <p key={s}>{s}</p>
              ))}
              {now!.unheard && (
                <p>
                  {now!.unheard}{" "}
                  <button type="button" className="rp-ask" onClick={() => void heard.again()}>
                    Try again
                  </button>
                </p>
              )}
              {!!now!.open?.length && (
                <label>
                  <input type="checkbox" checked={too} onChange={(e) => take(e.target.checked)} />
                  <span>
                    <b>Protect {listed(now!.open.map((b) => b.name))} too</b>
                    <small>{now!.open.length === 1 ? "This branch holds a copy of its messages and stays" : "These branches hold copies of its messages and stay"} open otherwise.</small>
                  </span>
                </label>
              )}
              {!n && !now!.also.length && !now!.unheard && !now!.open?.length && <p>Nothing else opens it.</p>}
            </>
          )}
        </Heard>
      </div>
    </ShellDialog>
  );
}
