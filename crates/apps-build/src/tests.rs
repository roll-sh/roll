use std::collections::BTreeMap;

use crate::*;

pub(crate) fn tree(files: &[(&str, &str)]) -> MapTree {
    MapTree(
        files
            .iter()
            .map(|(p, c)| (p.to_string(), c.to_string()))
            .collect::<BTreeMap<_, _>>(),
    )
}

fn detect(files: &[(&str, &str)]) -> Plan {
    plan(&tree(files), &Overrides::default()).unwrap()
}

#[track_caller]
fn has(plan: &Plan, lines: &[&str]) {
    for line in lines {
        assert!(
            plan.dockerfile.contains(line),
            "no {line:?} in\n{}",
            plan.dockerfile
        );
    }
    assert!(!plan.dockerfile.contains("# syntax="), "BuildKit's own frontend: {}", plan.dockerfile);
}

fn s(v: &str) -> Option<String> {
    Some(v.to_string())
}

#[test]
fn next_on_pnpm() {
    let p = detect(&[
        (
            "package.json",
            r#"{"packageManager": "pnpm@9.12.0", "engines": {"node": ">=20"},
                "scripts": {"build": "next build", "dev": "next dev"},
                "dependencies": {"next": "15.0.0", "react": "19.0.0"}}"#,
        ),
        ("pnpm-lock.yaml", "lockfileVersion: '9.0'\n"),
        ("app/page.tsx", "export default function Page() {}"),
    ]);
    assert_eq!(p.provider, Provider::Node);
    assert_eq!(p.framework, s("next"));
    assert_eq!(p.language_version, s("22"));
    assert_eq!(p.install, s("pnpm install --frozen-lockfile"));
    assert_eq!(p.build, s("pnpm run build"));
    assert_eq!(p.start, s("node_modules/.bin/next start -p $PORT"));
    assert_eq!(p.port, 8080);
    has(&p, &["pnpm install --frozen-lockfile", "pnpm run build", r#"CMD ["sh", "-c", "exec node_modules/.bin/next start -p $PORT"]"#]);
    assert!(
        p.notes
            .iter()
            .any(|n| n == "packageManager is pnpm@9.12.0: pnpm"),
        "{:?}",
        p.notes
    );
    assert!(
        p.notes.iter().any(|n| n == "next in dependencies: Next.js"),
        "{:?}",
        p.notes
    );
    // output: 'standalone' ships only the traced server.
    let p = detect(&[
        ("package.json", r#"{"scripts": {"build": "next build", "start": "next start"}, "dependencies": {"next": "15.0.0", "react": "19.0.0"}}"#),
        ("package-lock.json", "{}"),
        ("next.config.mjs", "const config = {\n  output: 'standalone',\n};\nexport default config;\n"),
        ("app/page.tsx", ""),
    ]);
    assert_eq!(p.start, s("node server.js"));
    has(&p, &["COPY --from=build --chown=node:node /app/.next/standalone /app", r#"CMD ["sh", "-c", "exec node server.js"]"#]);
}

/// Static site generators each publish their own directory, and a set output directory (or the
/// platform file's) is the site whatever was detected.
#[test]
fn site_generators_publish_their_own_directory() {
    let site = |deps: &str, build: &str, extra: &[(&str, &str)]| {
        let pkg = format!(r#"{{"scripts": {{"build": "{build}", "start": "dev-server"}}, "dependencies": {{{deps}}}}}"#);
        let mut files = vec![("package.json", pkg.as_str())];
        files.extend_from_slice(extra);
        let p = detect(&files);
        assert_eq!(p.provider, Provider::Static, "{deps}: {:?}", p.notes);
        p
    };
    has(&site(r#""@docusaurus/core": "3.9.0""#, "docusaurus build", &[]), &["COPY --from=build /app/build /site"]);
    has(&site(r#""@11ty/eleventy": "3.1.0""#, "eleventy", &[]), &["COPY --from=build /app/_site /site"]);
    has(&site(r#""vitepress": "1.6.0""#, "vitepress build docs", &[]), &["COPY --from=build /app/docs/.vitepress/dist /site"]);
    let angular = r#"{"projects": {"shop": {"architect": {"build": {"options": {"outputPath": "dist/shop"}}}}}}"#;
    has(&site(r#""@angular/core": "20.0.0", "@angular/build": "20.0.0""#, "ng build", &[("angular.json", angular)]), &["COPY --from=build /app/dist/shop/browser /site"]);
    // MkDocs: its requirements installed (or mkdocs alone), `mkdocs build`, the site served.
    let docs = detect(&[("mkdocs.yml", "site_name: Docs\n"), ("requirements.txt", "mkdocs-material==9.6\n")]);
    assert_eq!((docs.provider, docs.framework.as_deref(), docs.build.as_deref()), (Provider::Static, Some("mkdocs"), Some("mkdocs build")), "{:?}", docs.notes);
    has(&docs, &["pip install -r requirements.txt && pip install mkdocs", "mkdocs build", "COPY --from=build /app/site /site"]);
    let bare = detect(&[("mkdocs.yml", "site_name: Docs\n"), ("docs/index.md", "# Hi\n")]);
    // An app keeping its docs' mkdocs.yml is the app.
    assert_ne!(detect(&[("mkdocs.yml", "site_name: Docs\n"), ("requirements.txt", "starlette\nmkdocs\n"), ("main.py", "")]).provider, Provider::Static);
    has(&bare, &["pip install mkdocs", "COPY --from=build /app/site /site"]);
    // Hugo and Zola: their binary pinned per architecture and checked, the site built into public.
    let hugo = detect(&[("hugo.toml", "baseURL = 'https://x/'\n"), ("content/_index.md", "# Hi\n"), ("package.json", "{}")]);
    assert_eq!((hugo.provider, hugo.framework.as_deref(), hugo.build.as_deref()), (Provider::Static, Some("hugo"), Some("hugo --minify")), "{:?}", hugo.notes);
    has(&hugo, &["ARG TARGETARCH", "sha256sum -c -", "hugo_extended_0.169.0_linux-$a.tar.gz", "COPY --from=build /app/public /site"]);
    let zola = detect(&[("config.toml", "base_url = \"https://x\"\n"), ("templates/index.html", "<p>hi</p>"), ("content/_index.md", "+++\n+++\n")]);
    // A server app's config.toml isn't a site's: Go's with baseURL, Flask's with base_url and templates.
    assert_ne!(detect(&[("go.mod", "module x\n"), ("main.go", "package main"), ("config.toml", "baseURL = 'https://api'\n")]).provider, Provider::Static);
    assert_ne!(detect(&[("requirements.txt", "flask\n"), ("app.py", ""), ("config.toml", "base_url = 'x'\n"), ("templates/a.html", ""), ("content/a.md", "")]).framework.as_deref(), Some("zola"));
    assert_eq!((zola.framework.as_deref(), zola.build.as_deref()), (Some("zola"), Some("zola build")));
    has(&zola, &["x86_64-unknown-linux-gnu", "COPY --from=build /app/public /site"]);
    // Jekyll: bundled, a production `jekyll build`, its _site served.
    let blog = detect(&[("Gemfile", "source 'https://rubygems.org'\ngem 'jekyll', '~> 4.4'\n"), ("_config.yml", "title: Blog\n")]);
    assert_eq!((blog.provider, blog.framework.as_deref()), (Provider::Static, Some("jekyll")), "{:?}", blog.notes);
    has(&blog, &["JEKYLL_ENV=production bundle exec jekyll build", "COPY --from=build /app/_site /site"]);
    // A server app with build.output, or with netlify.toml's publish: its files are the site.
    let express = r#"{"scripts": {"build": "node gen.js"}, "dependencies": {"express": "5.0.0"}}"#;
    let set = plan(&tree(&[("package.json", express)]), &Overrides { output: s("./out/"), ..Overrides::default() }).unwrap();
    assert_eq!(set.provider, Provider::Static);
    has(&set, &["COPY --from=build /app/out /site"]);
    let generated = r#"{"scripts": {"build": "node gen.js"}}"#;
    let netlify = detect(&[("package.json", generated), ("netlify.toml", "[build]\npublish = \"public/\"\n")]);
    has(&netlify, &["COPY --from=build /app/public /site"]);
    assert!(netlify.notes.iter().any(|n| n.contains("netlify.toml's publish")), "{:?}", netlify.notes);
    // A server framework's netlify.toml (Next.js publishes .next) isn't a site.
    let next = r#"{"scripts": {"build": "next build"}, "dependencies": {"next": "16.0.0"}}"#;
    assert_ne!(detect(&[("package.json", next), ("netlify.toml", "[build]\npublish = \".next\"\n")]).provider, Provider::Static);
}

#[test]
fn vite_on_yarn_is_a_static_site() {
    let p = detect(&[
        (
            "package.json",
            r#"{"scripts": {"dev": "vite", "build": "vite build"}, "devDependencies": {"vite": "6.0.0"}}"#,
        ),
        ("yarn.lock", "# yarn lockfile v1\n"),
        (".nvmrc", "v20.11.0\n"),
        ("index.html", "<div id=app></div>"),
    ]);
    assert_eq!(p.provider, Provider::Static);
    assert_eq!(p.framework, s("vite"));
    assert_eq!(p.language_version, s("20"));
    assert_eq!(p.install, s("yarn install --frozen-lockfile"));
    assert_eq!(p.build, s("yarn run build"));
    assert_eq!(p.start, s("httpd -f -v -p $PORT -h /site"));
    has(
        &p,
        &[
            "FROM node:20-slim AS base",
            "--mount=type=cache,target=/usr/local/share/.cache/yarn yarn install --frozen-lockfile",
            "FROM busybox:1.37\nCOPY --from=build /app/dist /site",
            "USER 65534:65534",
        ],
    );
    assert!(!p.spa, "no router: unknown paths are 404s");
    let spa = detect(&[("package.json", r#"{"scripts":{"build":"vite build"},"devDependencies":{"vite":"5.0.0"},"dependencies":{"react":"18.0.0","react-router-dom":"6.0.0"}}"#)]);
    assert!(spa.spa && spa.notes.iter().any(|n| n.contains("react-router-dom")), "{:?}", spa.notes);
}

#[test]
fn express_on_npm_with_a_start_script() {
    let p = detect(&[
        (
            "package.json",
            r#"{"main": "server.js", "scripts": {"start": "node server.js"}, "dependencies": {"express": "^5"}}"#,
        ),
        ("package-lock.json", "{}"),
        ("server.js", "require('express')().listen(process.env.PORT)"),
    ]);
    assert_eq!(
        (p.provider, p.framework.as_deref()),
        (Provider::Node, Some("express"))
    );
    assert_eq!(p.install, s("npm ci"));
    assert_eq!(p.build, None);
    // A plain `node …` start script runs without npm in front of it.
    assert_eq!(p.start, s("node server.js"));
    has(
        &p,
        &[
            "COPY package.json package-lock.json ./",
            "--mount=type=cache,target=/root/.npm npm ci",
            "NODE_ENV=production",
        ],
    );
    assert!(!p.dockerfile.contains("corepack"));
    // The runtime image leaves devDependencies out...
    assert!(p.dockerfile.contains("npm prune --omit=dev"), "{}", p.dockerfile);
    // ...unless the app starts with one.
    let ts = detect(&[
        ("package.json", r#"{"scripts": {"start": "ts-node server.ts"}, "dependencies": {"express": "^5"}, "devDependencies": {"ts-node": "^10", "typescript": "^5"}}"#),
        ("package-lock.json", "{}"),
        ("server.ts", ""),
    ]);
    assert!(!ts.dockerfile.contains("prune"), "{}", ts.dockerfile);
    assert!(ts.notes.iter().any(|n| n.contains("ts-node, a devDependency")), "{:?}", ts.notes);

    // A prestart hook, or a script that needs a shell, keeps npm running it.
    for pkg in [
        r#"{"scripts": {"prestart": "node migrate.js", "start": "node server.js"}, "dependencies": {"express": "^5"}}"#,
        r#"{"scripts": {"start": "node server.js && echo done"}, "dependencies": {"express": "^5"}}"#,
    ] {
        let p = detect(&[("package.json", pkg), ("package-lock.json", "{}"), ("server.js", "")]);
        assert_eq!(p.start, s("npm run start"), "{pkg}");
    }
}

#[test]
fn django_on_uv() {
    let p = detect(&[
        (
            "pyproject.toml",
            "[project]\nname = \"site\"\nrequires-python = \">=3.10\"\ndependencies = [\"Django>=5.1\", \"psycopg[binary]\"]\n",
        ),
        ("uv.lock", "version = 1\n"),
        (".python-version", "3.11\n"),
        (
            "manage.py",
            "os.environ.setdefault('DJANGO_SETTINGS_MODULE', 'mysite.settings')\n",
        ),
        ("mysite/settings.py", ""),
        ("mysite/wsgi.py", "application = get_wsgi_application()"),
    ]);
    assert_eq!(
        (p.provider, p.framework.as_deref()),
        (Provider::Python, Some("django"))
    );
    assert_eq!(p.language_version, s("3.11"));
    assert_eq!(
        p.install,
        s("uv sync --frozen --no-dev && uv pip install gunicorn")
    );
    assert_eq!(p.start, s("gunicorn mysite.wsgi --bind 0.0.0.0:$PORT"));
    has(
        &p,
        &[
            "FROM python:3.11-slim AS build",
            "COPY pyproject.toml uv.lock .python-version ./",
            "--mount=type=cache,target=/root/.cache/uv uv sync --frozen --no-dev --no-install-project",
            "COPY . .\nRUN --mount=type=cache,target=/root/.cache/uv uv sync --frozen --no-dev && uv pip install gunicorn",
            "COPY --from=build /opt/venv /opt/venv",
            "USER app",
        ],
    );
    // FastAPI on pip: uvicorn serves the app it finds, module:variable.
    let p = detect(&[
        ("requirements.txt", "fastapi==0.115.0\n"),
        ("app/__init__.py", ""),
        ("app/main.py", "from fastapi import FastAPI\n\napi: FastAPI = FastAPI(title='x')\n"),
    ]);
    assert_eq!(p.start, s("uvicorn app.main:api --host 0.0.0.0 --port $PORT"));
}

#[test]
fn go_builds_the_one_cmd_on_distroless() {
    let files = [
        ("go.mod", "module example.com/svc\n\ngo 1.23.1\n"),
        ("go.sum", ""),
        ("cmd/api/main.go", "package main\nfunc main() {}\n"),
        ("internal/db/db.go", "package db\n"),
    ];
    let p = detect(&files);
    assert_eq!(p.provider, Provider::Go);
    assert_eq!(p.language_version, s("1.23"));
    assert_eq!(
        p.build,
        s("go build -trimpath -ldflags=\"-s -w\" -o /out/server ./cmd/api")
    );
    assert_eq!(p.start, s("/app/server"));
    has(
        &p,
        &[
            "FROM golang:1.23 AS build",
            "ENV CGO_ENABLED=0",
            "COPY go.mod go.sum ./\nRUN --mount=type=cache,target=/go/pkg/mod go mod download",
            "FROM gcr.io/distroless/static-debian12:nonroot",
            r#"CMD ["/app/server"]"#,
        ],
    );

    let mut two = files.to_vec();
    two.push(("cmd/worker/main.go", "package main\n"));
    let err = plan(&tree(&two), &Overrides::default()).unwrap_err();
    assert!(
        matches!(err, Error::Ambiguous(_)) && err.to_string().contains("api, worker"),
        "{err}"
    );
    let o = Overrides {
        build: s("go build -o /out/server ./cmd/worker"),
        ..Default::default()
    };
    let p = plan(&tree(&two), &o).unwrap();
    assert_eq!(p.start, s("/app/server"));
    has(
        &p,
        &[
            "go build -o /out/server ./cmd/worker",
            "FROM gcr.io/distroless/static-debian12:nonroot",
        ],
    );
}

#[test]
fn rust_workspace_with_one_binary() {
    let files = [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"3\"\n",
        ),
        (
            "Cargo.lock",
            "[[package]]\nname = \"openssl-sys\"\nversion = \"0.9.0\"\n",
        ),
        (
            "crates/api/Cargo.toml",
            "[package]\nname = \"api\"\nedition = \"2024\"\n",
        ),
        ("crates/api/src/main.rs", "fn main() {}"),
        ("crates/core/Cargo.toml", "[package]\nname = \"core\"\n"),
        ("crates/core/src/lib.rs", ""),
    ];
    let p = detect(&files);
    assert_eq!(p.provider, Provider::Rust);
    assert_eq!(
        p.build,
        s("cargo build --release --locked -p api --bin api")
    );
    assert_eq!(p.start, s("api"));
    has(
        &p,
        &[
            "FROM rust:1-slim-bookworm AS build",
            "pkg-config libssl-dev",
            "--mount=type=cache,target=/usr/local/cargo/registry",
            "--mount=type=cache,target=/target cargo build --release --locked -p api --bin api && mkdir -p /out && cp /target/release/api /out/",
            "FROM debian:bookworm-slim",
            "ca-certificates libssl3",
            "COPY --from=build /out/api /usr/local/bin/api",
            r#"CMD ["sh", "-c", "exec api"]"#,
        ],
    );

    let mut two = files.to_vec();
    two.push(("crates/core/src/bin/migrate.rs", "fn main() {}"));
    let err = plan(&tree(&two), &Overrides::default()).unwrap_err();
    assert!(
        matches!(err, Error::Ambiguous(_)) && err.to_string().contains("api, migrate"),
        "{err}"
    );
}

#[test]
fn rails_with_postgres_and_assets() {
    let p = detect(&[
        (
            "Gemfile",
            "source \"https://rubygems.org\"\nruby file: \".ruby-version\"\ngem \"rails\", \"~> 8.0\"\ngem \"pg\"\n",
        ),
        (
            "Gemfile.lock",
            "GEM\n  specs:\n    pg (1.5.9)\n    propshaft (1.1.0)\n    rails (8.0.1)\n",
        ),
        (".ruby-version", "ruby-3.2.2\n"),
        ("bin/rails", "#!/usr/bin/env ruby"),
        ("config/application.rb", ""),
        ("config.ru", "run Rails.application"),
    ]);
    assert_eq!(
        (p.provider, p.framework.as_deref()),
        (Provider::Ruby, Some("rails"))
    );
    assert_eq!(p.language_version, s("3.2"));
    assert_eq!(p.install, s("bundle install"));
    assert_eq!(
        p.build,
        s("SECRET_KEY_BASE_DUMMY=1 bin/rails assets:precompile")
    );
    assert_eq!(p.start, s("bin/rails server -b 0.0.0.0 -p $PORT"));
    has(
        &p,
        &[
            "FROM ruby:3.2-slim AS build",
            "libpq-dev",
            "COPY Gemfile Gemfile.lock .ruby-version ./",
            "BUNDLE_DEPLOYMENT=1",
            "RUN SECRET_KEY_BASE_DUMMY=1 bin/rails assets:precompile",
            "libpq5",
            "COPY --from=build /usr/local/bundle /usr/local/bundle",
        ],
    );
}

#[test]
fn laravel_with_vite_assets() {
    let p = detect(&[
        (
            "composer.json",
            r#"{"require": {"php": "^8.2", "laravel/framework": "^11.0", "ext-gd": "*", "ext-mbstring": "*"}}"#,
        ),
        ("composer.lock", "{}"),
        ("artisan", "#!/usr/bin/env php"),
        ("public/index.php", "<?php"),
        (
            "package.json",
            r#"{"scripts": {"build": "vite build"}, "devDependencies": {"vite": "6"}}"#,
        ),
        ("package-lock.json", "{}"),
    ]);
    assert_eq!(
        (p.provider, p.framework.as_deref()),
        (Provider::Php, Some("laravel"))
    );
    assert_eq!(p.language_version, s("8.3"));
    assert_eq!(
        p.install,
        s("composer install --no-dev --optimize-autoloader --no-interaction")
    );
    assert_eq!(p.start, s("php -S 0.0.0.0:$PORT -t public"));
    has(
        &p,
        &[
            "FROM node:22-slim AS assets-base",
            "FROM assets-base AS assets",
            "npm run build && rm -rf node_modules",
            "FROM php:8.3-cli AS base",
            "RUN install-php-extensions gd pdo_mysql pdo_pgsql",
            "COPY composer.json composer.lock ./",
            "COPY --from=assets /app ./\nRUN --mount=type=cache,target=/tmp/composer composer dump-autoload --optimize --no-dev",
            "USER www-data",
        ],
    );
}

#[test]
fn spring_boot_on_maven() {
    let p = detect(&[
        (
            "pom.xml",
            "<project><parent><artifactId>spring-boot-starter-parent</artifactId></parent>\
             <properties><java.version>17</java.version></properties></project>",
        ),
        ("mvnw", "#!/bin/sh"),
        ("src/main/java/App.java", "class App {}"),
    ]);
    assert_eq!(
        (p.provider, p.framework.as_deref()),
        (Provider::Java, Some("spring"))
    );
    assert_eq!(p.language_version, s("17"));
    assert_eq!(p.build, s("./mvnw -B -DskipTests package"));
    assert_eq!(
        p.start,
        s("java $JAVA_OPTS -Dserver.port=$PORT -jar /app/app.jar")
    );
    has(
        &p,
        &[
            "FROM eclipse-temurin:17-jdk AS build",
            "RUN chmod +x mvnw",
            "--mount=type=cache,target=/root/.m2 ./mvnw -B -DskipTests package && mkdir -p /out",
            "FROM eclipse-temurin:17-jre",
            "COPY --from=build /out/app.jar /app/app.jar",
        ],
    );
}

#[test]
fn plain_index_html_and_nothing() {
    let p = detect(&[("index.html", "<h1>hi</h1>"), ("style.css", "")]);
    assert_eq!(p.provider, Provider::Static);
    assert_eq!(p.start, s("httpd -f -v -p $PORT -h /site"));
    has(
        &p,
        &[
            "FROM busybox:1.37\nCOPY . /site\n",
            r#"CMD ["sh", "-c", "exec httpd -f -v -p $PORT -h /site"]"#,
        ],
    );

    let err = plan(&tree(&[("README.md", "hi")]), &Overrides::default()).unwrap_err();
    assert!(matches!(err, Error::NothingDetected(_)));
    assert!(
        err.to_string().contains("package.json") && err.to_string().contains("go.mod"),
        "{err}"
    );
    let err = plan(&tree(&[("stack.yaml", "resolver: lts-22.0")]), &Overrides::default()).unwrap_err();
    assert!(err.to_string().contains("found stack.yaml: Haskell"), "{err}");
}

#[test]
fn a_dockerfile_wins_and_can_be_chosen() {
    let files = [
        (
            "Dockerfile",
            "FROM node:22\nEXPOSE 9000\nEXPOSE 3000/tcp\nCMD node .\n",
        ),
        ("docker/web.Dockerfile", "FROM nginx\n"),
        ("package.json", "{}"),
    ];
    let p = detect(&files);
    assert_eq!(p.provider, Provider::Dockerfile);
    assert_eq!(p.port, 3000);
    assert_eq!(p.dockerfile, files[0].1);
    assert_eq!((p.install, p.build, p.start), (None, None, None));

    let pick = |path: &str| {
        let o = Overrides {
            builder: Builder::Dockerfile,
            dockerfile: s(path),
            ..Default::default()
        };
        plan(&tree(&files), &o)
    };
    let p = pick("./docker/web.Dockerfile").unwrap();
    assert_eq!((p.port, p.dockerfile.as_str()), (8080, "FROM nginx\n"));
    assert!(matches!(
        pick("docker/missing"),
        Err(Error::NoDockerfile(_))
    ));
    assert!(matches!(
        pick("../Dockerfile"),
        Err(Error::BadDockerfilePath(_))
    ));
    assert!(matches!(
        pick("/etc/passwd"),
        Err(Error::BadDockerfilePath(_))
    ));
    let o = Overrides {
        builder: Builder::Dockerfile,
        ..Default::default()
    };
    assert!(matches!(
        plan(&tree(&[("index.html", "")]), &o),
        Err(Error::NoDockerfile(_))
    ));

    let o: Overrides =
        serde_json::from_str(r#"{"builder": "dockerfile", "dockerfile": "docker/web.Dockerfile"}"#)
            .unwrap();
    assert_eq!(o.builder, Builder::Dockerfile);
    let df = "FROM node:22-slim AS base\nFROM base AS build\nRUN x\nFROM --platform=linux/amd64 python:3.12 AS py\nFROM scratch\nFROM gcr.io/distroless/static@sha256:abc\nFROM ${IMG}\nFROM base\n";
    assert_eq!(crate::base_images(df), ["node:22-slim", "python:3.12"], "its FROMs, not its stages");
}

#[test]
fn overrides_replace_the_detected_commands() {
    let files = [
        (
            "package.json",
            r#"{"scripts": {"start": "node server.js"}, "dependencies": {"express": "5"}}"#,
        ),
        ("package-lock.json", "{}"),
        ("server.js", ""),
    ];
    let o = Overrides {
        install: s("npm ci --omit=optional"),
        build: s("npm run compile\nnpm run bundle"),
        start: s("  node dist/server.js --port $PORT "),
        ..Default::default()
    };
    let p = plan(&tree(&files), &o).unwrap();
    assert_eq!(p.install, s("npm ci --omit=optional"));
    assert_eq!(p.build, s("npm run compile\nnpm run bundle"));
    assert_eq!(p.start, s("node dist/server.js --port $PORT"));
    has(
        &p,
        &[
            // A custom install may read anything, so the whole source is there first.
            "COPY . .\nRUN --mount=type=cache,target=/root/.npm npm ci --omit=optional",
            r#"RUN ["/bin/sh", "-c", "npm run compile\nnpm run bundle"]"#,
            r#"CMD ["sh", "-c", "exec node dist/server.js --port $PORT"]"#,
        ],
    );
    assert!(!p.dockerfile.contains("COPY package.json"));
    assert!(
        p.notes
            .iter()
            .any(|n| n == "start is set in the service: node dist/server.js --port $PORT")
    );

    // Blank overrides count as unset.
    let o = Overrides {
        start: s("  "),
        ..Default::default()
    };
    assert_eq!(plan(&tree(&files), &o).unwrap().start, s("node server.js"));
}

#[cfg(unix)]
#[test]
fn dir_tree_refuses_symlinks_and_escapes() {
    use std::os::unix::fs::symlink;

    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret"), "token").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("src");
    std::fs::create_dir_all(root.join("app")).unwrap();
    std::fs::write(root.join("app/main.py"), "print(1)").unwrap();
    std::fs::write(root.join("big"), vec![b'x'; 3 << 20]).unwrap();
    symlink(outside.path().join("secret"), root.join("requirements.txt")).unwrap();
    symlink(outside.path(), root.join("linked")).unwrap();
    std::fs::write(dir.path().join("sibling"), "no").unwrap();

    let t = DirTree::new(&root);
    assert_eq!(t.read("app/main.py").as_deref(), Some(&b"print(1)"[..]));
    assert_eq!(t.read("big").map(|b| b.len()), Some(1 << 20));
    assert_eq!(t.read("requirements.txt"), None);
    assert!(!t.exists("requirements.txt"));
    assert_eq!(t.read("linked/secret"), None);
    assert!(t.list("linked").is_empty());
    assert_eq!(t.read("../sibling"), None);
    assert_eq!(t.read("app/../../sibling"), None);
    assert_eq!(t.read(&dir.path().join("sibling").to_string_lossy()), None);
    assert_eq!(t.list(""), ["app/", "big"]);
    // The symlinked requirements.txt doesn't count, so this is just a file with no manifest.
    assert!(matches!(
        plan(&t, &Overrides::default()),
        Err(Error::NothingDetected(_))
    ));
}

#[test]
fn an_app_in_a_js_workspace_builds_from_the_repo_root() {
    let files = [
        ("package.json", r#"{"name":"acme","private":true,"packageManager":"pnpm@9.12.0"}"#),
        ("pnpm-workspace.yaml", "packages:\n  - apps/*\n  - packages/*\n"),
        ("pnpm-lock.yaml", "lockfileVersion: '9.0'\n"),
        ("apps/web/package.json", r#"{"name":"@acme/web","scripts":{"build":"next build","start":"next start"}}"#),
        ("packages/ui/package.json", r#"{"name":"@acme/ui"}"#),
    ];
    let app = crate::workspace_app(&tree(&files), "apps/web").unwrap();
    assert_eq!(app.build.as_deref(), Some("pnpm --filter @acme/web run build"));
    assert_eq!(app.start.as_deref(), Some("cd apps/web && exec npm run start"));
    // With those as the service's commands, the repo root plans as one Node build that installs
    // the workspace (the whole tree, frozen) and starts in the app's directory.
    let plan = plan(&tree(&files), &Overrides { build: app.build.clone(), start: app.start.clone(), ..Default::default() }).unwrap();
    assert!(plan.dockerfile.contains("pnpm install --frozen-lockfile") && plan.dockerfile.contains("cd apps/web && exec npm run start"), "{}", plan.dockerfile);
    // Not a workspace: nothing changes.
    assert_eq!(crate::workspace_app(&tree(&[("apps/web/package.json", r#"{"name":"web"}"#)]), "apps/web"), None);
    let npm = [("package.json", r#"{"workspaces":["apps/*"]}"#), ("package-lock.json", "{}"), ("apps/api/package.json", r#"{"name":"api","scripts":{"build":"tsc"}}"#)];
    assert_eq!(crate::workspace_app(&tree(&npm), "apps/api").unwrap().build.as_deref(), Some("npm run build --workspace apps/api"));
    // A package watches the packages it depends on: transitively, by name, and nothing it doesn't
    // use (another app, an unused package).
    let files = [
        ("package.json", r#"{"private":true,"workspaces":{"packages":["apps/*","packages/**"]}}"#),
        ("yarn.lock", ""),
        ("turbo.json", "{}"),
        ("apps/web/package.json", r#"{"name":"web","dependencies":{"@acme/ui":"workspace:*","react":"19.0.0"}}"#),
        ("apps/docs/package.json", r#"{"name":"docs","dependencies":{"@acme/ui":"*"}}"#),
        ("packages/ui/package.json", r#"{"name":"@acme/ui","devDependencies":{"@acme/tokens":"workspace:^"}}"#),
        ("packages/config/tokens/package.json", r#"{"name":"@acme/tokens"}"#),
        ("packages/unused/package.json", r#"{"name":"@acme/unused"}"#),
    ];
    assert_eq!(crate::workspace_deps(&tree(&files), "apps/web"), ["packages/config/tokens/**", "packages/ui/**", "package.json", "yarn.lock", "turbo.json"]);
    // A monorepo's folders that build on their own are offered as roots; a library package, docs
    // and dependencies aren't.
    let t = tree(&[
        ("package.json", r#"{"name":"mono","private":true,"workspaces":["apps/*","packages/*"]}"#),
        ("apps/web/package.json", r#"{"name":"web","scripts":{"build":"next build","start":"next start"},"dependencies":{"next":"15.0.0"}}"#),
        ("apps/api/go.mod", "module api\n\ngo 1.23\n"),
        ("apps/api/main.go", "package main\nfunc main() {}\n"),
        ("apps/worker/Dockerfile", "FROM busybox\nCMD [\"sleep\", \"1\"]\n"),
        ("packages/ui/package.json", r#"{"name":"ui","main":"index.js"}"#),
        ("docs/index.html", "<h1>docs</h1>"),
        ("node_modules/x/package.json", r#"{"name":"x","scripts":{"start":"node x"}}"#),
    ]);
    let roots: Vec<String> = candidates(&t).into_iter().map(|c| c.root).collect();
    assert_eq!(roots, ["apps/api", "apps/web", "apps/worker"]);
}

#[test]
fn the_datastores_an_app_uses_come_from_its_manifests() {
    use Datastore::{Postgres, Redis};
    let found = |files: &[(&str, &str)]| uses(&tree(files)).into_iter().map(|(d, _)| d).collect::<Vec<_>>();
    type Files<'a> = &'a [(&'a str, &'a str)];
    let cases: &[(Files, &[Datastore])] = &[
        (&[("package.json", r#"{"dependencies":{"pg":"8","ioredis":"5"},"devDependencies":{"redis":"4"}}"#)], &[Postgres, Redis]),
        (&[("package.json", r#"{"dependencies":{"express":"4"},"devDependencies":{"pg":"8"}}"#)], &[]),
        (&[("requirements.txt", "Django==5.1\npsycopg[binary]>=3 # db\n")], &[Postgres]),
        (&[("pyproject.toml", "[project]\ndependencies = [\"fastapi\", \"redis>=5\", \"asyncpg\"]\n")], &[Postgres, Redis]),
        (&[("pyproject.toml", "[tool.poetry.dependencies]\npython = \"^3.12\"\nPsycopg2_Binary = \"*\"\n")], &[Postgres]),
        (&[("Gemfile", "gem \"rails\"\ngem 'sidekiq', '~> 7'\n")], &[Redis]),
        (&[("go.mod", "module x\n\nrequire (\n\tgithub.com/jackc/pgx/v5 v5.7.1\n)\n")], &[Postgres]),
        (&[("Cargo.toml", "[dependencies]\nsqlx = { version = \"0.8\", features = [\"postgres\", \"runtime-tokio\"] }\n")], &[Postgres]),
        (&[("Cargo.toml", "[workspace]\n"), ("Cargo.lock", "[[package]]\nname = \"redis\"\nversion = \"0.27.0\"\n")], &[Redis]),
        (&[("composer.json", r#"{"require":{"laravel/framework":"^11","predis/predis":"^2"}}"#)], &[Redis]),
        (&[("pom.xml", "<dependency><groupId>org.postgresql</groupId><artifactId>postgresql</artifactId></dependency>")], &[Postgres]),
        (&[("Dockerfile", "FROM scratch\n"), ("go.mod", "module x\nrequire github.com/redis/go-redis/v9 v9.7.0\n")], &[Redis]),
    ];
    for (files, want) in cases {
        assert_eq!(&found(files), want, "{files:?}");
    }
    // The plan says so, with why, whatever builds it.
    let p = detect(&[("Dockerfile", "FROM scratch\n"), ("package.json", r#"{"dependencies":{"pg":"8"}}"#)]);
    assert_eq!(p.uses, vec![Postgres]);
    assert!(p.notes.iter().any(|n| n == "pg in package.json: it uses Postgres"), "{:?}", p.notes);
    // An example env file names the variables the app expects.
    let t = tree(&[(".env.example", "# Stripe\nSTRIPE_KEY=sk_test_xxx\nexport DATABASE_URL='two\nINNER=lines'\n\nNEXT_PUBLIC_SITE=https://x\nnot a line\n1BAD=x\nSTRIPE_KEY=again\n")]);
    assert_eq!(crate::expects::expected(&t), Some((".env.example", vec!["STRIPE_KEY".to_string(), "DATABASE_URL".into(), "NEXT_PUBLIC_SITE".into()])));
    assert_eq!(crate::expects::expected(&tree(&[("app.js", "")])), None);
}

#[test]
fn a_procfile_names_the_start_command_and_the_release_phase() {
    let files = [("package.json", r#"{"scripts":{"start":"node index.js"}}"#), ("Procfile", "# processes\nweb: node server.js --port $PORT\nworker: node jobs.js\nrelease: npx prisma migrate deploy\nbad line\n")];
    let web = plan(&tree(&files), &Overrides { process: Some("web".into()), ..Default::default() }).unwrap();
    assert_eq!(web.start.as_deref(), Some("node server.js --port $PORT"));
    assert!(web.dockerfile.contains("exec node server.js --port $PORT"), "{}", web.dockerfile);
    assert_eq!(web.release.as_deref(), Some("npx prisma migrate deploy"));
    assert!(web.notes.iter().any(|n| n == "start: the Procfile's web: node server.js --port $PORT") && !web.notes.iter().any(|n| n.starts_with("start is set")), "{:?}", web.notes);
    let worker = plan(&tree(&files), &Overrides { process: Some("worker".into()), ..Default::default() }).unwrap();
    assert_eq!((worker.start.as_deref(), worker.release), (Some("node jobs.js"), None), "a worker runs no release phase");
    // A static site stays one.
    let site = plan(&tree(&[("index.html", "<h1>hi</h1>"), ("Procfile", "web: npx serve .\nrelease: x\n")]), &Overrides { process: Some("web".into()), ..Default::default() }).unwrap();
    assert_eq!((site.provider, site.release), (Provider::Static, None));
    // The service's own start wins, and a tree's Dockerfile keeps its CMD.
    let set = plan(&tree(&files), &Overrides { process: Some("web".into()), start: Some("node other.js".into()), ..Default::default() }).unwrap();
    assert_eq!(set.start.as_deref(), Some("node other.js"));
    let docker = plan(&tree(&[("Dockerfile", "FROM node:22\nCMD [\"node\", \"x.js\"]\n"), ("Procfile", "web: node y.js\nrelease: migrate\n")]), &Overrides { process: Some("web".into()), ..Default::default() }).unwrap();
    assert_eq!((docker.start, docker.release), (None, None));
    // A framework's migrations and health route are suggested for a new service, never set; a
    // Procfile's own release wins.
    let rails = detect(&[("Gemfile", "source 'https://rubygems.org'\ngem 'rails', '~> 8.0'\n"), ("Gemfile.lock", ""), ("config.ru", "run Rails.application"), ("bin/rails", ""), ("db/migrate/001_init.rb", ""), ("config/routes.rb", "get \"up\" => \"rails/health#show\"")]);
    assert_eq!((rails.suggest.pre_deploy.as_deref(), rails.suggest.health_path.as_deref(), rails.release.as_deref()), (Some("bin/rails db:prepare"), Some("/up"), None));
    let prisma = detect(&[("package.json", r#"{"name":"api","scripts":{"start":"node index.js"},"dependencies":{"prisma":"6.0.0"}}"#), ("prisma/schema.prisma", ""), ("prisma/migrations/0001/migration.sql", "")]);
    assert_eq!(prisma.suggest.pre_deploy.as_deref(), Some("npx prisma migrate deploy"));
    let own = plan(&tree(&[("Gemfile", "gem 'rails'\n"), ("Gemfile.lock", ""), ("config.ru", ""), ("db/migrate/1.rb", ""), ("Procfile", "web: bin/rails server\nrelease: bin/rails db:migrate\n")]), &Overrides { process: Some("web".into()), ..Overrides::default() }).unwrap();
    assert_eq!((own.release.as_deref(), own.suggest.pre_deploy.as_deref()), (Some("bin/rails db:migrate"), None), "a Procfile's release is its own");
}

#[test]
fn a_plan_names_the_procfiles_processes_it_leaves_out() {
    let files = [("package.json", r#"{"scripts":{"start":"node index.js"}}"#), ("Procfile", "web: node server.js\nworker: node jobs.js\nclock: node clock.js\nrelease: node migrate.js\n")];
    let of = |process: &str, start: Option<&str>| {
        let p = plan(&tree(&files), &Overrides { process: Some(process.into()), start: start.map(str::to_string), ..Default::default() }).unwrap();
        p.notes.into_iter().filter(|n| n.contains("run by this service")).collect::<Vec<_>>()
    };
    // The web service runs `web` and the release phase: the other two are named, with what to do.
    let web = of("web", None);
    assert_eq!(web.len(), 1, "{web:?}");
    assert!(web[0].starts_with("the Procfile's clock, worker aren't run by this service") && web[0].contains("start command") && web[0].contains("roll apps import"), "{web:?}");
    // A worker is told of the release phase it doesn't run, too.
    let worker = of("worker", None);
    assert!(worker[0].starts_with("the Procfile's clock, web aren't run") && worker[1].starts_with("the Procfile's release isn't run"), "{worker:?}");
    // A service with its own start command reads no Procfile, and one process leaves nothing out.
    assert!(of("worker", Some("node clock.js")).is_empty());
    let alone = plan(&tree(&[files[0], ("Procfile", "web: node index.js\n")]), &Overrides { process: Some("web".into()), ..Default::default() }).unwrap();
    assert!(!alone.notes.iter().any(|n| n.contains("run by this service")), "{:?}", alone.notes);
}

#[test]
fn every_other_language_builds_and_runs() {
    // Deno: its start task or its entry module; a package.json beside it is still Deno.
    let p = detect(&[("deno.json", r#"{"tasks": {"start": "deno run -A main.ts", "build": "deno task bundle"}}"#), ("main.ts", "Deno.serve(() => new Response('hi'))"), ("deno.lock", "{}")]);
    assert_eq!((p.provider, p.start.as_deref(), p.build.as_deref()), (Provider::Deno, Some("deno task start"), Some("deno task build")));
    let p = detect(&[("deno.jsonc", "// a comment\n{\n  \"imports\": {}\n}"), ("server.ts", "")]);
    assert_eq!(p.start.as_deref(), Some("deno run --allow-net --allow-env --allow-read server.ts"));
    assert_eq!(detect(&[("deno.json", "{}"), ("main.ts", ""), ("package.json", "{}")]).provider, Provider::Deno);
    // .NET: its project published and run on $PORT; two projects at the root are the person's to pick.
    let csproj = r#"<Project Sdk="Microsoft.NET.Sdk.Web"><PropertyGroup><TargetFramework>net9.0</TargetFramework><AssemblyName>Shop.Api</AssemblyName></PropertyGroup></Project>"#;
    let p = detect(&[("Shop.Api.csproj", csproj), ("Program.cs", "")]);
    assert_eq!((p.provider, p.framework.as_deref(), p.language_version.as_deref()), (Provider::Dotnet, Some("aspnetcore"), Some("9.0")));
    assert_eq!(p.start.as_deref(), Some("dotnet /app/Shop.Api.dll --urls http://0.0.0.0:$PORT"));
    assert!(plan(&tree(&[("A.csproj", csproj), ("B.csproj", csproj)]), &Overrides::default()).is_err());
    // Elixir: a release, with Phoenix's assets first.
    let mix = "defmodule Shop.MixProject do\n  use Mix.Project\n  def project, do: [app: :shop, version: \"0.1.0\", deps: deps(), aliases: [\"assets.deploy\": [\"esbuild default --minify\", \"phx.digest\"]]]\n  defp deps, do: [{:phoenix, \"~> 1.7\"}]\nend\n";
    let p = detect(&[("mix.exs", mix), ("mix.lock", "%{}"), ("assets/app.js", "")]);
    assert_eq!((p.provider, p.framework.as_deref(), p.start.as_deref()), (Provider::Elixir, Some("phoenix"), Some("/app/bin/shop start")));
    assert_eq!(p.build.as_deref(), Some("mix assets.deploy && mix release"));
    let p = detect(&[("mix.exs", "defmodule Hi.MixProject do\n  def project, do: [app: :hi, deps: []]\nend\n")]);
    assert_eq!((p.framework.as_deref(), p.build.as_deref()), (None, Some("mix release")));
    // sbt with sbt-native-packager: `stage`, its script named by `name`.
    let p = detect(&[("build.sbt", "name := \"Shop API\"\nscalaVersion := \"3.6.2\"\n"), ("project/plugins.sbt", "addSbtPlugin(\"com.github.sbt\" % \"sbt-native-packager\" % \"1.10.4\")\n")]);
    assert_eq!((p.provider, p.build.as_deref(), p.start.as_deref()), (Provider::Scala, Some("sbt -batch stage"), Some("/app/bin/shop-api")));
    // Play: its port from $PORT, and the note on its secret.
    let p = detect(&[("build.sbt", "name := \"web\"\nlazy val root = (project in file(\".\")).enablePlugins(PlayScala)\n"), ("project/plugins.sbt", "addSbtPlugin(\"org.playframework\" % \"sbt-plugin\" % \"3.0.6\")\n")]);
    assert_eq!((p.framework.as_deref(), p.start.as_deref()), (Some("play"), Some("/app/bin/web -Dhttp.port=$PORT -Dplay.server.pidfile.path=/dev/null")));
    // sbt-assembly: one jar.
    let p = detect(&[("build.sbt", "name := \"x\"\n"), ("project/plugins.sbt", "addSbtPlugin(\"com.eed3si9n\" % \"sbt-assembly\" % \"2.3.0\")\n")]);
    assert_eq!((p.build.as_deref(), p.start.as_deref()), (Some("sbt -batch assembly"), Some("java $JAVA_OPTS -jar /app/app.jar")));
    // Neither: how to package it is the person's to say.
    assert!(plan(&tree(&[("build.sbt", "name := \"x\"\n")]), &Overrides::default()).is_err());
    // Leiningen: its uberjar.
    let p = detect(&[("project.clj", "(defproject shop \"0.1.0\" :main shop.core :profiles {:uberjar {:aot :all}})\n")]);
    assert_eq!((p.provider, p.build.as_deref()), (Provider::Clojure, Some("lein uberjar")));
    // tools.build: needs its build.clj and :build alias.
    let p = detect(&[("deps.edn", "{:deps {} :aliases {:build {:deps {io.github.clojure/tools.build {:mvn/version \"0.10.5\"}} :ns-default build}}}"), ("build.clj", "(ns build)")]);
    assert_eq!(p.build.as_deref(), Some("clojure -T:build uber"));
    assert!(plan(&tree(&[("deps.edn", "{:deps {}}")]), &Overrides::default()).is_err(), "no build.clj");
    // Gleam: an Erlang shipment; a JavaScript target isn't built here.
    let p = detect(&[("gleam.toml", "name = \"shop\"\nversion = \"1.0.0\"\n"), ("manifest.toml", "")]);
    assert_eq!((p.provider, p.build.as_deref(), p.start.as_deref()), (Provider::Gleam, Some("gleam export erlang-shipment"), Some("/app/entrypoint.sh run")));
    assert!(plan(&tree(&[("gleam.toml", "name = \"x\"\ntarget = \"javascript\"\n")]), &Overrides::default()).is_err());
    // Swift: the package's executable, Vapor's served on $PORT, on its tools version's image.
    let vapor = "// swift-tools-version:6.1\nimport PackageDescription\nlet package = Package(name: \"shop\", dependencies: [.package(url: \"https://github.com/vapor/vapor.git\", from: \"4.0.0\")], targets: [.executableTarget(name: \"App\", dependencies: [.product(name: \"Vapor\", package: \"vapor\")])])\n";
    let p = detect(&[("Package.swift", vapor), ("Package.resolved", "{}")]);
    assert_eq!((p.provider, p.framework.as_deref(), p.start.as_deref()), (Provider::Swift, Some("vapor"), Some("/app/App serve --env production --hostname 0.0.0.0 --port $PORT")));
    assert!(plan(&tree(&[("Package.swift", "// swift-tools-version:6.0\nlet package = Package(name: \"lib\", targets: [.target(name: \"Lib\")])\n")]), &Overrides::default()).is_err(), "a library has nothing to run");
    // Dart: bin/server.dart compiled to a native executable; a Flutter app isn't a server.
    let p = detect(&[("pubspec.yaml", "name: api\nenvironment:\n  sdk: ^3.5.0\n"), ("bin/server.dart", "void main() {}")]);
    assert_eq!((p.provider, p.build.as_deref(), p.start.as_deref()), (Provider::Dart, Some("dart compile exe bin/server.dart -o /out/server"), Some("/app/server")));
    assert!(plan(&tree(&[("pubspec.yaml", "name: app\nflutter:\n  uses-material-design: true\n"), ("bin/server.dart", "")]), &Overrides::default()).is_err());
    // A start.sh and nothing else: bash on Debian; with a package.json beside it, Node wins.
    let p = detect(&[("start.sh", "#!/bin/bash\nexec python3 -m http.server $PORT\n")]);
    assert_eq!((p.provider, p.start.as_deref()), (Provider::Shell, Some("bash /app/start.sh")));
    assert_eq!(detect(&[("start.sh", ""), ("package.json", "{\"scripts\":{\"start\":\"node a.js\"}}")]).provider, Provider::Node);
    assert_eq!(detect(&[("start.sh", ""), ("index.html", "<h1>hi</h1>")]).provider, Provider::Static, "a site with a dev script stays files");
    // sbt's normalizedName keeps `_`; Play's seed writes the name triple-quoted.
    let p = detect(&[("build.sbt", "name := \"\"\"my_app\"\"\"\n"), ("project/plugins.sbt", "addSbtPlugin(\"com.github.sbt\" % \"sbt-native-packager\" % \"1.10.4\")\n")]);
    assert_eq!(p.start.as_deref(), Some("/app/bin/my_app"));
    // Neither plugin, a start set: the compiled tree on the sbt image, the start run in it.
    let p = plan(&tree(&[("build.sbt", "name := \"x\"\n")]), &Overrides { start: Some("sbt run".into()), ..Overrides::default() }).unwrap();
    assert_eq!(p.build.as_deref(), Some("sbt -batch compile"));
}

#[test]
fn variables_reach_build_steps_as_secrets_and_files_at_their_paths() {
    let o = Overrides {
        build_env: vec!["NPMRC".into(), "TOKEN".into(), "ODD".into()],
        build_files: vec![("NPMRC".into(), "/root/.npmrc".into()), ("ODD".into(), "/etc/a,b".into())],
        ..Default::default()
    };
    let p = plan(&tree(&[("package.json", r#"{"scripts": {"start": "node index.js"}}"#), ("package-lock.json", "{}")]), &o).unwrap();
    has(&p, &["--mount=type=secret,id=NPMRC,target=/root/.npmrc ", "--mount=type=secret,id=TOKEN,env=TOKEN ", "--mount=type=secret,id=ODD,env=ODD "]);
    assert!(!p.dockerfile.contains("id=NPMRC,env="), "a file variable isn't in the environment: {}", p.dockerfile);
}

#[test]
fn a_static_sites_functions_are_a_service_of_their_own() {
    let files = [("index.html", "<h1>hi</h1>"), ("netlify/functions/hello.mjs", "export default () => new Response('hi')"), ("api/ping.js", "module.exports = (req, res) => res.send('pong')")];
    let site = plan(&tree(&files), &Overrides::default()).unwrap();
    assert_eq!(site.functions, ["netlify/functions", "api"], "{:?}", site.notes);
    let o = Overrides { builder: crate::Builder::Functions, ..Default::default() };
    let p = plan(&tree(&files), &o).unwrap();
    assert_eq!(p.provider, crate::Provider::Functions);
    has(&p, &["FROM node:22-slim", "COPY <<'ROLL_FUNCTIONS' /roll/functions.mjs", "--experimental-strip-types"]);
    assert!(plan(&tree(&[("index.html", "x")]), &o).is_err(), "no functions, nothing to build");
    // The servers it writes in heredocs never end them early.
    let edge = plan(&tree(&[("netlify/functions/hello.mjs", "export default () => new Response('hi')"), ("netlify/edge-functions/geo.ts", "export default () => new Response('hi');\nexport const config = { path: [\"/geo\"] };")]), &o).unwrap();
    for end in ["ROLL_FUNCTIONS", "ROLL_EDGE"] {
        assert_eq!(edge.dockerfile.lines().filter(|l| l.trim() == end).count(), 1, "{end}: {}", edge.dockerfile);
    }
    // A function from the dashboard: one root index answering every path; a site's own
    // functions service never is one (its index is the site's).
    let one = plan(&tree(&[("index.ts", "export default () => new Response('hi')"), ("package.json", "{}")]), &o).unwrap();
    has(&one, &["ENV ROLL_FUNCTION=/app/index.ts"]);
    assert!(!p.dockerfile.contains("ROLL_FUNCTION="), "{}", p.dockerfile);
    assert!(!plan(&tree(&[("index.js", "x"), ("api/ping.js", "x")]), &o).unwrap().dockerfile.contains("ROLL_FUNCTION="));
}

/// The dashboard's code starters (apps/dashboard/src/lib/starters) are each detected as the
/// framework they're written in, with a start command or a site to serve: a starter's first deploy
/// never needs a setting.
#[test]
fn every_code_starter_has_a_plan() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/dashboard/src/lib/starters");
    let want = [("next", "next"), ("astro", "astro"), ("hono", "hono"), ("fastapi", "fastapi"), ("go", "")];
    let mut n = 0;
    for f in std::fs::read_dir(&dir).unwrap() {
        let path = f.unwrap().path();
        let s: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let id = s["id"].as_str().unwrap();
        let files = s["files"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().replace("{{name}}", "my-app"))).collect();
        let p = plan(&MapTree(files), &Overrides::default()).unwrap_or_else(|e| panic!("{id}: {e}"));
        let framework = want.iter().find(|(w, _)| *w == id).unwrap_or_else(|| panic!("{id}: not in this test")).1;
        assert_eq!(p.framework.as_deref().unwrap_or(""), framework, "{id}: {:?}", p.notes);
        assert!(p.start.is_some(), "{id}: no start: {:?}", p.notes);
        n += 1;
    }
    assert_eq!(n, want.len());
}

/// `builder = "buildpacks"`: the pinned builder's lifecycle as a build step, its app on the run
/// image, the variables in the platform's env (never a layer); and a tree roll can't build
/// suggests it, a Procfile naming why.
#[test]
fn buildpacks_build_what_roll_cant_and_are_suggested() {
    let files = [("Procfile", "web: ./bin/serve\nrelease: ./bin/migrate\n"), ("bin/serve", "#!/bin/sh\n")];
    let err = plan(&tree(&files), &Overrides::default()).unwrap_err().to_string();
    assert!(err.contains("set builder = \"buildpacks\"") && err.contains("a Procfile, as buildpacks read"), "{err}");
    let o = Overrides { builder: Builder::Buildpacks, process: s("web"), build_env: vec!["NPM_TOKEN".into()], ..Default::default() };
    let p = plan(&tree(&files), &o).unwrap();
    assert_eq!((p.provider, p.start.as_deref(), p.release.as_deref()), (Provider::Buildpacks, None, Some("./bin/migrate")));
    has(&p, &[
        &format!("FROM {} AS build", buildpacks::BUILDER),
        "RUN --mount=type=bind,target=/roll-source --mount=type=secret,id=NPM_TOKEN,env=NPM_TOKEN [\"/bin/sh\"",
        r#"printf %s \"$NPM_TOKEN\" > \"$P/env/NPM_TOKEN\""#,
        "/cnb/lifecycle/detector -platform",
        &format!("FROM {}\n", buildpacks::RUN_IMAGE),
        "ENTRYPOINT [\"/cnb/roll/start\"]",
    ]);
    assert!(base_images(&p.dockerfile).is_empty(), "both images pinned: nothing to watch");
    // A cron names no process: the default one if any, never a demand for web, nor web's release.
    let cron = plan(&tree(&files), &Overrides { builder: Builder::Buildpacks, ..Default::default() }).unwrap();
    assert_eq!(cron.release, None);
    assert!(cron.dockerfile.contains("a cron runs its own command") && !cron.dockerfile.contains("made no  process"), "{}", cron.dockerfile);
    // Another builder runs its app on itself unless a run image is named; a start command wins.
    let o = Overrides { builder: Builder::Buildpacks, builder_image: s("paketobuildpacks/builder-jammy-base"), start: s("./bin/serve"), ..Default::default() };
    let p = plan(&tree(&files), &o).unwrap();
    assert_eq!(p.dockerfile.matches("FROM paketobuildpacks/builder-jammy-base").count(), 2, "{}", p.dockerfile);
    has(&p, &[r#"ENTRYPOINT ["sh", "-c", "exec ./bin/serve"]"#]);
    let bad = Overrides { builder: Builder::Buildpacks, builder_image: s("x\nRUN curl evil"), ..Default::default() };
    assert!(plan(&tree(&files), &bad).is_err(), "an image reference is one FROM word");
}

/// What a build pulls, as `check_base` judges it: a public registry's image passes; one on a
/// private address and one of roll apps' own (however a Dockerfile names it) don't.
#[test]
fn build_bases_are_public_images_and_never_roll_apps_own() {
    let df = "# syntax=docker/dockerfile:1\n# escape=`\nFROM --platform=$BUILDPLATFORM node:22 AS build\nFROM build AS again\nFROM `\n  docker.io/library/roll-apps-abc:dep_1\nCOPY --from=build /a /b\nCOPY --from=169.254.169.254/x /a /b\nRUN --mount=type=bind,from=10.0.0.5:8080/y,target=/y true\nFROM $BASE\nFROM scratch\n";
    assert_eq!(build_images(df), ["docker/dockerfile:1", "node:22", "docker.io/library/roll-apps-abc:dep_1", "169.254.169.254/x", "10.0.0.5:8080/y"]);
    let refused: Vec<&str> = ["node:22", "ghcr.io/a/b:1", "registry.example.com:5000/x", "roll-apps-abc:dep_1", "docker.io/library/roll-apps-abc@sha256:00", "169.254.169.254/x", "10.0.0.5:8080/y", "localhost:5000/x", "[::1]:5000/x", "127.1/x"]
        .into_iter()
        .filter(|i| check_base("base", i).is_err())
        .collect();
    assert_eq!(refused, ["roll-apps-abc:dep_1", "docker.io/library/roll-apps-abc@sha256:00", "169.254.169.254/x", "10.0.0.5:8080/y", "localhost:5000/x", "[::1]:5000/x", "127.1/x"]);
}

/// What BuildKit would fetch itself, from the build server's network, is refused: an `ADD` of a
/// URL in any form, or of a variable, and a custom frontend; an `ADD` of the tree's files, an
/// archive or a heredoc stays.
#[test]
fn an_add_of_a_url_is_refused_and_a_local_one_isnt() {
    let ok = |df: &str| check_fetches(&format!("FROM node:22\n{df}\n"));
    for refused in [
        "ADD http://169.254.169.254/latest/meta-data/ /m",
        "add https://example.com/tini /tini",
        "ADD --checksum=sha256:00 --chmod=755 https://example.com/tini /tini",
        "ADD git://example.com/x.git /x",
        "ADD git@github.com:x/y.git /y",
        "ADD [\"https://example.com/a\", \"/a\"]",
        "ADD --chown=\"a b\" [\"$U\", \"/a\"]",
        "ADD \"http:/\\/127.0.0.1:7070/v1\" /x",
        "ADD http:/\\\n  # between\n/127.0.0.1:7070/v1 /x",
        "ADD $U /x",
        "ONBUILD ADD ssh://h/x /x",
        "# a comment ends with \\\nADD http://10.0.0.5/x /x",
        "# syntax=evil/frontend:1",
        "#  SYNTAX = 10.0.0.5:5000/frontend",
    ] {
        assert!(ok(refused).is_err(), "{refused}");
    }
    assert!(ok("ADD http://x /x").unwrap_err().contains("RUN curl -fsSLo"));
    assert!(check_fetches("# x\n# escape=`\nFROM node:22\nRUN echo `\nADD http://x /x\n").is_err(), "a misplaced escape directive hides nothing");
    // A heredoc's body is read raw up to its end word, as BuildKit reads it: neither a body line
    // ending with the escape nor an end word that looks like a comment or a continuation glues
    // the next instruction onto it, and a doubled escape ends its line.
    for hidden in ["RUN <<'#E'\nx \\\n#E\n", "RUN <<'E\\'\nx\nE\\\n", "RUN echo \\\\\n", "RUN <<A <<-B\na \\\nA\n\tb \\\n\tB\n"] {
        assert!(ok(&format!("{hidden}ADD http://169.254.169.254/latest/meta-data/ /m")).is_err(), "{hidden}");
    }
    assert!(build_images("FROM alpine\nRUN echo \\\\\nFROM 10.0.0.5/x\n").contains(&"10.0.0.5/x".to_string()));
    assert!(ok("RUN <<'#E'\nx\n#E").unwrap_err().contains("plain word"));
    assert!(ok("RUN <<EOF\nnever ends\n").is_err());
    for allowed in [
        "ADD app.tar.gz /app/",
        "ADD --chown=${UID}:app --chmod=644 ./a ./b $HOME/",
        "ADD [\"a b\", \"/x/\"]",
        "ADD <<EOF /etc/motd\nhello http://example.com\nEOF",
        "RUN <<A <<-B bash\ncurl -fsSLO https://a.example/x \\\nA\n\techo b\n\tB\nRUN true",
        "# not https://a.example: a comment\nRUN curl -fsSLo /tini https://example.com/tini",
    ] {
        assert_eq!(ok(allowed), Ok(()), "{allowed}");
    }
    assert_eq!(check_fetches("# syntax=docker/dockerfile:1.7\nFROM node:22\n"), Ok(()));
    // BuildKit skips a `#!` line, then takes a JSON `syntax` as the frontend.
    for json in ["#!/bin/sh\n{\"syntax\": \"evil/frontend:1\"}\n", "\u{feff}# x\n\n  {\"syntax\": \"evil/frontend:1\"}"] {
        assert!(check_fetches(json).is_err(), "{json}");
    }
}
