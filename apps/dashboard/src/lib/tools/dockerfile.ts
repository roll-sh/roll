/**
 * Dockerfiles as roll apps writes them (crates/apps-build), without what only roll's builder needs, and with
 * the versions that were current on 1 January 2027. PHP is the one that differs: roll runs PHP's built-in
 * server behind its own proxy, and php.net says not to put that one on a public network.
 */
export type Stack = "node" | "next" | "static" | "python" | "go" | "rust" | "ruby" | "php";
export type Manager = "npm" | "pnpm" | "yarn" | "pip" | "uv";

export interface StackInfo {
  name: string;
  versions: readonly string[];
  managers: readonly Manager[];
  /** What starts it, or what the field stands for here. */
  start: string;
  asks: string;
  /** The switch this stack has. */
  toggle?: string;
}
export const STACKS: Record<Stack, StackInfo> = {
  node: { name: "Node", versions: ["24", "26"], managers: ["npm", "pnpm", "yarn"], start: "node dist/server.js", asks: "Start command", toggle: "Has a build script" },
  next: { name: "Next.js", versions: ["24", "26"], managers: ["npm", "pnpm", "yarn"], start: "", asks: "" },
  static: { name: "Static site", versions: ["24", "26"], managers: ["npm", "pnpm", "yarn"], start: "dist", asks: "Folder the build writes", toggle: "Single page app" },
  python: { name: "Python", versions: ["3.14", "3.15", "3.13"], managers: ["pip", "uv"], start: "uvicorn main:app --host 0.0.0.0 --port $PORT", asks: "Start command" },
  go: { name: "Go", versions: ["1.27", "1.26"], managers: [], start: ".", asks: "Package to build" },
  rust: { name: "Rust", versions: ["1"], managers: [], start: "app", asks: "Name of the binary" },
  ruby: { name: "Ruby", versions: ["4.0", "4.1", "3.4"], managers: [], start: "bin/rails server -b 0.0.0.0 -p $PORT", asks: "Start command", toggle: "Rails assets" },
  php: { name: "PHP", versions: ["8.5", "8.4"], managers: [], start: "public", asks: "Public folder" },
};

export interface Options {
  stack: Stack;
  version: string;
  manager: Manager;
  start: string;
  port: number;
  toggle: boolean;
}
export const defaults = (stack: Stack): Options => ({ stack, version: STACKS[stack].versions[0]!, manager: STACKS[stack].managers[0] ?? "npm", start: STACKS[stack].start, port: 8080, toggle: true });

/** Lines that belong together, which image they're for, and why they're there. */
export interface Block {
  stage: "build" | "run";
  text: string;
  why: string;
}

const clean = (s: string) => s.replace(/[\r\n]+/g, " ").trim();
/** A folder or a name as it goes in an instruction: nothing that would start another one. */
const word = (s: string, or: string) => (/^[\w./@-]+$/.test(s.trim()) && !s.includes("..") ? s.trim().replace(/^\.?\/+/, "").replace(/\/+$/, "") || or : or);

function cmd(start: string): string {
  const s = clean(start);
  // A shell only where there's something for it to fill in, and then exec, so the app itself gets the stop signal.
  return /[$"'&|;<>*`\\]/.test(s) ? `CMD ${JSON.stringify(["sh", "-c", /[&|;]/.test(s) ? s : `exec ${s}`])}` : `CMD ${JSON.stringify(s.split(/\s+/)).replace(/,/g, ", ")}`;
}

const LOCK: Record<string, { lock: string; cache: string; install: string; build: string; prune: string }> = {
  npm: { lock: "package-lock.json", cache: "/root/.npm", install: "npm ci", build: "npm run build", prune: "npm prune --omit=dev" },
  pnpm: { lock: "pnpm-lock.yaml", cache: "/root/.local/share/pnpm/store", install: "pnpm install --frozen-lockfile", build: "pnpm run build", prune: "pnpm prune --prod" },
  yarn: { lock: "yarn.lock", cache: "/usr/local/share/.cache", install: "yarn install --frozen-lockfile", build: "yarn run build", prune: "yarn install --frozen-lockfile --production --ignore-scripts --prefer-offline" },
};

const USER = "useradd --create-home --uid 10001 app";
const WHY = {
  port: "The port it listens on. EXPOSE is a note for people, so you still publish the port when you run it.",
  root: "From here on nothing runs as root. Somebody who breaks into the app can’t change the image’s own files.",
  cmd: "A list, so the app is the first process and gets the stop signal. It can finish its requests before it goes.",
  cmdShell: "The shell is there to fill in $PORT. exec then replaces it, so the app gets the stop signal itself.",
  lock: "Only the files that list the packages. While they stay the same, Docker reuses the install below.",
  source: "The rest of your code comes after the install, so changing it doesn’t install everything again.",
  fresh: "A second, clean image. What was only needed to build stays behind in the first.",
};

/** The Node part up to a finished build, which three stacks share. */
function nodeBuild(o: Options, build: string): Block[] {
  const m = LOCK[o.manager] ?? LOCK.npm!;
  const corepack = o.manager !== "npm";
  return [
    {
      stage: "build",
      text: [`FROM node:${o.version}-slim AS base`, ...(corepack ? ["ENV COREPACK_HOME=/opt/corepack COREPACK_ENABLE_DOWNLOAD_PROMPT=0", "RUN npm install -g corepack@latest && corepack enable"] : []), "WORKDIR /app"].join("\n"),
      why: corepack ? `slim is Debian without the extras. corepack gets the ${o.manager} your package.json names.` : "slim is Debian without the extras. Alpine is smaller, and packages with native code often break on it.",
    },
    { stage: "build", text: `FROM base AS build\nCOPY package.json ${m.lock} ./`, why: WHY.lock },
    { stage: "build", text: `RUN --mount=type=cache,target=${m.cache} ${m.install}`, why: `Installs exactly what the lock file says, or fails.${o.manager === "yarn" ? " This is Yarn 1’s flag. Yarn 4 calls it --immutable." : ""} The cache stays on the builder and never ends up in the image.` },
    { stage: "build", text: `COPY . .${build}`, why: WHY.source },
  ];
}

const port = (o: Options): Block => ({ stage: "run", text: `ENV PORT=${o.port}\nEXPOSE ${o.port}`, why: WHY.port });
const start = (command: string): Block => ({ stage: "run", text: cmd(command), why: /\$/.test(command) ? WHY.cmdShell : WHY.cmd });

export function dockerfile(o: Options): Block[] {
  const v = STACKS[o.stack].versions.includes(o.version) ? o.version : STACKS[o.stack].versions[0]!;
  const opts = { ...o, version: v, port: Number.isInteger(o.port) && o.port > 0 && o.port < 65_536 ? o.port : 8080 };
  const begin = clean(o.start) || STACKS[o.stack].start;
  const m = LOCK[o.manager] ?? LOCK.npm!;
  switch (o.stack) {
    case "node":
      return [
        ...nodeBuild(opts, o.toggle ? `\nRUN ${m.build}` : ""),
        { stage: "build", text: `RUN --mount=type=cache,target=${m.cache} ${m.prune}`, why: "Takes out the packages that only building and testing needed." },
        { stage: "run", text: "FROM base\nENV NODE_ENV=production\nCOPY --from=build --chown=node:node /app /app", why: WHY.fresh },
        port(opts),
        { stage: "run", text: "USER node", why: `The image comes with this user. ${WHY.root}` },
        start(begin),
      ];
    case "next":
      return [
        ...nodeBuild(opts, `\nRUN --mount=type=cache,target=/app/.next/cache ${m.build}`),
        { stage: "run", text: "FROM base\nENV NODE_ENV=production\nCOPY --from=build --chown=node:node /app/.next/standalone ./\nCOPY --from=build --chown=node:node /app/.next/static ./.next/static\nCOPY --from=build --chown=node:node /app/public ./public", why: "Needs output: \"standalone\" in next.config. Next then writes a server with only the packages it uses. It leaves out static and public, so they’re copied beside it." },
        { stage: "run", text: `ENV HOSTNAME=0.0.0.0 PORT=${opts.port}\nEXPOSE ${opts.port}`, why: "Without HOSTNAME, Next takes the container’s own name for it, and some platforms can’t reach it there." },
        { stage: "run", text: "USER node", why: `The image comes with this user. ${WHY.root}` },
        start("node server.js"),
      ];
    case "static": {
      const dir = word(o.start, "dist");
      return [
        ...nodeBuild(opts, `\nRUN ${m.build}`),
        {
          stage: "run",
          text: `FROM nginx/nginx-unprivileged:stable-alpine\nCOPY <<'EOF' /etc/nginx/conf.d/default.conf\nserver {\n  listen ${opts.port};\n  root /site;\n  gzip on;\n  gzip_types text/css application/javascript application/json image/svg+xml;\n  location / {\n    try_files $uri $uri/ $uri.html ${o.toggle ? "/index.html" : "=404"};\n  }\n}\nEOF`,
          why: o.toggle ? "nginx that never runs as root. An address it has no file for gets index.html, so the app’s own router can answer." : "nginx that never runs as root. An address it has no file for is a 404.",
        },
        { stage: "run", text: `COPY --from=build /app/${dir} /site\nEXPOSE ${opts.port}`, why: "Only the finished files. Node and its packages stay behind in the first image." },
      ];
    }
    case "python": {
      const uv = o.manager === "uv";
      return [
        { stage: "build", text: `FROM python:${v}-slim AS build\nENV PYTHONDONTWRITEBYTECODE=1${uv ? "\nCOPY --from=ghcr.io/astral-sh/uv:0.13.7 /uv /usr/local/bin/uv\nENV UV_PROJECT_ENVIRONMENT=/opt/venv UV_LINK_MODE=copy UV_COMPILE_BYTECODE=1 UV_PYTHON_DOWNLOADS=never" : "\nRUN python -m venv /opt/venv\nENV PATH=/opt/venv/bin:$PATH"}\nWORKDIR /app`, why: `Everything goes into /opt/venv, so the second image can take that one folder.${uv ? " uv is pinned to a version, so a build next year is the same build." : ""}` },
        { stage: "build", text: uv ? "COPY pyproject.toml uv.lock ./\nRUN --mount=type=cache,target=/root/.cache/uv uv sync --frozen --no-dev --no-install-project" : "COPY requirements.txt ./\nRUN --mount=type=cache,target=/root/.cache/pip pip install -r requirements.txt", why: `${WHY.lock} A package that has to be compiled needs build-essential here.` },
        { stage: "build", text: `COPY . .${uv ? "\nRUN --mount=type=cache,target=/root/.cache/uv uv sync --frozen --no-dev" : ""}`, why: WHY.source },
        { stage: "run", text: `FROM python:${v}-slim\nENV PYTHONUNBUFFERED=1 PATH=/opt/venv/bin:$PATH\nRUN ${USER}\nWORKDIR /app`, why: "The same Python, clean. PYTHONUNBUFFERED makes each log line appear at once, also right before a crash." },
        { stage: "run", text: "COPY --from=build /opt/venv /opt/venv\nCOPY --from=build --chown=app:app /app /app", why: "The packages and your code. The compilers and caches stay behind." },
        port(opts),
        { stage: "run", text: "USER app", why: WHY.root },
        start(begin),
      ];
    }
    case "go": {
      const pkg = /^[\w./-]+$/.test(begin) && !begin.includes("..") ? begin : ".";
      return [
        { stage: "build", text: `FROM golang:${v} AS build\nWORKDIR /src\nENV CGO_ENABLED=0`, why: "Without cgo the program needs no C library, so the image it runs in can be almost empty." },
        { stage: "build", text: "COPY go.mod go.sum ./\nRUN --mount=type=cache,target=/go/pkg/mod go mod download", why: WHY.lock },
        { stage: "build", text: `COPY . .\nRUN --mount=type=cache,target=/go/pkg/mod --mount=type=cache,target=/root/.cache/go-build \\\n  go build -trimpath -ldflags="-s -w" -o /out/server ${pkg}`, why: "-s -w leaves out the debugger’s tables, and -trimpath the folders of the machine that built it. The cache keeps compiled packages between builds." },
        { stage: "run", text: "FROM gcr.io/distroless/static-debian12:nonroot\nCOPY --from=build /out/server /app/server", why: "No shell and no package manager. It has certificates, time zones and your program." },
        port(opts),
        { stage: "run", text: "USER nonroot:nonroot", why: WHY.root },
        start("/app/server"),
      ];
    }
    case "rust": {
      const bin = word(begin, "app");
      return [
        { stage: "build", text: "FROM rust:1-slim-bookworm AS build\nWORKDIR /src\nENV CARGO_TARGET_DIR=/target\nCOPY . .", why: "Both images are Debian bookworm, so the program finds the same C library where it runs." },
        { stage: "build", text: `RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/target \\\n  cargo build --release --locked --bin ${bin} && mkdir -p /out && cp /target/release/${bin} /out/${bin}`, why: "The cache keeps compiled crates between builds. It isn’t part of the image, so the program is copied out of it in the same step." },
        { stage: "run", text: "FROM debian:bookworm-slim\nRUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \\\n  && rm -rf /var/lib/apt/lists/*\nRUN useradd --system --uid 10001 --no-create-home app", why: "Without ca-certificates every https call fails. The package lists go in the same step, or they stay in the image." },
        { stage: "run", text: `COPY --from=build /out/${bin} /usr/local/bin/${bin}`, why: "One file. The compiler and the crates stay behind." },
        port(opts),
        { stage: "run", text: "USER app", why: WHY.root },
        start(bin),
      ];
    }
    case "ruby": {
      const env = "ENV BUNDLE_PATH=/usr/local/bundle BUNDLE_WITHOUT=development:test BUNDLE_DEPLOYMENT=1 RAILS_ENV=production RACK_ENV=production";
      return [
        { stage: "build", text: `FROM ruby:${v}-slim AS build\nRUN apt-get update && apt-get install -y --no-install-recommends \\\n  build-essential git pkg-config libyaml-dev libpq-dev && rm -rf /var/lib/apt/lists/*\nWORKDIR /app\n${env}`, why: "Gems with native code are compiled here. libpq-dev is for the pg gem: take it out if you don’t use Postgres." },
        { stage: "build", text: "COPY Gemfile Gemfile.lock .ruby-version* ./\nRUN bundle install && rm -rf ~/.bundle /usr/local/bundle/ruby/*/cache", why: `${WHY.lock} The * lets the build go on when there’s no .ruby-version.` },
        { stage: "build", text: `COPY . .${o.toggle ? "\nRUN SECRET_KEY_BASE_DUMMY=1 bin/rails assets:precompile" : ""}`, why: o.toggle ? "Assets are built once, here. The dummy key lets Rails start without your real one, which has no place in an image." : WHY.source },
        { stage: "run", text: `FROM ruby:${v}-slim\nRUN apt-get update && apt-get install -y --no-install-recommends libpq5 \\\n  && rm -rf /var/lib/apt/lists/*\nWORKDIR /app\n${env}\nRUN ${USER}`, why: "The same Ruby without the compilers. libpq5 is the part of Postgres’s client that the pg gem needs while it runs." },
        { stage: "run", text: "COPY --from=build /usr/local/bundle /usr/local/bundle\nCOPY --from=build --chown=app:app /app /app", why: "The gems and your code." },
        port(opts),
        { stage: "run", text: "USER app", why: WHY.root },
        start(begin),
      ];
    }
    case "php": {
      const dir = word(o.start, "public");
      return [
        { stage: "build", text: `FROM dunglas/frankenphp:1-php${v} AS base\nRUN install-php-extensions pdo_mysql pdo_pgsql zip\nWORKDIR /app`, why: "FrankenPHP is a web server with PHP inside, so one container is enough. Name the extensions your app needs here." },
        { stage: "build", text: "FROM base AS build\nENV COMPOSER_ALLOW_SUPERUSER=1\nCOPY --from=composer:2 /usr/bin/composer /usr/local/bin/composer\nCOPY composer.json composer.lock ./\nRUN composer install --no-dev --prefer-dist --no-scripts --no-autoloader", why: WHY.lock },
        { stage: "build", text: "COPY . .\nRUN composer dump-autoload --no-dev --optimize", why: "Your code, and then a list of its classes, so PHP doesn’t look for files on every request." },
        { stage: "run", text: `FROM base\nRUN ${USER} \\\n  && setcap -r /usr/local/bin/frankenphp \\\n  && chown -R app:app /config/caddy /data/caddy`, why: "FrankenPHP may open ports below 1024 by default. On a higher port it needs no such right, so this takes it away." },
        { stage: "run", text: "COPY --from=build --chown=app:app /app /app", why: "Your code and its packages. Composer stays behind." },
        { stage: "run", text: `ENV SERVER_NAME=:${opts.port}${dir === "public" ? "" : ` SERVER_ROOT=${dir}/`}\nEXPOSE ${opts.port}`, why: "A port and no domain name means plain http, for behind a proxy or a platform that does the https." },
        { stage: "run", text: "USER app", why: `${WHY.root} The image starts the server itself.` },
      ];
    }
  }
}

export const asText = (blocks: readonly Block[]) => `# syntax=docker/dockerfile:1\n${blocks.map((b, i) => (b.text.startsWith("FROM") && i ? `\n${b.text}` : b.text)).join("\n")}\n`;

const IGNORE: Record<Stack, readonly string[]> = {
  node: ["node_modules", "dist", "coverage", "npm-debug.log*"],
  next: ["node_modules", ".next", "out", "coverage", "npm-debug.log*"],
  static: ["node_modules", "dist", "build", "npm-debug.log*"],
  python: [".venv", "venv", "__pycache__", "*.pyc", ".pytest_cache"],
  go: ["bin", "*.test", "*.out"],
  rust: ["target"],
  ruby: [".bundle", "vendor/bundle", "log/*", "tmp/*", "node_modules", "config/master.key", "config/credentials/*.key"],
  php: ["vendor", "node_modules", "storage/logs/*", ".phpunit.cache"],
};
/** What must not be copied in: git's history, secrets, and what the build makes again. */
export const dockerignore = (stack: Stack) => `.git\n.env\n.env.*\n!.env.example\n${IGNORE[stack].join("\n")}\nDockerfile\n.dockerignore\n`;
