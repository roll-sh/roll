import { useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import type { HostCertificate, SshCa, UserCertificate } from "@/lib/secrets-api";
import { send } from "@/lib/secrets-call";
import { publicKeyProblem } from "@/lib/secrets-ssh";
import { Choice, Pick as Choose } from "../settings";
import { Chips, Fact, Fold } from "../values";
import { PutInSecrets } from "./cert-put";
import { calledAfter, domainWrong, fills, fromWrong, list, loginsWrong, nameWrong, webWrong } from "./certs";
import { Ask, CertForm, Copied, forLong, InSecrets, Made, marks, numberWrong, OnlyIn, useDo, useFields, type Of } from "./certs-form";
import { Code } from "./connect";
import { pathOf } from "./data";
import { Input } from "./let-in";
import type { Room } from "./several";
import { word } from "./ways";
import { listed, many, when } from "./words";

export function SshForm({ room: { of, project }, back, done }: { room: Room; back: () => void; done: (id: string) => void }) {
  const { v, set } = useFields({ logins: "", hosts: "", hours: "8", name: "", days: "", from: "", command: "" });
  const [envs, setEnvs] = useState<string[]>([]);
  const name = v.name.trim() || calledAfter(v.logins, "servers");
  const hosts = list(v.hosts.toLowerCase());
  const wrong = { logins: list(v.logins).length ? loginsWrong(v.logins) : hosts.length ? undefined : "Say who logs in, or which servers", hosts: hosts.length ? domainWrong(v.hosts) : undefined, hours: v.hours.trim() ? numberWrong(v.hours, 1, 168) : "Say how long" };
  const rare = { name: nameWrong(name), days: numberWrong(v.days, 1, 397), from: v.from.trim() ? fromWrong(v.from) : undefined };
  const save = async () => {
    const made = await send<SshCa>("POST", `${pathOf(project.id)}/ssh-cas`, {
      name,
      principals: list(v.logins),
      max_hours: +v.hours,
      ...(hosts.length && { host_domains: hosts }),
      ...(v.days.trim() && { max_host_days: +v.days }),
      ...(envs.length && { environments: envs }),
      ...(v.from.trim() && { source_address: list(v.from) }),
      ...(v.command.trim() && { force_command: v.command.trim() }),
    });
    done(made.id);
  };
  return (
    <CertForm
      head={{ mark: marks.ssh, title: "SSH logins that end by themselves", does: "Your servers trust one key, roll's. Nobody has a key of their own on them any more" }}
      back={back}
      say={`Add ${name}`}
      word="Make it"
      doing="Making it…"
      wrong={Object.values(wrong).some(Boolean)}
      rareWrong={Object.values(rare).some(Boolean)}
      save={save}
      rare={(tried) => (
        <>
          <Input field={{ id: "name", label: "Name", placeholder: name }} value={v.name} set={set("name")} shown={tried ? rare.name : undefined} />
          <OnlyIn of={of} on={envs} set={setEnvs} />
          <Input field={{ id: "from", label: "Only from", placeholder: "10.0.0.0/8", hint: "Every login has to come from there" }} value={v.from} set={set("from")} shown={tried ? rare.from : undefined} />
          <Input field={{ id: "command", label: "Only runs", placeholder: "/usr/bin/deploy", hint: "Every login runs this, and gets no shell" }} value={v.command} set={set("command")} />
          {hosts.length > 0 && <Input field={{ id: "days", label: "A server's lasts days", placeholder: "90" }} value={v.days} set={set("days")} shown={tried ? rare.days : undefined} />}
        </>
      )}
    >
      {(tried) => (
        <>
          <Input field={{ id: "logins", label: "Logs in as", placeholder: "deploy, ubuntu" }} value={v.logins} set={set("logins")} auto shown={tried ? wrong.logins : undefined} />
          <Input field={{ id: "hours", label: "Hours at most", placeholder: "8", hint: "A login can't be taken back, so keep it short" }} value={v.hours} set={set("hours")} shown={tried ? wrong.hours : undefined} />
          <Input field={{ id: "hosts", label: "Servers under", placeholder: "svc.internal", hint: "Optional. Then ssh knows your servers, and never asks whether to trust one" }} value={v.hosts} set={set("hosts")} shown={tried ? wrong.hosts : undefined} />
        </>
      )}
    </CertForm>
  );
}

const trusts = (x: SshCa) => `echo ${word(x.public_key)} | sudo tee /etc/ssh/roll-${x.name}.pub
echo 'TrustedUserCAKeys /etc/ssh/roll-${x.name}.pub' | sudo tee /etc/ssh/sshd_config.d/roll-${x.name}.conf
sudo systemctl reload ssh || sudo systemctl reload sshd`;

export function SshOpened({ room, x, again }: Of<SshCa>) {
  const { of, project, can } = room;
  const { busy, run } = useDo(async () => (of.changed(), await again()));
  const [doing, setDoing] = useState<"put" | "sign">();
  const close = () => setDoing(undefined);
  const at = `${pathOf(project.id)}/ssh-cas/${encodeURIComponent(x.id)}`;
  const those = fills(of.secrets, x.id);
  const taken = those.length > 0;
  const nameOf = (slug: string) => of.envs.find((e) => e.slug === slug)?.name ?? slug;
  const users = x.principals.length > 0;
  const hosts = (x.host_domains ?? []).length > 0;
  /** What the server takes for each of the two: opening and changing everywhere for a login, an admin for a server. */
  const may = { login: users && can.change && can.contents, server: hosts && can.manage };
  // `roll ssh` looks for these two names unless it's told others.
  const cert = those.find((s) => /CERT/.test(s.key))?.key ?? "SSH_CERT";
  const key = those.find((s) => s.key !== cert)?.key ?? "SSH_KEY";
  const line = `roll ssh -e ${those[0]?.envs[0] ?? x.environments?.[0] ?? of.envs[0]?.slug ?? "production"}${cert === "SSH_CERT" ? "" : ` --cert ${cert}`}${key === "SSH_KEY" ? "" : ` --identity ${key}`} -- ${x.principals[0]}@${x.host_domains?.[0] ? `web1.${x.host_domains[0]}` : "YOUR_SERVER"}`;
  const remove = async () => {
    if (!(await confirmAction(`Delete ${x.name}? Its key is gone for good, so servers that only trust it let nobody new in. Logins that are out work until they end.`, { action: "Delete", danger: true, word: x.name }))) return;
    await run(`Delete ${x.name}`, () => send("DELETE", at), `${x.name} is deleted`);
  };
  return (
    <>
      {doing === "put" && <PutInSecrets room={room} what={{ sort: "ssh", id: x.id, name: x.name, environments: x.environments, logins: x.principals, most: x.max_hours }} close={close} />}
      {doing === "sign" && <Sign x={x} at={at} may={may} close={close} />}
      <div className="sk-facts">
        {users && (
          <Fact name="Logs in as">
            <b>{listed(x.principals)}</b>
          </Fact>
        )}
        {hosts && (
          <Fact name="Servers under">
            <b>{listed(x.host_domains!)}</b>
          </Fact>
        )}
        {users && <InSecrets of={of} id={x.id} />}
        {users && (
          <Fact name="A login lasts">
            <b>{many(x.max_hours, "hour")} at most</b>
          </Fact>
        )}
        {hosts && (
          <Fact name="A server's lasts">
            <b>{many(x.max_host_days, "day")} at most</b>
          </Fact>
        )}
        {x.environments && (
          <Fact name="Only in">
            <b>{listed(x.environments.map(nameOf))}</b>
          </Fact>
        )}
        {x.source_address && (
          <Fact name="Only from">
            <b>{listed(x.source_address)}</b>
          </Fact>
        )}
        {x.force_command && (
          <Fact name="Only runs">
            <b>
              <code>{x.force_command}</code>
            </b>
          </Fact>
        )}
        <Made x={x} />
      </div>
      {!doing && (
        <div className="sk-actions sk-over">
          {can.manage && users && (
            <button className="sk-button sk-outline" onClick={() => setDoing("put")}>
              {taken ? "Put it in more secrets" : "Put it in secrets"}
            </button>
          )}
          {(may.login || may.server) && (
            <button className="sk-button" onClick={() => setDoing("sign")}>
              Sign a key
            </button>
          )}
          {can.manage && !taken && !of.half && (
            <button className="sk-button" data-danger disabled={busy} onClick={() => void remove()}>
              Delete
            </button>
          )}
        </div>
      )}
      <div className="sk-folds">
        {users && (
          <Fold title="Let it in on a server">
            <Code>{trusts(x)}</Code>
            <div className="sk-facts">
              <Copied name="Its public key" text={x.public_key} />
            </div>
          </Fold>
        )}
        {users && (
          <Fold title="Log in">
            {taken ? <Code>{line}</Code> : <p className="sk-note">Put it in secrets first. Then roll ssh logs anybody in who may see them.</p>}
          </Fold>
        )}
        {x.known_hosts && (
          <Fold title="Make ssh know your servers">
            <Code>{`echo ${word(x.known_hosts)} >> ~/.ssh/known_hosts`}</Code>
            <p className="sk-note">Each server needs a certificate first. Sign its key here, and put it where HostCertificate says.</p>
          </Fold>
        )}
      </div>
      {can.manage && taken && !doing && <p className="sk-note">It can be deleted once no secret uses it.</p>}
    </>
  );
}

/** A key that's there already: somebody's own, or a server's. Only its public line comes here. */
function Sign({ x, at, may, close }: { x: SshCa; at: string; may: { login: boolean; server: boolean }; close: () => void }) {
  const [of, setOf] = useState<"login" | "server">(may.login ? "login" : "server");
  const { v, set } = useFields({ key: "", hosts: "", days: String(Math.min(90, x.max_host_days)), from: "", command: "" });
  const [logins, setLogins] = useState<string[]>(x.principals.length === 1 ? x.principals : []);
  const [minutes, setMinutes] = useState(Math.min(60, x.max_hours * 60));
  const [made, setMade] = useState<UserCertificate | HostCertificate>();
  const login = of === "login";
  const wrong = {
    key: v.key.trim() ? (publicKeyProblem(v.key) ?? undefined) : "It's needed",
    logins: login && !logins.length ? "Pick one" : undefined,
    hosts: login ? undefined : list(v.hosts).length ? (webWrong(v.hosts) ? `Names under ${listed(x.host_domains ?? [])}` : undefined) : "Say which server",
    days: login ? undefined : v.days.trim() ? numberWrong(v.days, 1, x.max_host_days) : "Say how long",
  };
  const from = login && v.from.trim() ? fromWrong(v.from) : undefined;
  if (made) {
    const host = "known_hosts" in made;
    return (
      <section className="sk-trusts">
        <h3>
          For {listed(host ? made.hosts : made.principals)}, until {host ? when(made.valid_before) : new Date(made.valid_before).toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" })}
        </h3>
        <Code>{made.certificate}</Code>
        <p className="sk-note">{host ? "Save it on the server next to its key, as /etc/ssh/ssh_host_ed25519_key-cert.pub, and add this to sshd_config:" : "Save it next to the key, with -cert.pub at the end of its name. ssh finds it there."}</p>
        {host && <Code>HostCertificate /etc/ssh/ssh_host_ed25519_key-cert.pub</Code>}
        <div className="sk-actions">
          <button className="sk-button sk-outline" onClick={() => (setMade(undefined), set("key")(""))}>
            Sign another
          </button>
          <button className="sk-button" onClick={close}>
            Done
          </button>
        </div>
      </section>
    );
  }
  return (
    <CertForm
      back={close}
      say={`Sign a key with ${x.name}`}
      word="Sign it"
      doing="Signing it…"
      wrong={Object.values(wrong).some(Boolean)}
      rareWrong={from}
      save={async () =>
        setMade(
          login
            ? await send<UserCertificate>("POST", `${at}/sign-user`, { public_key: v.key.trim(), principals: logins, ttl_minutes: minutes, ...(v.from.trim() && { source_address: list(v.from) }), ...(v.command.trim() && { force_command: v.command.trim() }) })
            : await send<HostCertificate>("POST", `${at}/sign-host`, { public_key: v.key.trim(), hosts: list(v.hosts.toLowerCase()), days: +v.days }),
        )
      }
      rare={
        login
          ? (tried) => (
              <>
                <Input field={{ id: "from", label: "Only from", placeholder: x.source_address ? listed(x.source_address) : "Anywhere" }} value={v.from} set={set("from")} shown={tried ? from : undefined} />
                {!x.force_command && <Input field={{ id: "command", label: "Only runs", placeholder: "Anything, with a shell" }} value={v.command} set={set("command")} />}
              </>
            )
          : undefined
      }
    >
      {(tried) => (
        <>
          {may.login && may.server && (
            <Ask label="It's for">
              <Choice label="It's for" value={of} options={[["login", "Somebody who logs in"], ["server", "A server"]]} onChange={setOf} />
            </Ask>
          )}
          <Input field={{ id: "key", label: "Public key", placeholder: "ssh-ed25519 AAAA…", hint: login ? "The .pub line, as in ~/.ssh/id_ed25519.pub" : "From /etc/ssh/ssh_host_ed25519_key.pub on the server", lines: true }} value={v.key} set={set("key")} auto shown={(tried || /PRIVATE KEY/.test(v.key)) && wrong.key ? wrong.key : undefined} />
          {login ? (
            <>
              <Ask label="Logs in as" wrong={tried ? wrong.logins : undefined}>
                <Chips label="Logs in as" of={x.principals.map((p) => ({ slug: p, name: p }))} on={logins} set={setLogins} />
              </Ask>
              <Ask label="Works for">
                <Choose label="Works for" value={minutes} options={[...new Set([15, 60, 240, 480, 1440, 10080, x.max_hours * 60])].filter((m) => m <= x.max_hours * 60).sort((a, b) => a - b).map((m) => [m, forLong(m)] as const)} onChange={setMinutes} />
              </Ask>
            </>
          ) : (
            <>
              <Input field={{ id: "hosts", label: "Its names", placeholder: `db1.${x.host_domains?.[0] ?? "svc.internal"}` }} value={v.hosts} set={set("hosts")} shown={tried ? wrong.hosts : undefined} />
              <Input field={{ id: "days", label: "Lasts days", placeholder: "90" }} value={v.days} set={set("days")} shown={tried ? wrong.days : undefined} />
            </>
          )}
        </>
      )}
    </CertForm>
  );
}
