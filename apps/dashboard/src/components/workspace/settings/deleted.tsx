import { useState, type ReactNode } from "react";
import { appsApi } from "@/lib/apps-api";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { searchApi } from "@/lib/search-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { loadWorkspace, useWorkspace } from "@/lib/workspace-store";
import { confirmAction } from "../../confirm-dialog";
import type { Address } from "../../resource/address";
import { Lines, Setting } from "../../resource/settings";
import { Field, InPlace, Unread } from "../../resource/service/settings-parts";
import { envName, refusalOf } from "../../resource/service/words";
import { bringBack, taken } from "./bring-back";
import type { Gone, useGone } from "./gone";
import { Tells, useWho, type Of } from "./parts";
import { few, near } from "./words";

type Kind = Gone["kind"];
/** What each of them is once it's back, as the server brings it back. */
const BACK: Record<Kind, { title: string; comes: ReactNode; not?: ReactNode }> = {
  service: {
    title: "Apps",
    comes: "Its settings, variables, address, files and past deploys, and what it's connected to. It runs again where it ran, and the passwords to open it are the same.",
    not: "Deploys that were waiting, and its sandboxes.",
  },
  search: {
    title: "Search",
    comes: "Its data and settings, on the spot where it was. Its address, password and API keys are the same.",
  },
  secrets: {
    title: "Environments in Secrets",
    comes: "Its names and values with all their versions. Where roll makes a password itself, it makes a new one.",
    not: "Links that show a value once, requests for one, and placeholders.",
  },
};

type Props = Of & { address: Address; gone: ReturnType<typeof useGone> };
/** What was deleted and can still come back whole. */
export function Deleted({ project, may, gone, address }: Props) {
  const has = useWorkspace().kinds;
  const kinds = (Object.keys(BACK) as Kind[]).filter((k) => gone.all.some((g) => g.kind === k));
  return (
    <>
      {kinds.map((k) => (
        <Setting key={k} name={BACK[k].title}>
          <Tells rows={[["Comes back", BACK[k].comes], ["Doesn't", BACK[k].not]]} />
          <Lines>
            {gone.all
              .filter((g) => g.kind === k)
              .map((g) => (
                <One key={g.key} project={project} may={may} it={g} again={gone.again} address={address} />
              ))}
          </Lines>
        </Setting>
      ))}
      {gone.failed && <Unread name={kinds.length ? "Maybe more" : "What was deleted"} again={() => void gone.again()} />}
      {gone.known && !gone.failed && !kinds.length && <Setting hint={`Nothing right now. ${has.has("service") ? "An app you delete stays here for 48 hours, and" : "When you delete"} ${has.has("search") ? "a search or " : ""}an environment in Secrets${has.has("service") ? "" : ", it stays here"} for some days.`} />}
    </>
  );
}

function One({ project, may, it, again, address }: { project: WorkspaceProject; may: boolean; it: Gone; again: () => Promise<unknown>; address: Address }) {
  const who = useWho(project);
  const [busy, set] = useState<"back" | "gone">();
  /** Its name went to another one meanwhile. */
  const [renames, rename] = useState(false);
  const name = it.kind === "secrets" ? envName(it.name) : it.name;
  const doing = async (what: "back" | "gone", run: () => Promise<void>) => {
    set(what);
    await run();
    set(undefined);
  };
  const back = () =>
    doing("back", async () => {
      try {
        await bringBack(it, project, name, address);
        await again();
      } catch (e) {
        if (taken(it, e)) return rename(true);
        noticeFailed(`Couldn't bring ${name} back`, new Error(refusalOf(e)));
      }
    });
  const forGood = async () => {
    if (!(await confirmAction(`Delete ${name} for good? Its settings, variables, past deploys and the files on its disk go now, and nobody can bring it back. Its name is free again.`, { action: "Delete for good", danger: true, word: it.name }))) return;
    void doing("gone", async () => {
      try {
        const left = (await toDo(`Delete ${name} for good`, () => appsApi.remove(it.ref)))?.secrets.kept ?? [];
        await again();
        showNotice(left.length ? { text: `${name} is gone. What it kept in Secrets is still there in ${few(left.map((l) => envName(l.environment)))}: ${left[0].kept}`, error: true } : { text: `${name} is gone for good` });
      } catch (e) {
        noticeFailed(`${name} is still here`, new Error(refusalOf(e)));
      }
    });
  };
  return (
    <li className="ls-line ps-gone">
      <div>
        <b>{name}</b>
        <p>
          Deleted {it.by ? `by ${who(it.by)} ` : ""}
          {near(it.at)}. Gone for good {near(it.until)}.
        </p>
      </div>
      {may && !renames && (
        <>
          {/* First, so the keyboard comes to it before the other one, also when the row above went. */}
          <button type="button" className="ls-button" disabled={!!busy} onClick={() => void back()}>
            {busy === "back" ? "One moment…" : "Bring it back"}
          </button>
          {it.kind === "service" && (
            <button type="button" className="ls-button" data-quiet data-danger disabled={!!busy} onClick={() => void forGood()}>
              {busy === "gone" ? "One moment…" : "Delete for good"}
            </button>
          )}
        </>
      )}
      {renames && (
        <InPlace
          verb="Bring it back"
          close={() => rename(false)}
          under={`Another search is called ${it.name} now. Under a new name its address is a new one too, and its password and API keys are the same.`}
          save={async (said) => {
            const called = said("name").toLowerCase();
            if (!called) return "It needs a name";
            try {
              await toDo(`Bring back ${name}`, () => searchApi.restore(it.ref, called));
            } catch (e) {
              if (taken(it, e)) return `Another search is called ${called} already`;
              throw e;
            }
            await loadWorkspace();
            await again();
            showNotice({ text: `${called} is back` });
          }}
        >
          <Field name="name" says="A new name" defaultValue={`${it.name}-2`} autoFocus />
        </InPlace>
      )}
    </li>
  );
}
