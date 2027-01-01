import type { Words } from "./type";
import { BOTH, CRAWLERS } from "../crawlers";

const JOB = { search: "AI search", answers: "Somebody’s question", training: "Training" };

export const words: Words = {
  h1: "Which AI crawlers your site lets in",
  lead: "Choose what they may use it for and copy the robots.txt. Or paste yours and see who walks in today.",
  read: {
    title: "Three reasons an AI company opens your page",
    text: [
      "Search crawlers find pages so an assistant can link to them. Question crawlers open one page because a person asked about it. Training crawlers collect text to teach a model. Each company uses different names for them, so you can let in the first two and keep the third out.",
      "Robots.txt is a request. The companies below say they follow it, except where the table says a person’s question may go past it.",
    ],
    table: {
      caption: "Every crawler, as its owner describes it",
      head: ["Name in robots.txt", "Owner", "For", "What it does", "Follows robots.txt"],
      rows: [...CRAWLERS.map((c) => [c.token, c.owner, JOB[c.job], c.does, c.obeys === "yes" ? "Yes" : "Not always"]), ...BOTH.map((c) => [c.token, c.owner, "Search and AI answers", c.does, "Yes"])],
    },
  },
  mistakes: {
    title: "What the file really says",
    list: [
      { title: "A named group replaces the general one", text: "Once you write User-agent: GPTBot, GPTBot stops reading your User-agent: * rules. Repeat the private folders in its group, or it may open them." },
      { title: "Two names on one line", text: "User-agent: GPTBot, CCBot matches nobody. Each name needs a line of its own." },
      { title: "Shutting out Googlebot", text: "Googlebot reads for ordinary search and for AI answers alike. Disallow it and you leave Google. To stay out of training, disallow Google-Extended." },
      { title: "Robots.txt as a lock", text: "The file tells everybody which folders you’d rather hide. Put a login in front of what’s private." },
    ],
  },
  questions: [
    { q: "How do I block AI from training on my site?", a: "Disallow the training crawlers in robots.txt: GPTBot, ClaudeBot, Google-Extended, Applebot-Extended, meta-externalagent, Amazonbot, MistralAI-Training and CCBot. Microsoft also reads the shared name __usage_ai-training, from 1 February 2027, and Google says it intends to. What was collected before stays collected." },
    { q: "Does blocking GPTBot take me out of ChatGPT’s search?", a: "No. ChatGPT’s search uses OAI-SearchBot, and OpenAI treats the two apart. Keep that one in and block GPTBot." },
    { q: "Does Google-Extended change my place in Google Search?", a: "No. Google says it isn’t used for Search. It only decides whether your pages may train Gemini and ground its answers outside Search." },
    { q: "How fast does a change work?", a: "OpenAI says its search needs about 24 hours, and DuckDuckGo says 72. The others don’t give a time." },
  ],
  sources: [
    { name: "RFC 9309, robots.txt", url: "https://www.rfc-editor.org/rfc/rfc9309.html" },
    ...[...new Map([...CRAWLERS, ...BOTH].map((c) => [c.source, { name: c.token === "Bingbot" ? "Microsoft" : c.owner, url: c.source }])).values()],
  ],
};
