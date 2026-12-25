import { useRef, useState } from "react";
import { Download, Upload } from "lucide-react";
import { appsApi } from "@/lib/apps-api";
import { filesFromDrop, tarOf } from "@/lib/bundle";
import { toDo, withReauth } from "@/lib/reauth";
import { confirmAction } from "@/components/confirm-dialog";
import { Refused } from "../settings";
import { Button } from "../states";
import type { Desk } from "./desk";
import { useWait } from "./settings-parts";
import { onlyFile } from "./tar";
import { envName } from "./words";

const MOST = 100 << 20;
/** `/app/logs/today` beside `/app/logs/x` when it's written `today`. */
const from = (path: string, link: string) => decodeURIComponent(new URL(encodeURI(link), `file://${encodeURI(path)}`).pathname);
function save(name: string, what: Blob) {
  const url = URL.createObjectURL(what);
  Object.assign(document.createElement("a"), { href: url, download: name }).click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/** Out of the app that runs, and into it. */
export function Files({ desk, instance }: { desk: Desk; /** Just that one. Without it, whichever answers. */ instance?: string }) {
  const { app } = desk;
  const disk = app.service.value!.run.volume?.mount;
  if (app.env.value!.paused) return null;
  return (
    <section className="ap-inout">
      <header className="ap-head">
        <h2>Files</h2>
      </header>
      <div>
        <Out desk={desk} instance={instance} />
        <In desk={desk} instance={instance} disk={disk} />
      </div>
      <p className="ap-none">
        {disk ? `Only what's in ${disk} stays. The rest is gone when the instance is, at the latest with the next deploy.` : "What you put in is gone when the instance is, at the latest with the next deploy."} Who took out or put in what is written down too.
      </p>
    </section>
  );
}

function Out({ desk: { app }, instance }: { desk: Desk; instance?: string }) {
  const [path, set] = useState("");
  const [done, say] = useState("");
  const { busy, no, run } = useWait();
  const take = () => {
    const at = path.trim();
    say("");
    void run(async () => {
      if (!at.startsWith("/")) throw new Error("It starts with /, as in /app/report.csv");
      const { tar } = await toDo(`Take a file out of ${envName(app.name)}`, () => withReauth(() => appsApi.downloadFiles(app.id, app.name, at, instance)));
      const name = at.replace(/\/+$/, "").split("/").pop() || "files";
      const one = await onlyFile(tar);
      if (one && "link" in one) {
        const to = from(at, one.link);
        set(to);
        throw new Error(`${at} is a link. What it leads to is ${to}`);
      }
      save(one ? name : `${name}.tar`, one ? one.file : tar);
      say(one ? `${name} is with your downloads.` : `${name}.tar is with your downloads, with all that's in the folder.`);
    });
  };
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        if (!busy && path.trim()) take();
      }}
    >
      <div className="ap-typed">
        <input value={path} onChange={(e) => set(e.target.value)} placeholder="/app/report.csv" aria-label="A file or a folder to take out" autoComplete="off" autoCapitalize="off" spellCheck={false} />
        <Button type="submit" disabled={busy || !path.trim()}>
          <Download />
          {busy ? "Taking it out…" : "Take it out"}
        </Button>
      </div>
      {no ? <Refused {...no} /> : <p role="status">{done || "A file or a folder, by its path in the app"}</p>}
    </form>
  );
}

function In({ desk: { app }, instance, disk }: { desk: Desk; instance?: string; disk?: string }) {
  const [dir, set] = useState(disk ?? "/tmp");
  const [over, setOver] = useState(false);
  const [done, say] = useState("");
  const chooser = useRef<HTMLInputElement>(null);
  const { busy, no, run } = useWait();
  const put = async (files: readonly { path: string; file: File }[]) => {
    const to = dir.trim();
    if (!files.length || busy) return;
    say("");
    const them = files.length === 1 ? files[0].path : `${files.length} files`;
    const stays = disk && (to + "/").startsWith(disk.replace(/\/*$/, "/"));
    if (stays && !(await confirmAction(`Put ${them} in ${to}? It's the app's disk in ${envName(app.name)}. A file there with the same name is replaced, and that can't be undone.`, { action: "Put in", danger: true }))) return;
    void run(async () => {
      if (!to.startsWith("/")) throw new Error("It starts with /, as in /tmp");
      if (files.reduce((n, f) => n + f.file.size, 0) > MOST) throw new Error("100 MB at once is the most");
      const read = await Promise.all(files.map(async ({ path, file }) => ({ path, data: new Uint8Array(await file.arrayBuffer()) })));
      const { instance: at } = await toDo(`Put files in ${envName(app.name)}`, () => withReauth(() => appsApi.uploadFiles(app.id, app.name, to, tarOf(read), instance)));
      say(`${them} ${files.length === 1 ? "is" : "are"} in ${to} of ${at}.`);
    });
  };
  return (
    <div
      onDragOver={(e) => {
        if (!e.dataTransfer.types.includes("Files")) return;
        e.preventDefault();
        setOver(true);
      }}
      onDragLeave={(e) => !e.currentTarget.contains(e.relatedTarget as Node) && setOver(false)}
      onDrop={(e) => {
        e.preventDefault();
        setOver(false);
        const { items } = e.dataTransfer;
        // One folder comes without its own name.
        const folder = items.length === 1 && items[0].webkitGetAsEntry()?.isDirectory;
        void filesFromDrop(items).then(({ name, files }) => put(folder ? files.map((f) => ({ ...f, path: `${name}/${f.path}` })) : files));
      }}
    >
      <div className="ap-typed" data-over={over || undefined}>
        <input value={dir} onChange={(e) => set(e.target.value)} placeholder="/tmp" aria-label="The folder to put files in" autoComplete="off" autoCapitalize="off" spellCheck={false} />
        <Button disabled={busy || !dir.trim()} onClick={() => chooser.current!.click()}>
          <Upload />
          {busy ? "Putting it in…" : "Put files in"}
        </Button>
        <input
          type="file"
          multiple
          hidden
          ref={chooser}
          onChange={(e) => {
            void put([...(e.target.files ?? [])].map((file) => ({ path: file.name, file })));
            // The same one again counts too.
            e.target.value = "";
          }}
        />
      </div>
      {no ? <Refused {...no} /> : <p role="status">{done || "Choose them or drop them here. One with the same name is replaced"}</p>}
    </div>
  );
}
