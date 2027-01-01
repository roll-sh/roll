import type { Words } from "./type";

export const words: Words = {
  h1: "Check a .env file",
  lead: "Paste it to find what breaks it, which keys are live, and what your .env.example has that it doesn’t. It stays in this tab.",
  read: {
    title: "Why the same file reads differently",
    text: ["There is no standard for .env files, so each tool has its own rules. Quotes around anything that isn’t plain letters and digits avoid most of the differences. This page warns where two common readers disagree."],
    table: {
      caption: "One line, four readers",
      head: ["The line", "Node’s dotenv", "Docker Compose", "docker --env-file", "A shell"],
      rows: [
        ["A=\"b c\"", "b c", "b c", "\"b c\", quotes and all", "b c"],
        ["A=b#c", "b", "b#c", "b#c", "b#c"],
        ["A = b", "b", "b", "an error", "an error"],
        ["A=\"$HOME\"", "$HOME", "your home folder", "\"$HOME\"", "your home folder"],
      ],
    },
  },
  mistakes: {
    title: "The expensive ones",
    list: [
      { title: "The file was committed once", text: "Deleting it later doesn’t take it out of git’s history. Make new keys first, and clean the history after." },
      { title: "A secret behind a public name", text: "Whatever starts with NEXT_PUBLIC_ or VITE_ is copied into the page’s JavaScript. Everybody who opens the page has it." },
      { title: "The same key twice", text: "Most readers keep the last one, and nothing tells you. You change the first, and nothing happens." },
      { title: "An example with real values", text: "A .env.example is meant to be committed. Copy the one this page makes: it keeps the names and your comments, and only values that can’t be a secret." },
    ],
  },
  questions: [
    { q: "Is it safe to paste a .env file here?", a: "The file isn’t sent anywhere. The check runs in your browser, this page’s security policy allows connections only to roll itself, and the file isn’t put in the address or stored. Close the tab and it’s gone. You can also turn off your network first: the page still works." },
    { q: "Should a .env file be in git?", a: "No. Put .env in .gitignore and commit a .env.example with the names and no values, so others know what to fill in." },
    { q: "Do I need quotes in a .env file?", a: "You need them when the value has a space, a # or a $. Single quotes keep everything as it is. In double quotes, \\n becomes a new line, and some tools fill in variables." },
  ],
  sources: [
    { name: "dotenv for Node", url: "https://github.com/motdotla/dotenv" },
    { name: "Docker, .env files in Compose", url: "https://docs.docker.com/compose/how-tos/environment-variables/variable-interpolation/" },
    { name: "Docker, run --env-file", url: "https://docs.docker.com/reference/cli/docker/container/run/#env" },
  ],
  roll: { text: "roll secrets keeps them out of files: roll run starts your program with its values, and they never touch the disk.", href: "/products/secrets", link: "Secrets" },
};
