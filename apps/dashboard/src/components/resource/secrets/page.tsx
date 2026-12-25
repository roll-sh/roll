import { useRef } from "react";
import { FileSearch, GitPullRequest, Plus, Search } from "lucide-react";
import { usePageAddress } from "../address";
import { ResourcePage } from "../head";
import type { KindPage, PageProps } from "../page";
import { Outline } from "../outline";
import { Pick } from "../settings";
import { Button, Heard, Lost } from "../states";
import { PeopleScope } from "@/components/secrets/people";
import { noticeFailed, showNotice } from "@/lib/notice";
import { secretsAhead, useFolders, useProject } from "./data";
import { AskFirst } from "./ask-first";
import { Approvals } from "./asks";
import { Certs } from "./certs-place";
import { Compare } from "./compare-place";
import { Connect } from "./connect";
import { Links } from "./links-place";
import { Log } from "./log";
import { Machines } from "./machines";
import { Overview } from "./overview";
import { usePreview } from "./preview";
import { Rotations } from "./rotation-place";
import { Settings } from "./settings";
import { Sources } from "./sources";
import { Syncs } from "./syncs-place";
import { WhereAsked } from "./where";
import { many, toFixSaid } from "./words";
import "./secrets.css";

function Page({ card, project, can }: PageProps) {
  const of = useProject(card.ref, can);
  const { asked, go } = usePageAddress();
  /** Addresses name a preview's environment as they do any other. Then the list is that one's, and Activity knows it. */
  const its = usePreview(of, card.ref, can, !asked.place || asked.place === "activity" ? asked.env : undefined);
  const preview = asked.place ? undefined : its;
  const now = preview?.of ?? of;
  const may = preview?.can ?? can;
  const find = useRef<HTMLInputElement>(null);
  const add = () => go({ add: "one", item: null, place: null });
  const inCode = async () => {
    try {
      const names = new Set((await of.search()).map((f) => f.path + f.key)).size;
      showNotice({ text: names ? `No code here mentions ${many(names, "secret")}. ${names === 1 ? "It's" : "They're"} among what can wait` : "Nothing here that the code doesn't mention" });
      if (names) toFix();
    } catch (e) {
      noticeFailed("Couldn't search the code", e);
    }
  };
  /** "2 secrets to fix" leads to those two, wherever it's read. */
  const toFix = () => {
    go({ place: null, item: null, add: null });
    requestAnimationFrame(() => document.querySelector(".sk-urgent")?.scrollIntoView({ block: "nearest" }));
  };
  const itsFolder = asked.item?.startsWith("/") && !asked.place ? asked.item.slice(0, asked.item.lastIndexOf("/")) || "/" : "/";
  const known = useFolders(of, [itsFolder]);
  const lost = !!asked.item && !asked.place && !!now.both.value && known && !now.secrets.some((s) => s.id === asked.item);
  /** A preview's goes when its pull request is merged, and the address of it stays in a mail. */
  const elsewhere = !preview && !asked.place && !!asked.env && !!of.overview.value && !of.envs.some((e) => e.slug === asked.env);
  return (
    <>
    <WhereAsked />
    <AskFirst of={of} project={card.ref} />
    <ResourcePage
      {...(of.health.error && !of.health.value && { state: "Couldn't check them", tone: "quiet" as const })}
      {...(of.health.value && of.bad.length > 0 && { state: toFixSaid(of.bad), tone: "bad" as const, onState: toFix })}
      notice={
        lost ? (
          <Lost clear={() => go({ item: null }, true)}>There's no such secret here.</Lost>
        ) : preview ? (
          <Lost clear={() => go({ env: null, item: null, add: null }, true)}>
            {of.previews.length > 1 ? <Pick plain label="Preview" value={asked.env!} options={of.previews.map((p) => [p.slug, p.slug] as const)} onChange={(env) => go({ env, item: null, add: null }, true)} /> : <code>{asked.env}</code>} is a preview. It reads {now.reads!.name}, and what's set here is only for it.
          </Lost>
        ) : elsewhere ? (
          <Lost clear={() => go({ env: null }, true)}>There's no such environment here.</Lost>
        ) : undefined
      }
      main={
        may.anywhere.change && (
          <Button data-main={asked.add ? undefined : ""} onClick={add}>
            <Plus />
            Add
          </Button>
        )
      }
      actions={[
        { id: "find", name: "Find a secret", icon: Search, letter: "/", shown: false, run: () => (go({ place: null }), requestAnimationFrame(() => find.current?.focus())) },
        ...(may.anywhere.change ? [{ id: "add", name: "Add a secret", icon: Plus, letter: "n", also: "new create paste env", shown: false, run: add }] : []),
        ...(of.previews.length ? [{ id: "previews", name: "What a preview has of its own", icon: GitPullRequest, also: "pull request branch environment ephemeral", run: () => go({ place: null, item: null, add: null, env: of.previews[0].slug }) }] : []),
        { id: "code", name: "Find ones no code mentions", icon: FileSearch, also: "unused check the code repository", run: () => void inCode() },
      ]}
      places={{
        overview: (
          <Heard of={now.both} what="these secrets" waiting={<Outline />}>
            {() => <Overview key={now.reads && asked.env} of={now} whole={its?.beside ?? of} project={project} can={may} find={find} />}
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
                <Log of={its?.beside ?? of} project={project} can={can} />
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
