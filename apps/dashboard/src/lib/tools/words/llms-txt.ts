import type { Words } from "./type";
import { SPEC } from "../llms";

export const words: Words = {
  h1: "Write an llms.txt, or check yours",
  lead: "An llms.txt tells an AI assistant what your site is and which pages to read. Fill in the fields, or paste the file you have.",
  read: {
    title: "What goes in the file",
    text: [
      `An llms.txt is a Markdown file, usually at the root of a site. Only the title is required. Version ${SPEC.version} of the format, from November 2026, allows one # title, a summary after >, any text, and then sections of links.`,
      "Nobody has promised to read it. It costs little to have, and an assistant that looks for it gets your best pages without the menus and scripts.",
    ],
    table: {
      caption: `The format, from ${SPEC.url.replace("https://", "")}`,
      head: ["Part", "Written as", "Needed"],
      rows: [
        ["Title", "# Name of the site", "Yes, once"],
        ["Summary", "> One or two sentences", "No, and worth having"],
        ["Base address", "Base URL: https://example.com/", "Only for relative links"],
        ["Details", "Any text, with headings from ### down", "No"],
        ["Section", "## Name, then a list", "No"],
        ["Link", "- [Name](address): a note", "In each section"],
      ],
    },
  },
  mistakes: {
    title: "What makes one useless",
    list: [
      { title: "A copy of the sitemap", text: "An assistant reads the file whole. Ten good pages with a note each help it more than 400 addresses." },
      { title: "Links without notes", text: "Docs, API and Guide say nothing. Write what a page answers, as in: prices by plan, and what happens at the limit." },
      { title: "Links to pages full of script", text: "Link the Markdown version if there is one. Many assistants don’t run JavaScript, so they’d see an empty page." },
      { title: "The wrong answer from the server", text: "Open the address yourself. A site that sends its home page for every unknown address sends that here too." },
    ],
  },
  questions: [
    { q: "Does llms.txt help with Google?", a: "No. Google Search doesn’t use it. It’s for assistants and agents that look for it, and for people who paste it into one." },
    { q: "Where do I put llms.txt?", a: "At the root of the site, as https://example.com/llms.txt. The format also allows one in any folder, for that part of the site." },
    { q: "What is llms-full.txt?", a: "A second file with the whole text of your pages in one, for an assistant that wants everything at once. The format doesn’t define it, and many documentation sites have one." },
    { q: "What about the Optional section?", a: "Version 2 dropped its special meaning. A section called Optional is now a section like the others." },
  ],
  sources: [{ name: `llmstxt.org, version ${SPEC.version}`, url: SPEC.url }],
  roll: { text: "roll.sh has one too, made from the same text as its pages.", href: "/llms.txt", link: "roll’s llms.txt" },
};
