import { Fragment, useState } from "react";
import { ShellDialog } from "@/components/lazy-dialogs";
import { PRODUCTION } from "@/lib/apps-services";
import { CopyButton } from "../copy";
import { Still } from "../doing";
import { useOpenCard } from "../open";
import { Refused, Setting, Tick, Ticks } from "../settings";
import { Button } from "../states";
import { AppLink } from "../used-by";
import { calledBranch, passwordOf, uriOf, useDb } from "./data";
import { useHolders, type At, type Holders } from "./holders";

const lists = new Intl.ListFormat("en-US");
/** "web", and "web's staging" where it isn't production. */
const called = (all: readonly At[]) => all.map((a) => (a.env === PRODUCTION ? a.app : `${a.app}'s ${a.env}`));
const some = (names: readonly string[], what: string) => (names.length > 3 ? `${names.length} ${what}` : lists.format(names));

/** What a new password does to everybody who has the old one, before anybody makes it. */
function what({ linked: [through], secrets, half, follow }: Holders, superuser: boolean) {
  return [
    through
      ? `${through.name} is deployed again with it. Everybody else, outside roll too, needs the new one to connect, and connections that are open now are closed once ${through.name} has it.`
      : "Open connections stay open. New ones need the new password, from outside roll too.",
    secrets.length > 0 && `${secrets.length > 3 ? "" : secrets.length > 1 ? "The secrets " : "The secret "}${some(secrets, "secrets")} ${secrets.length > 1 ? "have it by themselves" : "has it by itself"}.`,
    follow.length > 0 && `${some(called(follow), "services")} ${follow.length > 1 ? "are deployed again by themselves" : "is deployed again by itself"}.`,
    half && "roll couldn't read every folder in Secrets, so another secret may still have the old one.",
    superuser && "The superuser's password stays as it is.",
  ].filter(Boolean).join(" ");
}

/** A new password for the branch that's open. Nobody in roll loses their connection by it without having been named first. */
export function Password() {
  const { card } = useOpenCard();
  const { db, branch, doing, renew, renewed } = useDb();
  const { value: has, error, again } = useHolders(branch);
  const [asking, ask] = useState(false);
  const [deploy, setDeploy] = useState(true);
  const [failed, fail] = useState("");
  if (!branch.endpoint) return null;
  const name = db.branches.length > 1 ? `Password of ${calledBranch(branch, db.branches)}` : "Password";
  // There's nobody to tell about one that nobody was given.
  if (!branch.app_connection_uri) return <Setting id="password" name={name} hint={db.tenant_superuser ? "Its connection string signs in as the superuser, whose password stays the same." : "It gets one when somebody first copies its connection string."} />;
  if (has?.own.length)
    return <Setting id="password" name={name} hint={`It can't change while ${some(called(has.own), "environments")} ${has.own.length > 1 ? "run" : "runs"} on this branch and would lose the connection. An environment that's made again gets a branch with a new password.`} />;
  if (has && has.linked.length > 1)
    return (
      <Setting
        id="password"
        name={name}
        hint={
          <>
            {has.linked.map((l, i) => (
              <Fragment key={l.id}>
                {i > 0 && (i < has.linked.length - 1 ? ", " : " and ")}
                <AppLink {...l} />
              </Fragment>
            ))}
            {" share it. It can change while only one of them is linked: unlink the others, and link them again after."}
          </>
        }
      />
    );
  const now = doing[passwordOf(branch)];
  const done = !now && renewed?.branch === branch.id ? renewed : null;
  const late = has?.late ?? [];
  return (
    <>
      <Setting
        id="password"
        name={name}
        hint={done ? `It's new. The old one opens no new connections.${done.says && ` ${done.says}`}` : "Everyone who connects uses the same one."}
        control={
          done ? (
            <CopyButton className="ls-button" label="Copy connection string" of={branch.id} secret={() => (fail(""), uriOf(card.ref, branch.id))} refused={fail} />
          ) : (
            <button type="button" className="ls-button" disabled={!!now?.says} onClick={() => (void again(), ask(true))}>
              New password
            </button>
          )
        }
      >
        {now?.says && (
          <p className="ls-under" role="status">
            <Still {...now} />
          </p>
        )}
        {now?.failed && <Refused why={now.look ? `${now.failed} Connect has the one that works.` : now.failed} again={now.again!} look={now.look} />}
        {done && failed && (
          <p className="ls-under" role="alert">
            {failed}
          </p>
        )}
      </Setting>
      <ShellDialog
        open={asking}
        onClose={() => ask(false)}
        onExited={() => setDeploy(true)}
        title={`New password for ${db.branches.length > 1 ? calledBranch(branch, db.branches) : db.name}?`}
        lead={has ? what(has, db.tenant_superuser) : error ? "roll couldn't look up which services and secrets have the old one. Any of them may lose its connection." : "Looking up who has the old one…"}
        className="w-[min(440px,100%)]"
        footer={
          <>
            <Button autoFocus onClick={() => ask(false)}>
              Cancel
            </Button>
            <Button
              data-main
              disabled={!has && !error}
              onClick={() => {
                ask(false);
                void renew(branch, { through: has?.linked[0], late: deploy ? late : [] });
              }}
            >
              New password
            </Button>
          </>
        }
      >
        {late.length > 0 && (
          <Ticks>
            <Tick name={`Deploy ${some(called(late), "services")} again`} on={deploy} set={setDeploy}>
              {late.length > 1 ? "They have" : "It has"} the old one until then, and can't open new connections.
            </Tick>
          </Ticks>
        )}
      </ShellDialog>
    </>
  );
}
