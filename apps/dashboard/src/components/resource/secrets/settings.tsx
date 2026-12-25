import type { PageProps } from "../page";
import { Setting, SettingsPage, type Section } from "../settings";
import { AppsThatCan, KeysThatCan, WhoCan } from "../who-can";
import type { Project } from "./data";
import { useDesk } from "./settings-desk";
import { Environments } from "./settings-env";
import { Backup, Encryption, HasToBeSet, OldValues } from "./settings-keep";
import { InCode, SentOn, Told, Untouched } from "./settings-told";

export function Settings({ of, project, can }: Omit<PageProps, "card"> & { of: Project }) {
  const desk = useDesk(of, { project, can });
  const closed = of.envs.filter((e) => e.protected);
  const sections: (Section | false)[] = [
    { id: "environments", title: "Environments", children: <Environments desk={desk} /> },
    {
      id: "seeing",
      title: "Who can see values",
      children: (
        <>
          {closed.map((e) => <WhoCan key={e.slug} name={`Open values in ${e.name}`} others="only the names there" environment={e.slug} />)}
          {!closed.length && <Setting name={`Everybody who can change things in ${project.name}`} hint="Protect an environment to leave its values to admins." />}
          <AppsThatCan name="Apps that get them" />
          {closed.map((e) => <KeysThatCan key={e.slug} name={`Keys that can open values in ${e.name}`} environment={e.slug} />)}
          {!closed.length && <KeysThatCan name="Keys that can open them" />}
        </>
      ),
    },
    { id: "required", title: "Has to be set everywhere", children: <HasToBeSet desk={desk} /> },
    { id: "told", title: "Tell somebody", children: <Told desk={desk} /> },
    {
      id: "record",
      title: "Activity",
      children: (
        <>
          {can.manage && <SentOn desk={desk} />}
          <Untouched desk={desk} />
        </>
      ),
    },
    { id: "code", title: "Found in code", children: <InCode desk={desk} /> },
    can.manage && { id: "old", title: "Old values", children: <OldValues desk={desk} /> },
    can.manage && { id: "encryption", title: "Encryption", children: <Encryption desk={desk} /> },
    can.manage && { id: "backup", title: "Backup", children: <Backup desk={desk} /> },
  ];
  return <SettingsPage sections={sections.filter((s) => !!s)} kept={desk.kept} />;
}
