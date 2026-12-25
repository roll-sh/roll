import { useState, type ReactNode } from "react";
import { Plus } from "lucide-react";
import { appsApi, type Service } from "@/lib/apps-api";
import { useKnown } from "@/lib/known";
import { accessKnown, filesSaid, type FileAccess } from "@/lib/linkable";
import { noticeFailed, showNotice } from "@/lib/notice";
import { useProjectCan } from "@/lib/project-can";
import { toDo } from "@/lib/reauth";
import { ApiError } from "@/lib/roll-api";
import { canDo } from "@/lib/workspace-api";
import { manages } from "@/lib/workspace-members";
import { AccessOf, AccessPick, useMayGive } from "../link-access";
import { useOpenCard } from "../open";
import { Line, Lines, Pick, Setting } from "../settings";
import { AppLink } from "../used-by";
import { AppsThatCan } from "../who-can";
import { useHere } from "./data";

/** The project's apps: those that use this bucket, those that could, and whether a link can be one that only reads. */
function useApps() {
  const { project } = useOpenCard();
  const { main } = useHere();
  const { said } = useProjectCan(project);
  const { value, again } = useKnown<Service[]>(project.id ? "the apps of " + project.id : null, { every: 30_000, read: () => appsApi.services(project.id) });
  const linkOf = (s: Service) => s.links?.find((l) => l.kind === "bucket" && l.ref === main.name);
  const may = (s: Service) => (said ? canDo(said, `service:${s.id}`, undefined, "write") === "yes" : manages(project.role));
  return { project, bucket: main.name, value, again, linkOf, may, known: accessKnown(value) };
}
type Its = ReturnType<typeof useApps>;

const Access = ({ s, of }: { s: Service; of: Its }) => <AccessOf app={s} bucket={of.bucket} access={of.linkOf(s)?.access} project={of.project} may={of.known && of.may(s)} changed={of.again} />;

/** In Settings: the apps that have a key, and what it lets them do. */
export function AppsHere() {
  const of = useApps();
  const users = of.value?.filter(of.linkOf);
  if (!users) return <AppsThatCan />;
  if (!users.length) return null;
  return (
    <Setting name="Apps that use it">
      <Lines>
        {users.map((s) => (
          <Line key={s.id}>
            <AppLink {...s} />
            <span className="ls-gap" />
            <Access s={s} of={of} />
          </Line>
        ))}
      </Lines>
    </Setting>
  );
}

/** In Connect: the same, and one more. Under them `children`, the keys for anywhere else, which step aside while an app is being connected: the popup has no room for both. */
export function Apps({ children }: { children: ReactNode }) {
  const of = useApps();
  const { bucket, main } = useHere();
  const gives = useMayGive(of.project, of.bucket);
  const [asks, ask] = useState(false);
  // They use the bucket itself, not its branches.
  const all = bucket.id === main.id ? (of.value ?? []) : [];
  const users = all.filter(of.linkOf);
  const others = (of.known ? gives.read : gives.write) ? all.filter((s) => !of.linkOf(s) && !s.template && of.may(s)) : [];
  const alone = asks && others.length > 0;
  return (
    <>
      {(users.length > 0 || others.length > 0) && (
        <section className="bk-apps" aria-label={`Apps in ${of.project.name}`}>
          <h3>Apps in {of.project.name}</h3>
          {users.length > 0 && (
            <Lines>
              {users.map((s) => (
                <Line key={s.id}>
                  <AppLink {...s} />
                  <span className="ls-gap" />
                  <Access s={s} of={of} />
                </Line>
              ))}
            </Lines>
          )}
          {others.length > 0 && <Another of={of} others={others} write={gives.write} asks={asks} ask={ask} />}
          {!alone && <h3>Anywhere else</h3>}
        </section>
      )}
      {!alone && children}
    </>
  );
}

function Another({ of, others, write, asks, ask }: { of: Its; others: Service[]; write: boolean; asks: boolean; ask: (now: boolean) => void }) {
  const { bucket, project, known } = of;
  const [id, pick] = useState("");
  const [access, set] = useState<FileAccess>("read");
  /** Another link gives one of its names already: a word in front of each. */
  const [prefix, name] = useState<string>();
  const [busy, setBusy] = useState(false);
  const app = others.find((s) => s.id === id) ?? others[0];
  const close = () => (ask(false), name(undefined), set("read"));
  const connect = async () => {
    setBusy(true);
    try {
      await toDo(`Connect ${app.name} to ${bucket}`, () => appsApi.link(app.id, "bucket", bucket, prefix || undefined, undefined, known ? access : undefined));
      showNotice({
        text: `${filesSaid(app.name, bucket, known ? access : undefined).slice(0, -1)} from its next deploy`,
        action: { label: "Undo", run: () => void appsApi.unlink(app.id, "bucket", bucket).then(of.again, (e) => noticeFailed("Couldn't undo it", e)) },
      });
      close();
      await of.again();
    } catch (e) {
      if (e instanceof ApiError && e.status === 409 && prefix === undefined) name(bucket.toUpperCase().replace(/[^A-Z0-9]+/g, "_"));
      else noticeFailed(`Couldn't connect ${app.name}`, e);
    }
    setBusy(false);
  };
  if (!asks)
    return (
      <button type="button" className="ls-add" onClick={() => ask(true)}>
        <Plus />
        Connect an app
      </button>
    );
  return (
    <form
      className="bk-another"
      onSubmit={(e) => {
        e.preventDefault();
        if (!busy) void connect();
      }}
    >
      {others.length > 1 ? <Pick label="Which app" value={app.id} options={others.map((s) => [s.id, s.name] as const)} onChange={pick} /> : <b>{app.name}</b>}
      {known ? <AccessPick value={access} set={set} may={write} project={project} /> : <p>{filesSaid(app.name, bucket)}</p>}
      {prefix !== undefined && (
        <label>
          <span>{app.name} has variables of these names already. In front of each new one:</span>
          <input autoFocus value={prefix} spellCheck={false} autoComplete="off" onChange={(e) => name(e.target.value.toUpperCase().replace(/[^A-Z0-9_]/g, "_"))} />
        </label>
      )}
      <div>
        <button type="submit" className="rp-button" data-main="" disabled={busy || prefix === ""}>
          {busy ? "Connecting…" : `Connect ${app.name}`}
        </button>
        <button type="button" className="rp-place" onClick={close}>
          Cancel
        </button>
      </div>
    </form>
  );
}
