import type { Words } from "./type";

export const words: Words = {
  h1: "A Dockerfile for your app",
  lead: "Pick what it’s written in and copy a small image that doesn’t run as root. Every step says why it’s there.",
  read: {
    title: "Why there are two images in it",
    text: [
      "The first image builds your app, and the second only runs it. Compilers, caches and test packages stay in the first, so what you ship is smaller and has less in it to attack.",
      "The order matters as well. The list of packages is copied before your code, so a change to your code doesn’t install everything again.",
    ],
    table: {
      caption: "What the second image is",
      head: ["For", "It runs on", "As the user"],
      rows: [
        ["Node, Next.js", "node, slim", "node"],
        ["A static site", "nginx-unprivileged, on Alpine", "nginx"],
        ["Python", "python, slim", "app"],
        ["Go", "distroless static, with no shell", "nonroot"],
        ["Rust", "debian, slim", "app"],
        ["Ruby", "ruby, slim", "app"],
        ["PHP", "frankenphp", "app"],
      ],
    },
  },
  mistakes: {
    title: "What makes an image big, slow or leaky",
    list: [
      { title: "No .dockerignore", text: "COPY . . then takes your .env, the whole of git’s history and node_modules from your laptop. Copy the second file too." },
      { title: "A secret in ENV or ARG", text: "Both can be read in the finished image by anybody who pulls it. Give secrets when it starts, or with --mount=type=secret while it builds." },
      { title: "Listening on localhost", text: "Inside a container, 127.0.0.1 is the container alone. Listen on 0.0.0.0, or nobody reaches it." },
      { title: "CMD npm start", text: "npm stands between Docker and your app and can keep the stop signal from it, so requests are cut off. Start node itself." },
    ],
  },
  questions: [
    { q: "Should I use Alpine?", a: "For Node, Python and Ruby, take slim. Alpine has a different C library, so packages with native code may have to be compiled, or behave differently. For a server that only hands out files it’s fine." },
    { q: "Why shouldn’t a container run as root?", a: "Root in a container is root to everything that’s mounted into it, and one flaw in the kernel away from the host. An app almost never needs it." },
    { q: "Do these files need BuildKit?", a: "Yes, for the cache mounts. Docker has used BuildKit by default since version 23. The first line, # syntax=docker/dockerfile:1, gets its current syntax." },
    { q: "Were these Dockerfiles tested?", a: "They follow what roll’s own builder writes for the same kinds of app, which runs every day. PHP is the exception and uses FrankenPHP. Your app’s own needs, such as a system library, are yours to add." },
  ],
  sources: [
    { name: "Docker, building best practices", url: "https://docs.docker.com/build/building/best-practices/" },
    { name: "Next.js, standalone output", url: "https://nextjs.org/docs/app/api-reference/config/next-config-js/output" },
    { name: "FrankenPHP, Docker images", url: "https://frankenphp.dev/docs/docker/" },
    { name: "nginx-unprivileged", url: "https://github.com/nginx/docker-nginx-unprivileged" },
  ],
  roll: { text: "On roll you need no Dockerfile. It looks at your code, writes one like this and runs it. If you have one, it uses yours.", href: "/products/apps", link: "Apps" },
};
