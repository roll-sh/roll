import { useState } from "react";
import { esJson } from "@/lib/search-api";
import { useSearch } from "./data";
import { useOnce } from "./once";

type Template = {
  name: string;
  index_template: {
    index_patterns: string[];
    priority?: number;
    composed_of?: string[];
    data_stream?: unknown;
    template?: { lifecycle?: { data_retention?: string }; settings?: { index?: { lifecycle?: { name?: string } } }; mappings?: unknown; aliases?: Record<string, unknown> };
    _meta?: { managed?: boolean };
  };
};

/** What it gives the indexes it's for. */
function gives({ index_template: t }: Template) {
  const { lifecycle, settings, mappings, aliases } = t.template ?? {};
  const policy = settings?.index?.lifecycle?.name;
  return [
    t.data_stream && "a data stream",
    mappings && "fields",
    settings && "settings",
    lifecycle?.data_retention && `kept ${lifecycle.data_retention}`,
    policy && `policy ${policy}`,
    ...Object.keys(aliases ?? {}).map((a) => `also called ${a}`),
    ...(t.composed_of ?? []),
  ]
    .filter(Boolean)
    .join(", ");
}

/** What new indexes get by their name. Read when somebody opens it: the server writes that down. */
export function Templates() {
  const { cluster: c } = useSearch();
  const [all, , coming] = useOnce(c.id, async () =>
    (await esJson<{ index_templates: Template[] }>(c.id, "GET", "/_index_template")).index_templates.sort((a, b) => (b.index_template.priority ?? 0) - (a.index_template.priority ?? 0) || a.name.localeCompare(b.name)),
  );
  const [others, show] = useState(false);
  if (!all) return coming;
  const own = all.filter((t) => !t.index_template._meta?.managed);
  const drawn = others ? all : own;
  return (
    <div className="ns-others se-templates">
      {drawn.map((t) => (
        <div key={t.name}>
          <span>{t.name}</span>
          <code title={gives(t)}>{gives(t)}</code>
          <small title="The names it's for">{t.index_template.index_patterns.join(", ")}</small>
        </div>
      ))}
      {!drawn.length && <p>None of your own.</p>}
      {all.length > own.length && (
        <button className="ns-follow" onClick={() => show(!others)}>
          {others ? "Only your own" : `Also the engine's own ${all.length - own.length}`}
        </button>
      )}
    </div>
  );
}
