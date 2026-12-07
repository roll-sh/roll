/**
 * A language's colour: the same one wherever a language is named (a repo's dot, the bar of what
 * it's written in, a profile's pins). Each is a hue and a chroma at one lightness that the theme
 * sets (`--lang-l` in globals.css: light on the dark page, darker on white), so no language is
 * louder than another. The hues follow what people know a language by, moved off orange where its
 * own colour is one (Rust, Swift, HTML and Java sit in the reds). A language not listed here gets a
 * hue from its name, the same every time.
 */

const HUES: Record<string, [hue: number, chroma: number]> = {
  Assembly: [100, 0.06],
  Astro: [330, 0.17],
  Batchfile: [128, 0.14],
  C: [255, 0.04],
  "C#": [146, 0.17],
  "C++": [352, 0.16],
  CMake: [18, 0.15],
  CSS: [305, 0.16],
  Clojure: [24, 0.15],
  Dart: [196, 0.12],
  Dockerfile: [232, 0.09],
  Elixir: [312, 0.11],
  Elm: [215, 0.1],
  Erlang: [336, 0.16],
  "F#": [300, 0.15],
  GLSL: [190, 0.1],
  Go: [212, 0.13],
  HCL: [298, 0.14],
  HTML: [27, 0.19],
  Haskell: [290, 0.1],
  JSON: [255, 0.02],
  Java: [14, 0.13],
  JavaScript: [100, 0.15],
  Julia: [316, 0.12],
  "Jupyter Notebook": [348, 0.12],
  Kotlin: [300, 0.18],
  Lua: [266, 0.16],
  MDX: [255, 0.05],
  Makefile: [140, 0.12],
  Markdown: [255, 0.02],
  Nix: [272, 0.12],
  OCaml: [92, 0.13],
  "Objective-C": [250, 0.16],
  PHP: [282, 0.09],
  PLpgSQL: [222, 0.08],
  Perl: [226, 0.12],
  PowerShell: [248, 0.08],
  Python: [238, 0.11],
  R: [244, 0.16],
  Ruby: [8, 0.19],
  Rust: [22, 0.12],
  SCSS: [350, 0.13],
  SQL: [222, 0.08],
  Scala: [16, 0.17],
  Shell: [134, 0.17],
  Solidity: [255, 0.03],
  Svelte: [20, 0.2],
  Swift: [18, 0.19],
  TOML: [20, 0.06],
  TeX: [150, 0.1],
  TypeScript: [258, 0.15],
  "Vim Script": [150, 0.13],
  Vue: [160, 0.13],
  YAML: [2, 0.12],
  Zig: [96, 0.14],
};

/** The hues a name can land on: the wheel without its orange. */
const WHEEL = [2, 16, 96, 128, 146, 164, 184, 204, 222, 240, 258, 276, 294, 312, 330, 348];

function hash(name: string): number {
  let h = 0x811c9dc5;
  for (let i = 0; i < name.length; i++) h = Math.imul(h ^ name.charCodeAt(i), 0x01000193);
  return h >>> 0;
}

/** A CSS colour for a language's name. */
export function languageColor(name: string): string {
  const [hue, chroma] = HUES[name] ?? [WHEEL[hash(name.toLowerCase()) % WHEEL.length], 0.12];
  return `oklch(var(--lang-l) ${chroma} ${hue})`;
}
