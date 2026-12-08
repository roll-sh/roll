import type { Service } from "@/lib/apps-api";
import type { ResourceKind } from "@/lib/workspace-api";
import { KIND_BLURB, KIND_LABEL, resourceKey, type ResourceView } from "@/lib/workspace-resources";
import { walkArrows } from "../menu-keys";
import { Group, Option } from "./add-list";
import { KindTile } from "./kind";

/**
 * A card's "+": what goes with it, made or joined from where it is. A service takes a database (one
 * of the project's that it doesn't use yet, or a new one, made and linked together); a database
 * or a bucket takes a service (one of the project's, or a new one that starts with it linked); a
 * repository takes the service that deploys it. Nobody has to know that a link is made on a
 * service's Variables tab.
 */
export function ConnectList({
  view,
  linkable,
  makeable,
  services,
  onLink,
  onNew,
  onNewService,
}: {
  view: ResourceView;
  /** For a service: the project's resources it could use and doesn't yet. */
  linkable: ResourceView[];
  /** For a service: the kinds that can be made new, and linked. */
  makeable: ResourceKind[];
  /** For a database: the project's services that don't use it yet. */
  services: Service[];
  onLink: (service: string, to: ResourceView) => void;
  onNew: (kind: ResourceKind) => void;
  /** A new service that starts with this card's resource (linked, or as its source). */
  onNewService: () => void;
}) {
  const service = view.kind === "service";
  const repo = view.kind === "repo";
  return (
    <div className="max-h-[360px] overflow-y-auto p-1 [scrollbar-width:none]" onKeyDown={walkArrows}>
      {service ? (
        <>
          {linkable.length > 0 && <Group>Connect {view.name} to</Group>}
          {linkable.map((v) => (
            <Option key={resourceKey(v)} icon={<KindTile kind={v.kind} />} title={v.name} sub={`${KIND_LABEL[v.kind]} · ${v.stateLabel}`} onClick={() => onLink(view.ref, v)} />
          ))}
          {makeable.length > 0 && <Group>{linkable.length ? "Or a new one, for it" : `New, for ${view.name}`}</Group>}
          {makeable.map((k) => (
            <Option key={k} icon={<KindTile kind={k} />} title={`New ${KIND_LABEL[k]}`} sub={KIND_BLURB[k]} right="$0 idle" onClick={() => onNew(k)} />
          ))}
          <p className="px-2 pt-1.5 pb-1 text-[11px] leading-relaxed text-subtle">Its connection variables (DATABASE_URL…) reach {view.name} with its next deploy.</p>
        </>
      ) : repo ? (
        <>
          <Group>Deploy {view.name}</Group>
          <Option icon={<KindTile kind="service" />} title="New service from it" sub="Builds and deploys each push" right="$0 idle" onClick={onNewService} />
        </>
      ) : (
        <>
          {services.length > 0 && <Group>Use {view.name} from</Group>}
          {services.map((s) => (
            <Option key={s.id} icon={<KindTile kind="service" />} title={s.name} sub="Service · linked with its next deploy" onClick={() => onLink(s.id, view)} />
          ))}
          <Group>{services.length ? "Or something new" : `Use ${view.name}`}</Group>
          <Option icon={<KindTile kind="service" />} title="New service" sub={`Starts with ${view.name} linked`} right="$0 idle" onClick={onNewService} />
        </>
      )}
    </div>
  );
}
