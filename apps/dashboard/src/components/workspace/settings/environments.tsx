import { appLogo } from "@/lib/app-logo";
import { appsApi, type Service } from "@/lib/apps-api";
import { PRODUCTION } from "@/lib/apps-services";
import type { Environment as Kept } from "@/lib/secrets-api";
import { Face } from "../../resource/face";
import { envName } from "../../resource/service/words";
import { AddButton, Line, Lines, Setting } from "../../resource/settings";
import { openEnvironment, openPromote } from "../environment-open";
import { appsOf, environmentsOf, makes, promotes } from "../environments";
import type { May } from "../may";
import { OwnDomain } from "./own-domain";
import type { Of } from "./parts";
import { few, some } from "./words";

export type Environs = { services: readonly Service[]; /** What Secrets has, where they can be read. */ secrets?: readonly Kept[]; may: May };
/** Every environment of the project once: which apps are in it, and what Secrets keeps for it. Making one is a popup, as from anywhere else. */
export function Environments({ project, kept, services, secrets, may }: Environs & Pick<Of, "project" | "kept">) {
  const apps = appsOf(services);
  const adds = apps.some((a) => makes(a, may, ""));
  const goes = promotes(services, may).filter((w) => w.up);
  return (
    <>
      <Setting>
        <Lines>
          {environmentsOf(services, secrets).map(({ name, apps: inIt, waits, kept }) => {
            const to = goes.find((w) => w.from === name)?.to;
            const deploys = waits.length > 0 && waits.some((a) => may.deploys(`service:${a.id}`, name));
            return (
              <Line key={name}>
                <b>{kept?.name ?? envName(name)}</b>
                <span className="ps-in" title={inIt.length ? undefined : "An app gets it once it's made for the apps too"}>
                  {inIt.length ? (
                    <>
                      {inIt.slice(0, 5).map((a) => (
                        <Face key={a.id} kind="service" logo={appLogo(a)} size={16} />
                      ))}
                      <span>{inIt.length === apps.length && apps.length > 1 ? "All apps" : few(inIt.map((a) => a.name), 2)}</span>
                    </>
                  ) : (
                    "Only in Secrets"
                  )}
                </span>
                <span className="ls-gap" />
                {waits.length ? <span>{waits.length === inIt.length ? "Nothing runs yet" : `${few(waits.map((a) => a.name), 1)} not deployed`}</span> : kept && <span>{kept.secrets ? some(kept.secrets, "value") : "No values"} in Secrets</span>}
                {to && (
                  <button type="button" className="ls-button" aria-label={`Promote ${envName(name)} to ${envName(to)}`} onClick={() => openPromote({ from: name, to })}>
                    {to === PRODUCTION ? "Promote" : `Promote to ${envName(to)}`}
                  </button>
                )}
                {deploys && (
                  <button type="button" className="ls-button" onClick={() => openEnvironment({ made: name })}>
                    Deploy
                  </button>
                )}
              </Line>
            );
          })}
        </Lines>
        {adds && <AddButton onClick={() => openEnvironment()}>New environment</AddButton>}
      </Setting>
      <OwnDomain
        kept={kept}
        path={`/v1/apps/projects/${encodeURIComponent(project.id)}/preview-domain`}
        api={{ read: () => appsApi.previewDomain(project.id), set: (h) => appsApi.setPreviewDomain(project.id, h), verify: () => appsApi.verifyPreviewDomain(project.id), remove: () => appsApi.removePreviewDomain(project.id) }}
        may={may.arranges}
        takes={may.on("project", "delete")}
        name="A domain for previews"
        // The server has no certificate for `*.` yet (docs/apps/http-api.md, `preview-domain`).
        hint="Previews answer under a domain of yours, so its cookies and sign-ins work in them. It has no https yet: browsers say it isn't secure."
        example="*.preview.example.com"
        wild
        works="Previews answer there. It has no https yet: browsers say it isn't secure."
        loses="Previews don't answer there any more."
      />
    </>
  );
}
