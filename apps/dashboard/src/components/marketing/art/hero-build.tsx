import { Database, GitPullRequest, HardDrive, Rocket, Zap, type LucideIcon } from "lucide-react";
import { Art, Beacon, Glyph, T, Tile, flow } from "./kit";

/** The pictures on the build-and-run products' own pages (see hero-data.tsx for the rules). */
const W = 560;
const H = 400;

const STACK: { icon: LucideIcon; dx: number }[] = [
  { icon: Rocket, dx: 34 },
  { icon: Database, dx: 82 },
  { icon: Zap, dx: 130 },
  { icon: HardDrive, dx: 178 },
];
const COPIES = [
  { name: "pr-1240", host: "web-pr1240-shop.preview.roll.site", y: 30, awake: true },
  { name: "pr-1241", host: "web-pr1241-shop.preview.roll.site", y: 206, awake: false },
];

/** Previews: the project on main, and a copy of all of it for each pull request, asleep until someone opens it. */
export function PreviewsHero() {
  return (
    <Art w={W} h={H}>
      <g transform="translate(0 12)">
        <T x={16} y={86} tone="fg" size={10.5}>
          main
        </T>
        <T x={206} y={86} tone="faint" anchor="end" size={8.5}>
          project shop
        </T>
        <rect x={16} y={96} width={190} height={170} rx={12} className="stroke-subtle" />
        <path d="M111,152 C111,176 63,170 63,194 M111,152 V194 M111,152 C111,176 159,170 159,194" className="stroke-line-2" />
        <Tile cx={111} cy={134} s={36} icon={Rocket} line="stroke-subtle" ink="text-fg" />
        <Tile cx={63} cy={212} s={36} icon={Database} line="stroke-subtle" ink="text-fg" />
        <Tile cx={111} cy={212} s={36} icon={Zap} line="stroke-subtle" ink="text-fg" />
        <Tile cx={159} cy={212} s={36} icon={HardDrive} line="stroke-subtle" ink="text-fg" />

        <Glyph icon={GitPullRequest} cx={268} cy={181} size={15} className="text-muted" />
        {COPIES.map((c, i) => (
          <g key={c.name}>
            <path d={`M282,${i === 0 ? 172 : 190} C304,${i === 0 ? 150 : 212} 300,${c.y + 75} 330,${c.y + 75}`} className="stroke-subtle" strokeDasharray="3 4" {...flow(1.5 + i * 0.4, 7)} />
            <rect x={330} y={c.y} width={214} height={150} rx={12} strokeDasharray={c.awake ? undefined : "4 4"} className={c.awake ? "stroke-subtle" : "stroke-line-2"} />
            <T x={346} y={c.y + 26} tone={c.awake ? "fg" : "muted"} size={10.5}>
              {c.name}
            </T>
            <T x={528} y={c.y + 26} tone={c.awake ? "accent" : "faint"} anchor="end" size={8.5}>
              {c.awake ? "awake" : "asleep"}
            </T>
            {STACK.map((n) => (
              <Tile key={n.dx} cx={330 + n.dx + 2} cy={c.y + 74} s={32} icon={n.icon} line={c.awake ? "stroke-subtle" : "stroke-line-2"} ink={c.awake ? "text-fg" : "text-subtle"} dashed={!c.awake} />
            ))}
            <T x={346} y={c.y + 126} tone="faint" size={8}>
              {c.host}
            </T>
          </g>
        ))}
        <path d="M206,181 H254" className="stroke-subtle" />
        <Beacon cx={492} cy={53} r={2.4} />
        <T x={16} y={292} tone="faint" size={8.5}>
          every service, and a branch
        </T>
        <T x={16} y={306} tone="faint" size={8.5}>
          of everything it stores
        </T>
      </g>
    </Art>
  );
}
