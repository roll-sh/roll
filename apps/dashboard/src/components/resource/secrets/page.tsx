import { useRef } from "react";
import { Plus, Search } from "lucide-react";
import { usePageAddress } from "../address";
import { ResourcePage } from "../head";
import type { KindPage, PageProps } from "../page";
import { Outline } from "../outline";
import { Button, Heard, Lost } from "../states";
import { PeopleScope } from "@/components/secrets/people";
import { secretsAhead, useFolders, useProject } from "./data";
import { Approvals } from "./asks";
import { Certs } from "./certs-place";
import { Compare } from "./compare-place";
import { Connect } from "./connect";
import { Links } from "./links-place";
import { Log } from "./log";
import { Machines } from "./machines";
import { Overview } from "./overview";
import { Rotations } from "./rotation-place";
import { Settings } from "./settings";
import { Sources } from "./sources";
import { Syncs } from "./syncs-place";
import { WhereAsked } from "./where";
import { toFixSaid } from "./words";
import "./secrets.css";

function Page({ card, project, can }: PageProps) {
  const of = useProject(card.ref, can);
  const { asked, go } = usePageAddress();
  const find = useRef<HTMLInputElement>(null);
  const add = () => go({ add: "one", item: null, place: null });
  /** "2 secrets to fix" leads to those two, wherever it's read. */
  const toFix = () => {
    go({ place: null, item: null, add: null });
    requestAnimationFrame(() => document.querySelector(".sk-urgent")?.scrollIntoView({ block: "nearest" }));
  };
  const itsFolder = asked.item?.startsWith("/") && !asked.place ? asked.item.slice(0, asked.item.lastIndexOf("/")) || "/" : "/";
  const known = useFolders(of, [itsFolder]);
  const lost = !!asked.item && !asked.place && !!of.grids.value && known && !of.secrets.some((s) => s.id === asked.item);
  return (
    <>
    <WhereAsked />
    <ResourcePage
      {...(of.health.error && !of.health.value && { state: "Couldn't check them", tone: "quiet" as const })}
      {...(of.health.value && of.bad.length > 0 && { state: toFixSaid(of.bad), tone: "bad" as const, onState: toFix })}
      notice={lost && <Lost clear={() => go({ item: null }, true)}>There's no such secret here.</Lost>}
      main={
        can.anywhere.change && (
          <Button data-main={asked.add ? undefined : ""} onClick={add}>
            <Plus />
            Add
          </Button>
        )
      }
      actions={[
        { id: "find", name: "Find a secret", icon: Search, letter: "/", shown: false, run: () => (go({ place: null }), requestAnimationFrame(() => find.current?.focus())) },
        ...(can.anywhere.change ? [{ id: "add", name: "Add a secret", icon: Plus, letter: "n", also: "new create paste env", shown: false, run: add }] : []),
      ]}
      places={{
        overview: (
          <Heard of={of.both} what="these secrets" waiting={<Outline />}>
            {() => <Overview of={of} project={project} can={can} find={find} />}
          </Heard>
        ),
        connect: (
          <Heard of={of.both} what="these secrets">
            {() => <Connect of={of} project={project} can={can} />}
          </Heard>
        ),
        approvals: (
          <Heard of={of.overview} what="these requests">
            {() => (
              <PeopleScope project={project.id}>
                <Approvals of={of} project={project} can={can} />
              </PeopleScope>
            )}
          </Heard>
        ),
        machines: (
          <Heard of={of.overview} what="what's let in">
            {() => (
              <PeopleScope project={project.id}>
                <Machines of={of} project={project} can={can} />
              </PeopleScope>
            )}
          </Heard>
        ),
        sources: (
          <Heard of={of.both} what="where values come from">
            {() => (
              <PeopleScope project={project.id}>
                <Sources of={of} project={project} can={can} />
              </PeopleScope>
            )}
          </Heard>
        ),
        rotation: (
          <Heard of={of.both} what="what's rotated">
            {() => (
              <PeopleScope project={project.id}>
                <Rotations of={of} project={project} can={can} />
              </PeopleScope>
            )}
          </Heard>
        ),
        keys: (
          <Heard of={of.both} what="keys and certificates">
            {() => (
              <PeopleScope project={project.id}>
                <Certs of={of} project={project} can={can} />
              </PeopleScope>
            )}
          </Heard>
        ),
        compare: (
          <Heard of={of.both} what="these secrets">
            {() => (
              <PeopleScope project={project.id}>
                <Compare of={of} project={project} can={can} />
              </PeopleScope>
            )}
          </Heard>
        ),
        syncs: (
          <Heard of={of.both} what="where they're sent">
            {() => (
              <PeopleScope project={project.id}>
                <Syncs of={of} project={project} can={can} />
              </PeopleScope>
            )}
          </Heard>
        ),
        links: (
          <Heard of={of.both} what="which links are open">
            {() => (
              <PeopleScope project={project.id}>
                <Links of={of} project={project} can={can} />
              </PeopleScope>
            )}
          </Heard>
        ),
        activity: (
          <Heard of={of.overview} what="this activity">
            {() => (
              <PeopleScope project={project.id}>
                <Log of={of} project={project} can={can} />
              </PeopleScope>
            )}
          </Heard>
        ),
        settings: (
          <Heard of={of.overview} what="these settings">
            {() => (
              <PeopleScope project={project.id}>
                <Settings of={of} project={project} can={can} />
              </PeopleScope>
            )}
          </Heard>
        ),
      }}
    />
    </>
  );
}

export default { Page, before: secretsAhead } satisfies KindPage;
