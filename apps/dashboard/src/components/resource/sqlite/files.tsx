import { useRef, useState } from "react";
import { Download, Upload } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { formatBytes } from "@/lib/roll-api";
import { sqliteApi, type SqliteDb } from "@/lib/sqlite-api";
import { usePage } from "../serverless/data";
import { Setting, type useKept } from "../settings";

function save(data: Blob, name: string) {
  const a = document.createElement("a");
  a.href = URL.createObjectURL(data);
  a.download = name;
  a.click();
  setTimeout(() => URL.revokeObjectURL(a.href), 1000);
}
const isSql = (name: string) => /\.sql$/i.test(name);

/** A SQLite database is one file: taken along, or brought in. */
export function Files({ db, kept }: { db: Pick<SqliteDb, "id" | "name">; kept: ReturnType<typeof useKept> }) {
  const { can, again } = usePage();
  const [busy, set] = useState("");
  const file = useRef<HTMLInputElement>(null);
  const does = async (what: string, run: () => Promise<unknown>, say: string | (() => string)) => {
    set(what);
    await kept.save(run, { say });
    set("");
  };
  const bring = async (from: File) => {
    const sql = isSql(from.name);
    if (sql && !(await confirmAction(`Run ${from.name} on ${db.name}? Everything it says is done, or nothing of it if a part fails.`, { action: "Run it", danger: false }))) return;
    let size = 0;
    await does(
      "in",
      async () => {
        size = (await sqliteApi.import(db.id, from, sql ? "sql" : "sqlite")).size_bytes;
        await again();
      },
      () => `${from.name} is in ${db.name}, which is ${formatBytes(size)} now`,
    );
  };
  return (
    <>
      <Setting name="Take it along" hint="Everything in it, as it is right now.">
        {can.contents && (
          <div className="sv-file">
            {(["sqlite", "sql"] as const).map((format) => (
              <button key={format} type="button" className="ls-button" disabled={!!busy} onClick={() => void does(format, async () => save(await sqliteApi.dump(db.id, format), `${db.name}.${format === "sql" ? "sql" : "sqlite"}`), "It's in your downloads")}>
                <Download />
                {busy === format ? "One moment" : format === "sql" ? "As SQL" : "As a SQLite file"}
              </button>
            ))}
          </div>
        )}
      </Setting>
      {can.change && can.contents && (
        <Setting name="Bring a file in" hint="A SQLite file goes into a database that has no tables yet. A file of SQL runs on whatever is there.">
          <div className="sv-file">
            <button type="button" className="ls-button" disabled={!!busy} onClick={() => file.current?.click()}>
              <Upload />
              {busy === "in" ? "One moment" : "Choose a file"}
            </button>
            <input
              ref={file}
              hidden
              type="file"
              aria-label="A SQLite file, or SQL"
              accept=".sqlite,.sqlite3,.db,.sql"
              onChange={(e) => {
                const from = e.target.files?.[0];
                e.target.value = "";
                if (from) void bring(from);
              }}
            />
          </div>
        </Setting>
      )}
    </>
  );
}
