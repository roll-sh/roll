import { useState } from "react";
import { Link2 } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { useKnown } from "@/lib/known";
import { esJson, searchApi, type SearchCluster } from "@/lib/search-api";
import { linkBody, linkTargets, remoteRows, suggestAlias, validAlias, type RemoteInfo, type RemoteLink, type RemoteRow } from "@/lib/search-remotes";
import { Choice, Line, Lines, Pick, Setting } from "../settings";
import { LIST, pathOf, useSearch } from "./data";
import { AddForm, Input, Is, namesIn, Row, useWait } from "./settings-parts";

const STATE: Record<RemoteRow["state"], string> = { connected: "Connected", "no-credentials": "roll has no key for it", unreachable: "Can't be reached", unknown: "" };

/** Other clusters it searches too, as `name:index`. */
export function Others() {
  const { cluster: c, can } = useSearch();
  const { value: links, error, again } = useKnown<RemoteLink[]>(`${pathOf(c.id)}/remotes`, { read: async () => (await searchApi.remotes(c.id)).remotes });
  const [info, hear] = useState<Record<string, RemoteInfo> | null>(null);
  const { busy, run, no } = useWait();
  const rows = links && remoteRows(links, info);
  const ends = c.flavor === "opensearch" ? "Its user there goes with it." : "Its key there goes with it.";
  return (
    <Setting
      name="Other clusters it searches"
      hint="One search here then finds what's in them too, as other:products."
      control={
        can.manage && !!rows?.length ? (
          <button type="button" className="ls-button" disabled={!!busy} onClick={() => void run("ask", async () => hear(await esJson(c.id, "GET", "/_remote/info")))}>
            {busy === "ask" ? "Asking them" : c.status.state === "asleep" ? "Wake it and check" : "Check them"}
          </button>
        ) : (
          !can.manage && rows && !rows.length && <Is>None</Is>
        )
      }
    >
      {(!links || !!rows?.length) && (
        <Lines>
          {!links && (
            <Line>
              <span>{error ? "Couldn't read which" : "Looking…"}</span>
              {!!error && (
                <button type="button" className="ls-button" data-quiet onClick={() => void again()}>
                  Try again
                </button>
              )}
            </Line>
          )}
          {rows?.map((r) => (
            <Line
              key={r.alias}
              label={`Stop searching ${r.alias}`}
              remove={
                can.manage && r.linked && !busy
                  ? async () => {
                      if (await confirmAction(`Stop searching ${r.target} from ${c.name}? Searches for ${r.alias}:… fail then. ${r.minted ? ends : ""}`.trim(), { action: "Stop searching it", danger: true })) await run(r.alias, async () => (await searchApi.unlinkRemote(c.id, r.alias), await again()));
                    }
                  : undefined
              }
            >
              <Link2 />
              <code>{r.alias}:</code>
              <b data-wide>{r.target}</b>
              <span className="ls-gap" />
              <span className="se-state">{busy === r.alias ? "One moment" : [STATE[r.state], r.skipUnavailable === null ? "" : r.skipUnavailable ? "left out when it's down" : "searches fail when it's down"].filter(Boolean).join(", ")}</span>
            </Line>
          ))}
        </Lines>
      )}
      {can.manage && can.contents && links && <Add taken={rows!.map((r) => r.alias)} added={again} />}
      {no}
    </Setting>
  );
}

function Add({ taken, added }: { taken: string[]; added: () => Promise<unknown> }) {
  const { cluster: c } = useSearch();
  const { value: all } = useKnown<SearchCluster[]>(LIST);
  const to = linkTargets(all ?? [], c);
  const [picked, pick] = useState("");
  const [down, whenDown] = useState<"skip" | "fail">("skip");
  const other = to.find((t) => t.name === picked) ?? to[0];
  if (!other) return <p className="ls-under">{`There's no other ${c.flavor === "opensearch" ? "OpenSearch" : "Elasticsearch"} cluster you can reach.`}</p>;
  return (
    <AddForm
      label="Search another one too"
      verb="Add it"
      busy="Adding it"
      under={`Whoever can search ${c.name} finds what's in those indexes too.`}
      send={async (said) => {
        const alias = said("alias");
        if (!validAlias(alias)) return "The name takes letters, digits, - and _, at most 64.";
        if (taken.includes(alias)) return "Another one has that name here.";
        await searchApi.linkRemote(c.id, alias, linkBody(other.name, down === "skip", namesIn(said("indexes"))));
        await added();
      }}
    >
      <Row name="Cluster">
        <Pick label="Which cluster" value={other.name} options={to.map((t) => [t.name, t.name] as const)} onChange={pick} />
      </Row>
      <Row name="Called here">
        <Input key={other.name} name="alias" label="What it's called here" defaultValue={suggestAlias(other.name, taken)} maxLength={64} />
      </Row>
      <Row name="Indexes">
        <Input name="indexes" label="Which of its indexes" placeholder="Every index, or products, logs-*" />
      </Row>
      <Row name="When it's down">
        <Choice label="When it's down" value={down} options={[["skip", "Leave it out"], ["fail", "The search fails"]]} onChange={whenDown} />
      </Row>
    </AddForm>
  );
}
