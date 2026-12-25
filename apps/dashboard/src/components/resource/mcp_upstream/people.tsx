import { useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { gatewayApi } from "@/lib/mcp-gateway-api";
import { useViewer } from "@/lib/viewer";
import { usePageAddress } from "../address";
import { useOpenCard } from "../open";
import { Who } from "../repo/line";
import { Button, Failed, Wait } from "../states";
import { dropPerson, setServer, useOpenServer } from "./data";
import { dated, leaving, ROLLS_KEY, when, whyOf } from "./words";

const may = { viewer: "Calls what reads", developer: "Calls what reads and writes", admin: "Calls everything, and decides what's on", owner: "Calls everything, and decides what's on" };

/** Whose agents can use it: with their own sign-in there, or with the project's key. */
export function People() {
  const { up, connections, members, calls, signIn } = useOpenServer();
  const { card } = useOpenCard();
  const { go } = usePageAddress();
  const viewer = useViewer();
  const [state, say] = useState<{ busy?: string; wrong?: string }>({});
  const mine = (p: { user: string; handle: string }) => viewer.status === "signed_in" && (viewer.user ? p.user === viewer.user.id : p.handle === viewer.handle);
  const own = up.auth === "oauth";
  const error = members.error ?? connections.error;
  if (!members.people || (own && !connections.value)) return error ? <Failed what="who uses it" error={error} again={() => Promise.all([members.again(), connections.again()]).then(() => {})} /> : <Wait />;

  const signed = new Map((connections.value ?? []).map((c) => [c.user, c]));
  const here = members.people.filter((m) => !m.inactive);
  // Somebody can be signed in who isn't in the project any more.
  const left = [...signed.values()].filter((c) => !here.some((m) => m.user === c.user));
  const people = [...here.map((m) => ({ user: m.user, handle: m.handle, role: m.ways[0].role })), ...left.map((c) => ({ user: c.user, handle: c.handle, role: undefined }))];
  if (own) people.sort((a, b) => Number(signed.has(b.user)) - Number(signed.has(a.user)));

  const drop = async ({ user, handle }: { user: string; handle: string }) => {
    const own = mine({ user, handle });
    if (!(await confirmAction(own ? leaving(card.name) : `Sign ${handle} out at ${card.name}? Their agents can't use it until they sign in again.`, { action: "Sign out", danger: !own }))) return;
    say({ busy: user });
    try {
      await gatewayApi.drop(up.id, user);
      dropPerson(up.id, user);
      if (own) setServer(up.id, (u) => ({ ...u, connection: null }));
      say({});
    } catch (e) {
      say({ wrong: `${own ? "You're" : `${handle} is`} still signed in. ${whyOf(e)}` });
    }
  };
  return (
    <div className="mu">
      <div className="mu-top">
        <div>
          <h2>
            People {people.length > 0 && <small>{people.length}</small>}
          </h2>
          <p className="mu-quiet">{own ? `Everybody signs in at ${card.name} for themselves, so an agent sees what its person can see there.` : up.project ? `Every call carries the project's key, so all agents see the same at ${card.name}.` : ROLLS_KEY}</p>
        </div>
      </div>
      {state.wrong && (
        <p data-bad="" role="alert">
          {state.wrong}
        </p>
      )}
      <ul className="mu-people">
        {people.map((p) => {
          const c = signed.get(p.user);
          const last = calls.value?.recorded && !calls.value.own ? calls.value.list.find((x) => x.who === p.user) : undefined;
          return (
            <li key={p.user}>
              <Who name={p.handle} size={26} />
              <div>
                <strong>{mine(p) ? "You" : p.handle}</strong>
                <span>{p.role ? may[p.role] : members.sure ? "Not in the project any more" : members.unseen.length ? "You can't see their role" : ""}</span>
              </div>
              {own && (
                <div data-bad={c?.state === "reconnect" || undefined}>
                  {!c ? "Never signed in" : c.state === "reconnect" ? "Has to sign in again" : c.state === "step_up" ? "Signed in, asked for more access" : `Signed in since ${dated(c.connected_at)}`}
                  {c?.since && <span>Since {when(c.since)}</span>}
                  {c?.via === "ema" && <span>With the company&apos;s sign-in</span>}
                </div>
              )}
              {last ? (
                <button className="rp-place" onClick={() => go({ place: "calls", by: p.user })}>
                  Last call {when(last.at)}
                </button>
              ) : (
                <i />
              )}
              {own &&
                (mine(p) && c?.state !== "connected" ? (
                  <Button disabled={signIn.busy} onClick={signIn.run}>
                    {c ? "Sign in again" : "Sign in"}
                  </Button>
                ) : c ? (
                  <Button disabled={state.busy === p.user} aria-label={`Sign ${p.handle} out`} onClick={() => void drop(p)}>
                    Sign out
                  </Button>
                ) : (
                  <i />
                ))}
            </li>
          );
        })}
      </ul>
      {members.unseen.length > 0 && <p className="mu-quiet mu-none">You can&apos;t see who&apos;s in {new Intl.ListFormat("en-US").format(members.unseen)}.</p>}
    </div>
  );
}
