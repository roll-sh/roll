import { Database, KeyRound, Pencil, Plus, Trash2 } from "lucide-react";
import { useState } from "react";
import type { OutsideDatabase } from "@/lib/secrets-api";
import { GatewayPicker } from "./gateways";
import { useSecrets } from "./secrets-page";
import { ActorMark, ago, button, card, dangerButton, ErrorNote, errorText, field, ghost, primary, Section, textareaField, useLoad } from "./ui";

const ROLE = /^[a-z_][a-z0-9_]{0,62}$/;

/**
 * Databases outside roll (docs/secrets.md, "Databases outside roll"): Postgres, MySQL, SQL Server, ClickHouse,
 * RabbitMQ, Redis, MongoDB, Elasticsearch/OpenSearch and Cassandra/ScyllaDB servers roll
 * rotates logins on itself. Two roles take turns (managed links), so the one in use keeps working
 * through the grace period while the other gets a new password; a group role gives each dynamic
 * lease a login of its own.
 */
export function OutsideDatabases() {
  const { api } = useSecrets();
  const list = useLoad(() => api.outsideDatabases(), [api]);
  const [adding, setAdding] = useState(false);
  const [name, setName] = useState("");
  const [url, setUrl] = useState("");
  const [roles, setRoles] = useState<[string, string]>(["", ""]);
  const [group, setGroup] = useState("");
  const [ca, setCa] = useState("");
  const [gateway, setGateway] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<string | null>(null);
  const [rotating, setRotating] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [editing, setEditing] = useState<{ id: string; name: string; url: string } | null>(null);
  const pair = roles.every((r) => ROLE.test(r)) && roles[0] !== roles[1];
  const noPair = roles.every((r) => r === "");
  const groupOk = group === "" ? !noPair : ROLE.test(group) && !roles.includes(group);
  const ok = /^[A-Za-z0-9_-]{1,64}$/.test(name) && /^(postgres(ql)?|mysql|rediss?|sqlserver|clickhouse|rabbitmq|mongodb(\+srv)?|elasticsearch|opensearch|cassandra):\/\/\S+@\S+/.test(url.trim()) && (pair || noPair) && groupOk;

  const add = async () => {
    setBusy(true);
    setError(null);
    try {
      await api.addOutsideDatabase({ name, url: url.trim(), roles: noPair ? [] : roles, group: group || undefined, ca: ca.trim() || undefined, gateway: gateway || undefined });
      setAdding(false);
      setName("");
      setUrl("");
      setRoles(["", ""]);
      setGroup("");
      setCa("");
      setGateway("");
      list.reload();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const rotate = (d: OutsideDatabase) => {
    setBusy(true);
    setError(null);
    api.rotateOutsideAdmin(d.id).then(
      () => (setRotating(null), setBusy(false), setNotice(`${d.name}'s admin password is now one only roll knows.`)),
      (e) => (setRotating(null), setBusy(false), setError(errorText(e))),
    );
  };
  const editOk = !!editing && /^[A-Za-z0-9_-]{1,64}$/.test(editing.name) && (editing.url.trim() === "" || /^(postgres(ql)?|mysql|rediss?|sqlserver|clickhouse|rabbitmq|mongodb(\+srv)?):\/\/\S+@\S+/.test(editing.url.trim()));
  const save = (d: OutsideDatabase) => {
    if (!editing || !editOk) return;
    setBusy(true);
    setError(null);
    api.updateOutsideDatabase(d.id, { ...(editing.name !== d.name && { name: editing.name }), ...(editing.url.trim() && { url: editing.url.trim() }) }).then(
      () => (setEditing(null), setBusy(false), list.reload()),
      (e) => (setBusy(false), setError(errorText(e))),
    );
  };
  const del = (d: OutsideDatabase) =>
    api.deleteOutsideDatabase(d.id).then(
      () => (setDeleting(null), list.reload()),
      (e) => (setDeleting(null), setError(errorText(e))),
    );

  return (
    <Section
      title="Databases outside roll"
      aside={
        <button className={button} onClick={() => setAdding((a) => !a)}>
          <Plus className="size-3.5" /> Add a database
        </button>
      }
    >
      <p className="mb-2 text-[11.5px] text-muted">
        Postgres, MySQL, SQL Server, ClickHouse, RabbitMQ, Redis, MongoDB, Elasticsearch, OpenSearch, Cassandra or ScyllaDB that roll doesn&apos;t run (RDS, Supabase, PlanetScale, ElastiCache, Upstash, Elastic Cloud, your own server; MongoDB Atlas has its own section below). Managed: two login roles take turns, roll sets the free one&apos;s password on each rotation, and the
        one in use keeps working through the grace period. Dynamic: each lease gets a login of its own in a group role, valid until the lease ends. Link <span className="font-mono">DB_USER</span> and{" "}
        <span className="font-mono">DB_PASSWORD</span> to it.
      </p>
      <ErrorNote error={error ?? list.error} onDismiss={error ? () => setError(null) : undefined} className="mb-2" />
      {notice && (
        <p className="mb-2 rounded-lg border border-line-2 bg-panel px-3 py-2 text-[12px] text-muted" role="status">
          {notice}{" "}
          <button className="text-accent" onClick={() => setNotice(null)}>
            OK
          </button>
        </p>
      )}
      {adding && (
        <form
          className="rise mb-3 grid gap-2 rounded-xl border border-line-2 bg-panel p-3 sm:grid-cols-[11rem_1fr]"
          onSubmit={(e) => {
            e.preventDefault();
            if (ok && !busy) void add();
          }}
        >
          <label>
            <span className="mb-1 block text-[11px] font-medium text-subtle">Name</span>
            <input autoFocus value={name} onChange={(e) => setName(e.target.value)} placeholder="billing" spellCheck={false} className={`${field} font-mono text-[12px]`} />
          </label>
          <label>
            <span className="mb-1 block text-[11px] font-medium text-subtle">Admin URL (kept sealed; a user that may alter these roles)</span>
            <input value={url} onChange={(e) => setUrl(e.target.value)} placeholder="postgres://admin:…@db.example.com:5432/dashboard, mysql://…, sqlserver://…, clickhouse://…, rabbitmq://…, rediss://…, mongodb+srv://…, elasticsearch://…, opensearch://… or cassandra://…" spellCheck={false} autoComplete="off" className={`${field} font-mono text-[12px]`} />
          </label>
          <div className="sm:col-start-2 flex flex-wrap gap-2">
            {roles.map((r, i) => (
              <label key={i} className="w-44">
                <span className="mb-1 block text-[11px] font-medium text-subtle">Managed login {i + 1}</span>
                <input value={r} onChange={(e) => setRoles((rs) => (i === 0 ? [e.target.value, rs[1]] : [rs[0], e.target.value]))} placeholder={i === 0 ? "app_blue" : "app_green"} spellCheck={false} className={`${field} font-mono text-[12px]`} />
              </label>
            ))}
            <label className="w-44">
              <span className="mb-1 block text-[11px] font-medium text-subtle">Group for dynamic logins</span>
              <input value={group} onChange={(e) => setGroup(e.target.value)} placeholder="app_rw" spellCheck={false} className={`${field} font-mono text-[12px]`} />
            </label>
          </div>
          <div className="sm:col-start-2 max-w-sm">
            <GatewayPicker value={gateway} onChange={setGateway} />
          </div>
          <details className="sm:col-start-2">
            <summary className="cursor-pointer text-[11px] text-subtle select-none">Server CA certificate (Amazon RDS and other private CAs)</summary>
            <textarea value={ca} onChange={(e) => setCa(e.target.value)} rows={4} placeholder="-----BEGIN CERTIFICATE-----" spellCheck={false} className={`${textareaField} mt-1 resize-y font-mono text-[11px]`} />
          </details>
          <div className="sm:col-start-2 flex gap-2">
            <button type="submit" className={primary} disabled={!ok || busy}>
              {busy ? "Connecting…" : "Add database"}
            </button>
            <button type="button" className={ghost} onClick={() => setAdding(false)}>
              Cancel
            </button>
          </div>
        </form>
      )}
      {list.data && list.data.length === 0 && !adding ? (
        <p className="rounded-xl border border-dashed border-line-2 px-3 py-4 text-[12px] text-muted">No databases outside roll. Add one to have roll rotate its login without a script of yours.</p>
      ) : (
        list.data && (
          <div className={`${card} divide-y divide-line`}>
            {list.data.map((d) => (
              <div key={d.id} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2">
                <Database className="size-3.5 text-muted" />
                <span className="font-mono text-[12px]">{d.name}</span>
                <span className="font-mono text-[11.5px] text-subtle">{d.host}</span>
                {d.roles.length > 0 && <span className="font-mono text-[11px] text-muted">{d.roles.join(" ⇄ ")}</span>}
                {d.group && <span className="font-mono text-[11px] text-muted">dynamic in {d.group}</span>}
                {d.gateway && <span className="font-mono text-[11px] text-muted">through {d.gateway}</span>}
                <span className="ml-auto text-[11px] text-subtle">
                  added {ago(d.created_at)} · <ActorMark who={d.created_by} />
                </span>
                {rotating === d.id ? (
                  <span className="flex gap-1">
                    <button className={primary} disabled={busy} onClick={() => rotate(d)}>
                      {busy ? "Rotating…" : "Rotate admin password"}
                    </button>
                    <button className={ghost} onClick={() => setRotating(null)}>
                      Cancel
                    </button>
                  </span>
                ) : deleting === d.id ? (
                  <span className="flex gap-1">
                    <button className={dangerButton} onClick={() => del(d)}>
                      Delete
                    </button>
                    <button className={ghost} onClick={() => setDeleting(null)}>
                      Keep
                    </button>
                  </span>
                ) : (
                  <span className="flex gap-0.5">
                    <button className={ghost} onClick={() => setRotating(d.id)} aria-label={`Rotate ${d.name}'s admin password`} title="Rotate the admin password">
                      <KeyRound className="size-3.5" />
                    </button>
                    <button className={ghost} onClick={() => setEditing(editing?.id === d.id ? null : { id: d.id, name: d.name, url: "" })} aria-label={`Edit the database ${d.name}`} title="Edit">
                      <Pencil className="size-3.5" />
                    </button>
                    <button className={ghost} onClick={() => setDeleting(d.id)} aria-label={`Delete the database ${d.name}`}>
                      <Trash2 className="size-3.5" />
                    </button>
                  </span>
                )}
                {editing?.id === d.id && (
                  <form
                    className="rise grid w-full gap-2 pt-1 sm:grid-cols-[11rem_1fr_auto]"
                    onSubmit={(e) => {
                      e.preventDefault();
                      save(d);
                    }}
                  >
                    <input value={editing.name} onChange={(e) => setEditing({ ...editing, name: e.target.value })} aria-label="Name" spellCheck={false} className={`${field} font-mono text-[12px]`} />
                    <input value={editing.url} onChange={(e) => setEditing({ ...editing, url: e.target.value })} placeholder="A new admin URL (its password changed elsewhere); empty keeps it" aria-label="Admin URL" spellCheck={false} autoComplete="off" className={`${field} font-mono text-[12px]`} />
                    <span className="flex gap-1">
                      <button type="submit" className={primary} disabled={!editOk || busy}>
                        {busy ? "Checking…" : "Save"}
                      </button>
                      <button type="button" className={ghost} onClick={() => setEditing(null)}>
                        Cancel
                      </button>
                    </span>
                  </form>
                )}
              </div>
            ))}
          </div>
        )
      )}
    </Section>
  );
}
