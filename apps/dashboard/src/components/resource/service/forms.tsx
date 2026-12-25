import { useEffect, useRef, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { appsApi, type FormSubmission, type SiteForm } from "@/lib/apps-api";
import { keyTaken } from "@/lib/opened";
import { toDo } from "@/lib/reauth";
import { callQuiet } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { PlaceTools } from "../named";
import { Outline } from "../outline";
import { AskAdmins } from "../people";
import { Button, Failed, Heard, Say } from "../states";
import { Row } from "./alerts-parts";
import type { Desk } from "./desk";
import { At, Environments } from "./parts";
import { ago, dayAt, envName } from "./words";
import "./forms.css";

/** What people sent through a site's own forms: how many everybody sees, what's in them only who asks for it. */
export function Forms({ desk }: { desk: Desk }) {
  const { app, asked, go } = desk;
  const latest = useRef({ asked, go });
  latest.current = { asked, go };
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || !latest.current.asked.item || keyTaken(e)) return;
      e.preventDefault();
      latest.current.go({ item: null });
    };
    document.addEventListener("keydown", key);
    return () => document.removeEventListener("keydown", key);
  }, []);
  return (
    <div className="ap-page">
      <PlaceTools of={<Environments desk={desk} />} />
      <Heard of={app.forms} what="its forms" waiting={<Outline />}>
        {(all) =>
          all.length ? (
            <ul className="ap-ran">
              {all.map((f) => (
                <Row key={f.name} desk={desk} item={f.name} name={f.name} says={`The last ${ago(f.last_at)}`} stands={{ says: `${f.submissions.toLocaleString("en-US")} sent` }}>
                  <Sent desk={desk} form={f} key={app.name} />
                </Row>
              ))}
            </ul>
          ) : (
            <Say title={`Nobody sent a form in ${envName(app.name)} yet`}>Mark a form in its pages with data-roll-form, and what people send shows here.</Say>
          )
        }
      </Heard>
    </div>
  );
}

const PAGE = 50;
const small = (day: string) => day.replace(/^(Today|Yesterday)/, (d) => d.toLowerCase());
/** Opening a form is asking for it, but a link alone isn't: that one waits for a click. */
function Sent({ desk, form }: { desk: Desk; form: SiteForm }) {
  const { came } = usePageAddress();
  const [asked, ask] = useState(!came);
  if (!desk.rights.values)
    return (
      <p className="ap-none">
        What people sent isn't shown to everybody. <AskAdmins environment={{ name: desk.app.name }} />
      </p>
    );
  return asked ? <Messages desk={desk} form={form} /> : <Button onClick={() => ask(true)}>Show what people sent</Button>;
}

/** Kept only here, and gone when it's closed. */
function Messages({ desk: { app, can }, form }: { desk: Desk; form: SiteForm }) {
  const [all, set] = useState<FormSubmission[]>();
  const [more, setMore] = useState(false);
  const [error, fail] = useState<Error>();
  const at = `${app.at}/forms/${encodeURIComponent(form.name)}/submissions?limit=${PAGE}`;
  const gone = useRef(false);
  const read = async (before?: string) => {
    fail(undefined);
    try {
      const page = await toDo(`See what people sent through ${form.name}`, () => callQuiet<FormSubmission[]>(before ? `${at}&before=${encodeURIComponent(before)}` : at));
      if (gone.current) return;
      set((was) => (before ? [...(was ?? []), ...page] : page));
      setMore(page.length === PAGE);
    } catch (e) {
      if (!gone.current) fail(e as Error);
    }
  };
  // One read: each is written down. What comes meanwhile is asked for.
  useEffect(() => {
    gone.current = false;
    void read();
    return () => void (gone.current = true);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [at]);
  if (!all) return error ? <Failed what="what people sent" error={error} again={() => read()} /> : <div className="fo-sent" aria-busy="true" />;
  const newer = all.length ? form.last_at > all[0].created_at : form.submissions > 0;
  const remove = async (m: FormSubmission) => {
    if (!(await confirmAction(`Delete what came ${small(dayAt(m.created_at))}? It can't be brought back.`, { danger: true, action: "Delete it" }))) return;
    if ((await app.act("delete:" + m.id, "Couldn't delete it", async () => (await appsApi.deleteFormSubmission(app.id, app.name, form.name, m.id), true))) && !gone.current) set((was) => was?.filter((x) => x.id !== m.id));
  };
  const deletes = can.in({ name: app.name }).manage;
  return (
    <div className="fo-sent">
      <p className="ap-none">It's recorded who opens these.{newer && <button type="button" onClick={() => void read()}>Show the new ones</button>}</p>
      {!all.length && <p className="ap-none">None are left.</p>}
      {all.map((m) => (
        <article key={m.id}>
          <header>
            <At ms={m.created_at}>{dayAt(m.created_at)}</At>
            {deletes && (
              <button type="button" disabled={!!app.acting} onClick={() => void remove(m)}>
                {app.acting === "delete:" + m.id ? "One moment…" : "Delete"}
              </button>
            )}
          </header>
          <dl>
            {m.fields.map((f, i) => (
              <div key={i}>
                <dt>{f.name}</dt>
                <dd>{/^[^\s@<>"]+@[^\s@<>"]+\.[^\s@<>"]+$/.test(f.value) ? <a href={`mailto:${encodeURIComponent(f.value)}`}>{f.value}</a> : f.value || "Empty"}</dd>
              </div>
            ))}
          </dl>
        </article>
      ))}
      {error ? <Failed what="the earlier ones" error={error} again={() => read(all.at(-1)?.id)} /> : more && <Button onClick={() => void read(all.at(-1)!.id)}>Earlier ones</Button>}
    </div>
  );
}
