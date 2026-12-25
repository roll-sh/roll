import type { ProfileShard } from "@/lib/search-console";

const took = (ns: number) => {
  const ms = ns / 1e6;
  return `${ms >= 100 ? ms.toFixed(0) : ms >= 1 ? ms.toFixed(1) : ms.toFixed(3)} ms`;
};

/** A search that was asked with "profile": true, step by step: how long each took, and how much of its part that is. */
export function Profile({ of }: { of: readonly ProfileShard[] }) {
  return (
    <div className="se-profile">
      {of.map((shard) => (
        <section key={shard.shard}>
          <h3>{shard.shard}</h3>
          {shard.sections.map((s, i) => (
            <div key={i} role="table" aria-label={s.title}>
              <p role="row">
                <b role="columnheader">{s.title}</b>
                <span role="cell">{took(s.ns)}</span>
              </p>
              {s.rows.map((r, j) => (
                <p key={j} role="row" title={r.breakdown.map(([k, v]) => `${k} ${took(v)}`).join(" · ") || undefined}>
                  <span role="cell" style={{ paddingLeft: r.depth * 16 }}>
                    <b>{r.label}</b> {r.detail}
                  </span>
                  <i aria-hidden>
                    <i style={{ transform: `scaleX(${r.share})` }} />
                  </i>
                  <span role="cell">{took(r.ns)}</span>
                </p>
              ))}
            </div>
          ))}
        </section>
      ))}
    </div>
  );
}
