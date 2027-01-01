import type { Words } from "./type";
import { CLIENTS } from "../mcp";

const path = (p: string | Record<string, string>) => (typeof p === "string" ? p : p.mac!);

export const words: Words = {
  h1: "An MCP config for every client",
  lead: "Fill in one server and get the file each client wants. Or paste a config you have, from any of them, and take it to another.",
  read: {
    title: "Where each client keeps its MCP servers",
    text: ["Nearly every client reads the same JSON, a list of servers under mcpServers. What differs is the file, and a few names. Codex reads TOML, Zed calls the list context_servers, and Claude Desktop’s file takes only servers that run on your computer."],
    table: {
      caption: "Files on a Mac. Pick your system above for the others",
      head: ["Client", "File", "Who it’s for"],
      rows: CLIENTS.filter((c) => c.id !== "json").flatMap((c) => c.places.map((p) => [c.name, path(p.path), p.for])),
    },
  },
  mistakes: {
    title: "Why the server doesn’t show up",
    list: [
      { title: "No type on a remote server", text: "Claude Code skips an entry that has a url and no \"type\": \"http\", and shows an error. Cursor works without it." },
      { title: "The app wasn’t restarted", text: "Claude Desktop reads its file only when it starts. Closing the window isn’t enough, so quit it." },
      { title: "A token in a shared file", text: ".mcp.json and .cursor/mcp.json are committed with your project. Write ${NAME} there and keep the value in your environment." },
      { title: "The command isn’t found", text: "An app you open from the dock has a shorter PATH than your terminal. If npx isn’t found, write its full path. which npx tells you what that is." },
    ],
  },
  questions: [
    { q: "Where is Claude Code’s MCP config file?", a: "A project’s servers are in .mcp.json at its root, which you commit. Your own are in ~/.claude.json. claude mcp add writes there for you, and --scope project writes to the project’s file instead." },
    { q: "How do I add a remote MCP server to Claude Desktop?", a: "As a connector, in the app’s settings. claude_desktop_config.json is only for servers that start as a program on your computer. The server has to be reachable from the internet." },
    { q: "Can I use the same MCP config in Cursor and Claude Code?", a: "Mostly. Both read mcpServers. Claude Code needs \"type\": \"http\" beside a url, and reads variables as ${NAME}, where Cursor writes ${env:NAME}." },
    { q: "What happened to .vscode/mcp.json?", a: "VS Code now reads .mcp.json in the workspace and ~/.copilot/mcp-config.json for you, with the list under mcpServers. The older file, with its list under servers, goes away in February 2027." },
  ],
  sources: CLIENTS.filter((c) => c.id !== "json").map((c) => ({ name: c.name, url: c.source })),
  roll: { text: "The example is roll’s own server. It lets an agent make apps, databases and sandboxes on roll, with the rights you give it.", href: "/products/access", link: "Access & MCP" },
};
