import { Search } from "lucide-react";
import { Art, Chip, Dither, Glyph, T, flow, pulse } from "./kit";

/**
 * The pictures on the data products' own pages: each card's drawing (art/data.tsx) with room to
 * say the rest. 560×400, the same kit and the same rules: token inks, halftone for shade, one
 * accent, labels a person would type or read.
 */
const W = 560;
const H = 400;

const PARTITIONS = [8, 3, 10, 5, 9, 6];
const FILLED = new Set(["0-1", "0-3", "0-6", "1-0", "2-0", "2-2", "2-5", "2-8", "3-1", "3-4", "4-2", "4-4", "4-7", "5-0", "5-3"]);
const WAYS_IN = [
  { name: "cqlsh", x: 100, w: 64 },
  { name: "CQL driver", x: 222, w: 92 },
  { name: "DynamoDB SDK", x: 372, w: 108 },
];

/** NoSQL: three ways into one wide-column table, and a branch that's one manifest over the same SSTables. */
export function NosqlHero() {
  return (
    <Art w={W} h={H}>
      {WAYS_IN.map((c, i) => (
        <g key={c.name}>
          <Chip x={c.x} y={10} w={c.w}>
            {c.name}
          </Chip>
          <path d={`M${c.x + c.w / 2},32 V58`} className="stroke-subtle" strokeDasharray="3 4" {...flow(1.4 + i * 0.3, 7)} />
        </g>
      ))}
      <T x={16} y={56} tone="faint" size={8.5}>
        partition
      </T>
      {PARTITIONS.map((n, r) => {
        const y = 64 + r * 30;
        const on = r === 2;
        return (
          <g key={r}>
            <rect x={16} y={y} width={72} height={22} rx={6} className={on ? "stroke-fg" : "stroke-subtle"} />
            <T x={28} y={y + 15} tone={on ? "fg" : "subtle"}>
              user:{r + 1}
            </T>
            {Array.from({ length: n }, (_, c) => {
              const x = 100 + c * 45;
              const accent = on && c === 6;
              return (
                <g key={c}>
                  {FILLED.has(`${r}-${c}`) && <Dither x={x + 3} y={y + 3} width={33} height={16} level={on ? 50 : 25} />}
                  {accent && <rect x={x} y={y} width={39} height={22} rx={6} className="fill-accent/20" {...pulse(2.4)} />}
                  <rect x={x} y={y} width={39} height={22} rx={6} className={accent ? "stroke-accent" : on ? "stroke-subtle" : "stroke-line-2"} />
                </g>
              );
            })}
          </g>
        );
      })}

      <path d="M16,262 H544" className="stroke-line" />
      <Chip x={16} y={286} w={72} tone="fg" line="stroke-subtle">
        main
      </Chip>
      <Chip x={16} y={338} w={72} tone="fg" line="stroke-subtle">
        pr-482
      </Chip>
      <path d="M88,297 C140,297 132,326 184,326" className="stroke-subtle" />
      <path d="M88,349 C140,349 132,326 184,326" className="stroke-accent" strokeDasharray="3 4" {...flow(1.2, 7, { reverse: true })} />
      {Array.from({ length: 9 }, (_, i) => (
        <g key={i}>
          <rect x={190 + i * 40} y={312} width={32} height={28} rx={6} className="stroke-line-2" />
          <Dither x={194 + i * 40} y={316} width={24} height={20} level={i < 3 ? 75 : i < 6 ? 50 : 25} />
        </g>
      ))}
      <T x={190} y={302} tone="faint" size={8.5}>
        SSTables on object storage
      </T>
      <T x={100} y={376} tone="accent" size={8.5}>
        a branch is one manifest write
      </T>
    </Art>
  );
}

/** Each result: the widths of its title's words (with the ones that matched), its second line, its score. */
const RESULTS = [
  { words: [36, 60, 42, 26], hit: [0, 1, 2], line: 230, score: 100 },
  { words: [48, 60, 30], hit: [1], line: 190, score: 70 },
  { words: [36, 28, 42, 40], hit: [0, 2], line: 210, score: 44 },
  { words: [56, 42], hit: [1], line: 150, score: 22 },
];
/** The semantic side: documents as points, [x, y], the first three the nearest to the query. */
const POINTS = [
  [398, 108],
  [420, 124],
  [388, 132],
  [470, 96],
  [492, 136],
  [352, 100],
  [506, 104],
  [448, 142],
  [346, 138],
];

/** Search: one query, matched by its words and by its meaning, the two lists fused into one ranking. */
export function SearchHero() {
  return (
    <Art w={W} h={H}>
      <rect x={120} y={10} width={320} height={30} rx={15} className="stroke-subtle" />
      <Glyph icon={Search} cx={139} cy={25} size={13} />
      <T x={154} y={29} tone="fg" size={10.5}>
        trail running shoes
      </T>
      <rect x={277} y={18} width={1.4} height={14} className="fill-fg" {...pulse(1.1)} />
      <path d="M220,40 C220,58 140,56 140,76" className="stroke-subtle" strokeDasharray="3 4" {...flow(1.5, 7)} />
      <path d="M340,40 C340,58 420,56 420,76" className="stroke-subtle" strokeDasharray="3 4" {...flow(1.8, 7)} />

      <rect x={40} y={78} width={200} height={76} rx={10} className="stroke-line-2" />
      <T x={40} y={70} tone="faint" size={8.5}>
        by its words
      </T>
      {[
        [30, 44, 34, 22],
        [40, 44, 26],
        [30, 22, 34],
      ].map((row, r) => {
        let x = 54;
        return row.map((w, k) => {
          const at = x;
          x += w + 6;
          const hit = (r === 0 && k < 3) || (r === 1 && k === 1) || (r === 2 && k !== 1);
          return <rect key={`${r}${k}`} x={at} y={94 + r * 20} width={w} height={6} rx={3} className={hit ? "fill-fg/80" : "fill-line-2"} />;
        });
      })}

      <rect x={320} y={78} width={200} height={76} rx={10} className="stroke-line-2" />
      <T x={520} y={70} tone="faint" anchor="end" size={8.5}>
        by its meaning · E5
      </T>
      {POINTS.slice(0, 3).map(([x, y]) => (
        <path key={`${x}`} d={`M412,114 L${x},${y}`} className="stroke-subtle" />
      ))}
      {POINTS.map(([x, y], i) => (
        <circle key={`${x}${y}`} cx={x} cy={y} r={i < 3 ? 3 : 2.4} className={i < 3 ? "fill-fg" : "fill-subtle"} />
      ))}
      <circle cx={412} cy={114} r={5} className="fill-panel stroke-fg" />
      <circle cx={412} cy={114} r={22} className="stroke-line-2" strokeDasharray="2 3" />

      <path d="M140,154 C140,176 256,168 256,180" className="stroke-subtle" />
      <path d="M420,154 C420,176 304,168 304,180" className="stroke-subtle" />
      <Chip x={252} y={170} w={56} tone="fg" line="stroke-fg" fill="fill-panel">
        rrf
      </Chip>
      <path d="M280,192 V208" className="stroke-subtle" strokeDasharray="2 3" {...flow(1.4, 5)} />

      {RESULTS.map((r, i) => {
        const y = 220 + i * 42;
        let x = 64;
        return (
          <g key={i}>
            {i > 0 && <path d={`M40,${y - 10} H520`} className="stroke-line" />}
            <T x={42} y={y + 12} tone="faint">
              {i + 1}
            </T>
            {r.words.map((w, k) => {
              const at = x;
              x += w + 7;
              return <rect key={k} x={at} y={y + 2} width={w} height={6} rx={3} className={r.hit.includes(k) ? "fill-fg/80" : "fill-line-2"} />;
            })}
            <rect x={64} y={y + 16} width={r.line} height={4} rx={2} className="fill-line-2" />
            <rect x={420} y={y + 8} width={100} height={5} rx={2.5} className="fill-line-2" />
            <rect x={420} y={y + 8} width={r.score} height={5} rx={2.5} className={i === 0 ? "fill-accent" : "fill-subtle"} />
          </g>
        );
      })}
    </Art>
  );
}
