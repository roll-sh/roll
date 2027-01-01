# The marketing pages

`/`, `/products` and `/products/<slug>` sell roll to someone who has never seen it. They follow
AGENTS.md's look (monochrome, hairlines, the accent used sparingly, Horizon as the logo). Two kinds
of picture explain the products, and they're never mixed up:

- **The dashboard is the dashboard.** Any picture of the product is a render of the real app.
- **A concept is a drawing or a demo.** What a product does (a branch forking, a queue fanning out) is
  drawn in SVG or played on a canvas. Neither ever imitates a dashboard page.

Everything a page says about a product comes from `apps/dashboard/src/lib/marketing.ts`.

## Layout

- One column for every page, its header and its footer: `WRAP` in `components/marketing/layout.ts`
  (90rem wide, gutters of 20, 32 and 48px). `H2` and `EYEBROW` there are the section headline and
  the mono label over it. Don't set a width or a gutter of your own.
- The home page (`components/marketing/home/`) follows one lamp shop: a bot builds it, another changes it, it
  breaks at night and is fixed, and a month of it is paid for. The products, the price of CI and a place to
  ask for something of your own are its other sections. Before the last one it says in plain words what roll
  is and answers what people ask (`home/questions.tsx`).
- `/products`: every product as a thing on a shelf, then finding one by what you need (see "The All
  products page").
- Every product has a page made for it (see "The product pages").
- One idea and one main picture a section, and few words: the picture explains, the words name
  it. Nothing is added to look busy. When in doubt, remove.

## The header and the footer

`MarketingHeader` and `MarketingFooter` (`components/marketing/chrome.tsx`) are on every marketing
page: `/`, `/products`, `/products/<slug>` and `/brand`. A page never builds its own.

- What they link to, beside the products, is `components/marketing/nav.ts`. Every link there is a
  route or an anchor that exists.
- The bar is the Horizon logo, the Products and Developers menus, the products in `PINNED`, Sign in
  and the one primary button. At the top of a page it's clear, so a hero's backdrop runs under it;
  once the page has moved it takes a hairline and a blurred backdrop.
- The menus (`menus/doors.tsx`) are one floating panel under the bar, and the page behind steps back.
  Going between the two only changes the panel's height (220 to 300 ms).
  - Products: five doors named after what somebody needs, with three products each by the marks the
    dashboard has for them (`menus/mark.tsx`). The door you're at opens wide: it shows the product's drawing
    of the product you point at, and a line about each. The others make room, so every name stays on screen.
  - Developers (`SETUP`): only what a developer can't get from the bar or from Products, which is three
    lines to copy: the sentence for a coding agent, the install line (Windows' own on Windows) and the
    MCP server's address. No links: a page goes in the bar, in Products or in the footer.
  - A new product goes in a door (`DOORS`), with its few words for a narrow screen (`SHORT`).
- `MarketingHeader` holds what opens and closes a menu and the keys; the panel gets that as
  `MenuProps` (`menus/menu.ts`).
- It opens on hover, a click, or the keyboard (Enter, Space, the down arrow). Tab goes from a
  trigger into its menu and out the other end to what follows in the bar; the arrow keys go to the
  nearest link that way (`toward`), and up from the first row to the trigger; Escape closes it and
  gives the focus back to its trigger. A menu opened by hover stays open through the click that
  follows. Leaving the header closes it after 140 ms.
- Below `lg` the menus are one sheet under the bar (`DoorsSheet`): the same doors above each other, one
  open at a time, then the lines to copy, roll's own code, and Sign in and the primary button pinned at the bottom.
  The page under it doesn't scroll; it's `inert` while closed.
- Under reduced motion nothing slides or grows: menus and the sheet cut.
- The footer is the logo, one sentence and the install line, then a column per family and one for
  the rest of the site (`FOOTER`), over a line with the legal pages (`LEGAL_LINKS`), and the year
  with the company's name, number and office (`COMPANY_LINE`), which UK law asks for on its site, and
  roll code's tagline. The home page already has the install line above the footer, so it passes
  `showInstall={false}`.
- The menus' panel is `pop`, as everything that floats is (AGENTS.md, "What floats"). Everything else is flat.

## The home page's hero

`Hero` (`home/hero.tsx`) is one headline, one sentence and the real dashboard, where a bot builds what
somebody picks. Pip, Nova and Kit sit on the dashboard's top edge, each in a sandbox whose front says what
they would build, its size and what a month of it costs running 24/7, and that it's free asleep. When the
website is built the bot sleeps, and its price is free. The page never says a price by the hour there.

Don't say all of roll runs on AWS: the sandboxes run on roll's own fleet.

`ORDERS` (`home/orders.ts`) are the three things to pick and `live-canvas/story.ts` their steps. A step is first a picture of
the dashboard (`assets/marketing/orders/`, made by `scripts/marketing-shots/shots.mjs orders`, or
`orders dark-shop` for one), then the live canvas in `live-canvas/`, whose code has a file of its own and
goes on from the picture it finds. One pointer moves and clicks, and nothing else jumps around. After rendering,
check each step's `cursor` and `focus` (what a phone looks at) against its picture. A website opens only when
somebody asks for it. The scene pauses with its button, offscreen and in a hidden tab, and with reduced motion it
shows the finished shop.

"Set up with AI" copies `AGENT_PROMPT` (`lib/marketing.ts`), one sentence for a coding agent. The page
it names, `public/SKILL.md`, has the steps, sign-up included ([accounts.md](accounts.md#signing-up-from-an-agent)).

The receipt, at `#pricing` (`home/price.tsx`), uses `SANDBOX_RATE` for roll and the published
compute rates for E2B, Daytona and Modal (`other-sandboxes.ts`). Verify those prices before changing
their date. Another company's price isn't shown in dollars there, since it reads as roll's own: say how
many times as much it is (`timesOurs`). The CI section is the one place that has them (below).
Sleep is free there because the sandbox's 8 GB is within every plan's free sleeping disk
(`ASLEEP_FREE_GB`, from `lib/plans.ts`): keep the amounts next to the claim.

The hero uses the `valley` setting of `DitherScape` to frame the bots with hills.

Around the words float the logos of subscriptions people can bring (`PLANS`), in their own colours
(`--logo-*`), some of those the model gateway signs in to (`docs/code/gateway.md`, "Subscriptions").

The hills come with the page as a still (`.stage-land`, 6 KB, preloaded) until their canvas has drawn
its first frame. After changing `DitherScape`'s valley, make it again with
`apps/dashboard/scripts/marketing-shots/land.mjs`.

## Links, search and assistants

What a public page says about itself to a search engine, an AI assistant or whoever is sent a link to it is
`lib/site-pages.ts`: its title, its description, its picture, its one address (`canonical`) and the facts as
data (schema.org). A route takes it with `siteRoute` (`lib/product-route.ts`), so none of it is in the entry.

- A title says what the page is for somebody who has never heard of roll, in under 60 characters with
  " · roll"; a description is one or two plain sentences. What customers can't have yet says "Not open yet."
  by itself (`status` in `lib/marketing.ts`).
- The pictures are `public/opengraph-image/`, made from the pages' own drawings by
  `scripts/marketing-shots/link-cards.mjs`. Few words and one drawing: a chat shows them 400 px wide.
- `lib/questions.ts` is what roll is and what people ask, in answers that make sense on their own, because
  assistants quote them. The home page shows them (`#questions`). Every number in them comes from the same
  constant as on the rest of the site.
- Every page is there as Markdown too, for agents: at its address with `.md`, at its own address when a request
  would rather have Markdown than HTML (`Accept`), and all of them in `/llms-full.txt`. `lib/site-text.ts` makes them from the
  data the pages show, and `start.ts` answers with them.
- A family of pages beside the products (`FAMILIES` in `lib/site-pages.ts`) brings its pages' titles and, in `TEXTS`
  (`lib/site-text.ts`), what they say as text. Its pages are then in the sitemap, `llms.txt` and
  `llms-full.txt`; a page without its text fails the test. Keep long text out of the family itself: that loads in the browser.
- `public/sitemap.xml`, `public/llms.txt` and what agents look for by themselves (`public/.well-known/`: the skill
  `SKILL.md` is, and where the MCP server says what it is) are written by `site-pages.test.ts` (`-u`); the test
  fails when they fall behind. `public/robots.txt` is by hand, and lets everyone read what's public, assistants
  and their crawlers by name.
- `favicon.ico` and `apple-touch-icon.png` come from `pnpm --filter @roll/brand export`.

## The docs

`/docs` is how customers use roll.sh, for people and for coding agents. The rest of this folder is for those who
build roll or run their own server. The docs are not.

- A page is a Markdown file in `apps/dashboard/src/content/docs/<section>/`, with a `title`, a `description` and, when the
  sidebar needs a shorter one, a `name`. `lib/docs.ts` has the sections and their order. The list of pages loads with the
  docs, a page's text only with that page (`docs-front.ts`, `lib/docs-server.ts`).
- Only what works on roll.sh today goes in. When a product opens to customers, or custom domains get their certificates
  (`apps/domains.md` says they don't yet), its page changes in the same pull request.
- `{{name}}` in a page is a price or a limit from the site's own constants (`lib/docs-text.ts`). A number without one was
  read from the code, so change it there and here together.
- The command line's pages (`content/docs/cli/`) are made from the help of the released `roll`. Run
  `node apps/dashboard/scripts/docs-cli.mjs` after every release of it, never edit them by hand.
- `lib/docs.test.ts` fails on a link or an anchor that isn't there, and on a `roll` command or option in a guide that the
  command line's pages don't have.
- For machines: `/docs/llms.txt`, `/docs/apps-openapi.json` (`docs/apps/openapi.json` with roll.sh's address) and
  `/.well-known/api-catalog`, all from `lib/docs-openapi.ts` and `lib/docs-text.ts`. The image's build copies that OpenAPI
  file in by name (`deploy/cloud/Dockerfile`).

## The sign-in page

`/signin` (`components/signin.tsx`) is the hero's world around a form: a headline, then Pip, Nova and
Kit at their laptops on the card's top edge (`components/signin-crew.tsx`), the hills to either side.
The bots and the hills are the hero's own (`components/marketing/crew.tsx`), so change them there.

Pip and Kit get on with their work while Nova follows the sign-in (`CrewStep`): it reads along with
what's typed, looks out for the mail, and asks when something went wrong. All three type while roll
checks, and look up once it's done. They only decorate, so they're hidden from assistive tech and the
form says everything itself.

Under the card, one line links the terms and the privacy policy.

## The legal pages

`/legal` (the company's details), `/legal/terms`, `/legal/privacy` and `/legal/data-processing` are
`components/legal/`, on one frame (`page.tsx`): a page is a list of sections, and its contents list
comes from them. The company's name, number, office, ICO registration and address are
`lib/company.ts` and nowhere else in the dashboard. They say what roll does, so a change to what
roll collects, how long it keeps it or who processes it changes the page in the same pull request,
with its date.

## The products' drawings

`components/marketing/art/` has one line drawing per product, grouped by family, built from `kit.tsx`. `ART`
(`art/all.ts`) has them by slug; the Products menu shows the one you point at. A new product needs one.

- `Art` is a 320×200 SVG (`w` and `h` change the sheet). Strokes don't scale with it, so lines
  stay hairlines at any card size.
- `Chip` is a pill with a mono label in it (a client, a command, a key) and `Tile` a rounded square
  with an icon (a resource). Both sit on `fill-panel`, so a wire can run behind them.
- Colours are token classes (`stroke-line-2`, `stroke-subtle`, `fill-fg`…). The accent marks one
  thing per drawing: what just happened (`Beacon`), or the one item that needs someone.
- `Dither` fills a shape with a halftone pattern at 25, 50 or 75%: that's how a drawing shades,
  never with a gradient.
- `T` is a mono label. Labels are things a person would type or read in the product (`GET cart:42`,
  `pr-1240`, `idle · 0 CU`), not captions.
- Motion is `flow` (dashes marching along a path) and `pulse`, both CSS. They run only while the
  card is on screen (`.art[data-live]`, in globals.css) and not at all under reduced motion, where
  the drawing is its own still frame.

## The product pages

Every product has its own route in `routes/products/` and its own folder. Agents, Code, Secrets, Redis,
Storage and Tasks are each a place of their own; the other nine are built from the plain pages' kit
(all below). There's no template: a new product needs a page before it's in `PRODUCTS`.

- The ground is the site's own, near-black or near-white, on every page but Agents. Colour is only on what has one: the
  bots, a logo, a file or a thing for sale, and one small mark that says something. No coloured sections (the owner's request).
- No page ends with cards of other products (the owner's request): the header's menu and the footer have them all.
- A product customers can't make on roll.sh yet says so on its page. The line is its `status` in
  `lib/marketing.ts`: Postgres, NoSQL, Storage, Streams, Queues and Tasks have one. Delete it when the product opens.

A product in `lib/marketing.ts` has what the home page's cards use (its `features` have an `icon`
each), `tagline` and `blurb` for its page's description, and `status`.

## The All products page

`/products` (`routes/products/index.tsx`, `components/marketing/all-products/`) shows each product as the
one thing you remember from its page: the gelato shop, the building, the plug, the cat's photo and its bin.

| Part | What you do | What it says |
| --- | --- | --- |
| the shelves (`shelves.tsx`, `things.tsx`) | point at a thing or tap it, or watch the ball | its name, what it's for, and whether it's open yet |
| "I need" (`needs.tsx`, `need.ts`) | finish the sentence in your own words, or pick a phrase | which product that is |
| the end (`last.tsx`) | | how to start |

- The headline's full stop is a ball. It rolls down the leaning shelves (`run.ts`), and everything it
  passes does its trick. At the end the bots head it into the last headline.
- `things.tsx` has a drawing for each product, made for this page: it never imports a product page's
  scene, or it would load that page's code. A trick is CSS only (`data-on`), and what it changes stays
  as long as it's on, so under reduced motion the drawing shows how it ends. Then the ball stays a full stop.
- Where a thing stands is its place in `ORDER`, worked out for a wide window, a tablet and a phone (three to a shelf).
- "Not yet" and the count in the first screen come from `status` in `lib/marketing.ts`.
- A finger's first tap is a look and the second goes to the page (`use-pick.ts`). A mouse and the keyboard go at once.
- `productFor` finds a product by its words in `need.ts`, by what it replaces (`insteadOf`, `compat`), and with a
  letter wrong. It answers nothing rather than guess.
- A new product needs a drawing in `THINGS`, a place in `ORDER` (count the headline's "Fifteen"), its few words in `FOR`, its
  `WORDS`, and a phrase in `SAID`. Every class starts with `al-`.

## The pricing page

`/pricing` (`components/marketing/pricing/`, every class starts with `ps-`) says what roll costs: the plans with a dot
for every sandbox that may be awake at once, a month somebody puts on a shop's scale, every price, the spend cap and
what people ask. All of its words and numbers are `lib/pricing.ts`, and its Markdown (`lib/pricing-text.ts`) is made
from the same.

- `lib/plans.ts` are the plans for every public page, the home page's schema.org offers too. `pricing.test.ts` fails
  when they, or the rates, differ from `crates/roll-billing`.
- Three constants say what's true today. `PLANS_OPEN` (`lib/plans.ts`) is false until billing is on at api.roll.sh:
  turning it on takes away "can't be bought yet" and "nobody is charged" everywhere. Beside it,
  `SANDBOXES_TODAY` is how many sandboxes an account has until then, and `CI_OPEN` who has CI.
- A product with no price says so ("No charge today"). Never put AWS's cost of it there, and never a price for a
  product customers can't use yet.
- Prices are by the month. The ones by the hour, the second and the gigabyte are in the folded table and the Markdown.
- A month on the scale is at list price, with every bot awake at the same time and the website's visits spread over the
  month, which is the most they can cost. The needle and the bill are one plan's total, the cheapest that fits.

## The comparison pages

`/compare`, `/compare/roll-vs-<company>` and `/alternatives/<company>` (`components/marketing/compare/`, data in `lib/compare/`)
answer "roll vs Railway" and "Upstash alternatives". They're honest first: each says when to take the other one and
what roll hasn't got, and only what people can use on roll.sh today is compared.

- **One record a company** (`records.ts`): the answer, the table's rows, when to take which, the move, questions and
  sources. The page, its Markdown (`text.ts`) and its schema.org come from it. `others.ts` is the same for the alternatives.
  `pages.ts` has only names, titles and descriptions, because every public page loads it.
- **Every fact about somebody else is read on their own page**, which is in `sources`, on the day `CHECKED_ON` says. What
  isn't there is left out, and a row one side has no answer for isn't shown. Move the date only after reading all of them
  again. What 2 vCPUs cost elsewhere is `components/marketing/other-sandboxes.ts`, for the home page too.
- **When roll changes, change `ROWS`** (roll's side of every table) and read the records' `has` and `theirs`: Postgres,
  disks, plans people can buy, a published price or a second place to run make many of them wrong.
- **The picture is a horizon** (`horizon.tsx`): them above the line in their colour, roll below it in the logo's bands, both
  put to the same made-up day, month or team by their own rules (`scene.ts`). What differs is what doesn't mirror, also
  where the other one wins (Vercel is on for less time than roll). It says it's made up by what you can change in it.
- On an alternatives page everyone stands on that line, and whoever hasn't what you ask for goes under it.
- Other companies' marks are in `marks.tsx` and only name them; every page says roll isn't connected to them.
- A new company needs an entry in `COMPANIES`, a record and a mark. An unknown address is a real 404. Every class starts with `cp-`.

## The free tools

`/tools` and ten pages under it (`routes/tools/`, `components/marketing/tools/`, `lib/tools/`) each do one small
job somebody searches for: MCP configs, the price of a GitHub Actions workflow, cron, a `.env` check, secrets,
JWTs, AI crawlers, `llms.txt`, Dockerfiles and Redis memory. They're free and need no account.

What has to stay true:

- **Nothing leaves the browser.** A tool makes no request, and the page says so. What's in the address (`hash.ts`) is
  settings only: never a token, a key, a `.env` or a header's value. MCP's `inLink` leaves the server out as soon as
  any of it could be a secret.
- A tool opens with an example in it and its answer in the server's HTML, so it reads without JavaScript.
- A page loads its own tool and no other. `/tools` gets its ten answers from `lib/tools/bench.ts` in the loader, and the
  drawings both use (`dial`, `receipt`, `bytes`, `heads`) know nothing about the tools. A tool's route holds only its name (`toolRoute`): every page of the site downloads the routes.
- The page and its Markdown say the same: the words are `lib/tools/words/<slug>.ts`, and `lib/tools/text.ts` adds what the
  tool answers for its example.
- Other companies' facts (prices, crawlers' names, where a client keeps its file) have the page they were read on and the
  day beside them. Read them again before changing the day.
- Redis memory is a model checked against real servers: `memory.measured.json` is what Redis 7.2 and Valkey 9.2 said, and
  the test holds the model to it. Redis 7.4 and later is never read for it.
- One quiet line about roll a page, only where roll does that job, and only about what customers can have.

`/tools` is a bench the tools lie on, never a grid of cards, and each page is laid out for its own job. Every class starts with
`tl-`. A new tool needs its entry in `TOOLS`, its words, its text, its route, and its own thing on the bench (and the headline's "Ten").

## The agents page

`/products/agents` (`routes/products/agents.tsx`, `components/marketing/building/`) isn't made of those
sections. It's a building at night with an agent in every window, and you go down through it. Each
floor is one thing roll does with agents, and you do it there:

| Floor | What you do | What it says |
| --- | --- | --- |
| the front (`hero.tsx`) | answer the three who knock | every agent on one screen, and it asks when it needs you |
| 3 (`kitchen.tsx`) | press Enter twice | a computer is connected with `roll agent login` and `roll agent up` |
| 2 (`servers.tsx`) | pull the lever back | checkpoints |
| 1 (`sandbox.tsx`) | pull the light's cord | a sandbox's price awake, and nothing asleep |
| the lift (`handover.tsx`) | carry a job to another agent | delegation |
| the street (`street.tsx`) | answer on a phone | the same agents in a phone's browser |
| the empty window (`vacancy.tsx`) | put a bot in | how to start |

- It's night in both themes. Its colours are its own (`building.css`, and `palette.ts` for what its
  canvases draw), the header takes `night`, and `.night` in globals.css has the tokens for roll's
  own components on it. Every class starts with `ab-`.
- The bots are the app's own heads (`lib/bot-face.ts`, `lib/bot-motion.ts`), drawn by `head.ts`.
- The front is one canvas for all its windows (`front.ts`). Every window is also a real button, so
  the keyboard and a screen reader get all of it. The arrow keys move between them.
- Each scene shows by itself what it does if nobody touches it, once, and never after someone did.
  `ticker.ts` runs every animation: only on screen, and a still picture under reduced motion.
- The knocking makes a sound only after the sound button is pressed.
- The prices come from `lib/marketing.ts`. The commands and what they print are roll's own.

## The code page

`/products/code` (`routes/products/code.tsx`, `components/marketing/code-page/`) is a page of its own
too. Its headline is main, built of blocks, and the bots throw their changes on it.

| Section | What you do | What it says |
| --- | --- | --- |
| main (`hero.tsx`, `stack.ts`) | land the changes yourself, or pull the headline apart | the merge queue gives a broken change back and lands the rest |
| one second (`second.tsx`) | hold the button | how many merges roll does, and in which test |
| the lines (`lines.tsx`) | pull a line down, or press it | who changed it last, and what was there before |
| the review (`review.tsx`) | pull the line to Juno or Ana | a person approves what a bot writes |
| roll and GitHub (`mirror.tsx`) | write a commit | GitHub gets the same commit with the same id |
| still git (`still-git.tsx`) | run the commands again | the CLI, and how to start |

- It follows the site's theme. The bots are its colour: their heads, a thin edge on a change, line or
  commit that's theirs, and a change's whole block for a moment when it lands. Red is a broken change
  or a broken main. The canvases read the page's tokens through `tune` (`colors.ts`), again when the
  theme changes. Every class starts with `cd-`.
- It shares `ticker.ts`, `head.ts`, `live-bot.tsx` and `palette.ts` with the agents page.
- The commit ids are real ones (`commit-id.ts`). What the commands print is copied from `roll-cli`:
  change both together.

## The secrets page

`/products/secrets` (`routes/products/secrets.tsx`, `components/marketing/secrets-page/`) is a chat
in which Sam asks for the .env, and what you do instead of sending it:

| Scene | What you do | What it says |
| --- | --- | --- |
| the chat (`chat.tsx`) | send the file, then black out every copy | a file that's sent is everywhere |
| the names (`names.tsx`) | hold Mara, Jonas or Ines | what an admin, a developer and a viewer may see |
| one key (`once.tsx`) | change it once | everything that uses it gets the new one |
| Rex (`rex.tsx`) | give the key to the checkout or a stranger's issue | a bot's app gets the key, the bot doesn't |
| the log (`record.tsx`) | cross a line out | the audit log shows an edited line |
| the chat again (`answer.tsx`) | send a command | `roll run` |

- It follows the theme with the site's own tokens. Rex is its only colour, and red only the stamps that
  say no. What it adds are tokens on `.sc-page` (`secrets-page.css`), and every class starts with `sc-`.
- What's hidden is under a marker (`--sc-bar`): black in light mode, and on black a grey that still shows.
- What you open and change on the page is in its log.
- Each scene plays once by itself if nobody touches it (`script.ts`). Under reduced motion every scene
  is at its end at once.
- Every key is made up and matches no provider's format.
- Placeholders swapped on the way out aren't on the page: they need closed networks, which are off on
  roll.sh.

## The Redis page

`/products/redis` (`routes/products/redis.tsx`, `components/marketing/plug/`) is a wall with a
socket on it, and the plug that keeps the page running. Each scene is one thing a Redis does, and
you do it there:

| Scene | What you do | What it says |
| --- | --- | --- |
| the wall (`wall.tsx`, `plug.ts`) | write your name, pull the plug, push it back in | what you wrote is still there after a restart |
| the key (`catch.tsx`) | press before it's gone | keys with a lifetime, to the millisecond |
| the board (`board.tsx`) | click your way up | sorted sets |
| the clock (`second.tsx`) | drag it back and copy that second | a copy from any second |
| the line (`line.tsx`) | switch the address | your client stays; what's kept, sleep, REST, replicas |
| the end (`end.tsx`) | | how to start |

- It's a model in the browser (`keys.ts`, kept in localStorage), and the page says so.
- The plug is WebGL2 (`gl.ts`) on a cable with its own physics (`plug.ts`). Without WebGL it's drawn
  in CSS.
- While the plug is out, everything but the plug is `inert`.
- It follows the theme with the site's own tokens (`plug.css`). The bots are its colour, and red is only
  the small mark on what's being written or running out. Every class starts with `rd-`.
- On black the lamp lights the plaster round the socket (`ROOM` in `gl.ts`), because a shadow has to fall
  on something. On light mode's wall there are only the shadows. With the plug out it's dark in both.

## The storage page

`/products/storage` (`routes/products/storage.tsx`, `components/marketing/storage-page/`) is a desk
full of files with a bin on it. Each part is one thing roll does with files, and you do it there:

| Part | What you do | What it says |
| --- | --- | --- |
| the desk (`hero.tsx`, `desk.ts`) | throw a file, or everything, in the bin | what's deleted is kept for seven days |
| the portrait (`over.tsx`, `portrait.ts`) | draw on Kit, then pick an older one | what's saved over is kept too |
| the week (`days.tsx`, `week.ts`) | fold today back to an older day | the trash day by day, and what's older is gone |
| the tracing sheet (`tracing.tsx`, `branch.ts`) | change files on it, then slide it away | a branch leaves the bucket as it was |
| the tools (`tools.tsx`) | pick your S3 tool | only the address changes |

- It follows the site's theme and is drawn in the site's own colours: the desk, the days and the
  tracing sheet are its greys, which the canvases read from the page (`lookOf` in `stage.ts`). The
  colour is the files' own pictures and the two bots. Few files lie on the first screen, and none on
  the headline. Every class starts with `st-`.
- Every file is drawn in code (`photos.ts`, `documents.ts`), with no image files. The bots are the
  app's own heads, through `../building/head.ts` and `live-bot.tsx`.
- `stage.ts` is what the four canvases share: built when near, run by `../building/ticker.ts` only on
  screen, played once if nobody touches it, and a still picture under reduced motion.
- Every file on the desk is also a real button, so the keyboard and a screen reader get all of it.
- The days, the commands and the S3 address are roll's own: when `recover_days`' default or the
  hosted address changes, change them here.

## The tasks page

`/products/tasks` (`routes/products/tasks.tsx`, `components/marketing/tasks-day/`) is one day on a
small planet, from midnight to midnight, which goes by as the page scrolls. What roll tasks does
happens at its hour:

| Hour | What you do | What it says |
| --- | --- | --- |
| 02:00 (`scenes/tidy.ts`) | make a mess | a schedule |
| 09:00 (`scenes/paper.ts`) | send another paper | time zones, and clock changes |
| 13:07 (`scenes/stairs.ts`) | take a step away, put it back | steps, retries, and what is set aside |
| 15:30 (`scenes/line.ts`) | send ten more | a queue's limit |
| 18:00 (`scenes/nap.ts`) | tear off a day | waiting for days in the middle of a job |
| any (`scenes/own.ts`) | type "every weekday at 7" | your own job, and its command |

- How far the page is scrolled is the only truth (`world.ts`, `KEYS`): playing, dragging the sun and
  turning the planet all scroll the window. `day.ts` runs it on the Agents page's `ticker.ts`.
- `job.ts` reads the sentence. It answers nothing rather than a wrong schedule.
- The same day is written down under it as commands and code (`written.tsx`).
- The day is dark in both themes, or midnight wouldn't be: its sky goes from black at night to a dark
  grey at noon and back, and the sun and the moon say the hour. Its greys are in `colours.ts`; the bots
  are the colour, with a small mark where something says something (a finished step, a failed one, the
  barrier, the door's knob). The header is white over it (`DayHeader`), and what's written under the
  day follows the theme. Every class starts with `td-`.
- It plays once by itself if nobody touches it. Under reduced motion each scene shows how it ends.

## The plain product pages

Nine pages (`components/marketing/plain/`) are the landing page's kind
of page: a line in the middle of a sure first screen, the bots at work under it, the real dashboard,
something big to play with, and an end as big as the start. They're put together from `kit.tsx`:

| Piece | What it is |
| --- | --- |
| `PlainPage` | the root; `colour` is the page's one colour (`--pl-kind`: a kind's, or a bot's where the kind is grey) |
| `Opening` | the first screen, with the page's own scene under it and `note` for what somebody has to know first |
| `Part` | a section: its heading left, in the middle, or left with a big number on its right (`aside`) |
| `Look` | the dashboard's picture with the tour's camera |
| `Logos` | a row of things to pick from by their logo |
| `Ending` | the last word, with `Heads` (the bots coming up from below) or anything else along the bottom |

A page never takes all of them in the same order. The first screen is about that product and nothing
else, and each page has things to do that no other has:

| Page | What's on it | What you do |
| --- | --- | --- |
| Postgres | copies on the real table (`loose.tsx`), a week with a dot for every order (`week.tsx`, `wall.ts`), the connection (`connect.tsx`) | let a bot loose on its copy, drag back past a mistake, run your own code, which wakes the database |
| Apps | every version of a website (`versions.tsx`), the folder (`folder.tsx`), the traffic (`traffic.tsx`, `walk.ts`), a name (`name.tsx`) | put an older version back, pick what's in the folder and run `roll up`, draw a week and see its cost |
| NoSQL | a table to the horizon (`endless.tsx`, `floor.ts`), the drawers (`keys.tsx`, `drawers.ts`), what you know (`known.tsx`), an empty table (`start.tsx`) | pour a million rows on yours and find it, choose what rows are kept by and see what's read |
| Search | a box over a shop (`shop.tsx`, `engine.ts`, `things.tsx`), a podium (`podium.tsx`), a word it learns (`teach.tsx`), a box over roll's products (`anything.tsx`) | type with mistakes, choose what comes first, teach it a word |
| Streams | a river of events with a bot at each place | stop a bot and start it again, replay a chess game from any move, send a message |
| Queues | parcels on a belt | send a bot home in the middle of a job, pick a way in and a way out, fix the code for a parcel that failed |
| Previews | a cinema's website, twice | slide from the live site to the change, fill the hall, leave notes on a ticket, sign off to open the curtain |
| Access & MCP | a corridor of doors | pick how far agents get, answer one at the peephole, find a tool by a wish, remove an agent |
| Gateway | plans as batteries (`plans.tsx`, `supply.ts`), two reels (`mix.tsx`), a pass (`pass.tsx`), your own plans (`yours.tsx`) | drain a plan and the next takes over, mix a tool and a model, take a pass back |

Streams and Queues are told apart on purpose: a stream keeps everything and each reader has its own place
in it, a job in a queue goes to one worker and is gone when it's done.

- They only say what somebody gets on roll.sh today (Postgres' `status` goes with `ROLL_PG_TRIAL`). The price of
  an hour is `APP_HOUR`, the free allowance `APPS_FREE_USD` (the stack's `AppsAccountUsd`). A wake takes
  21 to 26 seconds there, so the page says about 25: change it when that does.
- What `folder.tsx` shows is what `crates/apps-build` detects. Never write one from memory.
- A scene plays once by itself if nobody touches it (`secrets-page/script.ts`) and moves only on screen
  (`building/ticker.ts`). Under reduced motion the week and the website are shown put right.
- Every class starts with `pl-` (`plain.css`; a page's own are in its folder). The gelato shop's website is black and white with the
  theme, and the ice cream is its only colour: Friday's version is a mistake by its size and its
  turns. The week people draw is grey, and lit where the bot walks.

## Screenshots and the tour

- `apps/dashboard/scripts/marketing-shots` renders the real app at 1360×850 (3×) against made-up
  data (Playwright answers every request to rolld from `fixtures.mjs`) and writes
  `src/assets/marketing/dash-<name>.webp`, imported through Vite (never `public/`: every file there
  is a reserved owner name). Never draw a mock of a dashboard page. Run it again after a page it
  covers changes, and stop its server afterwards.
- They show one account (`account.mjs`): Ada in the org Acme, its people and bots, and what its
  things did and cost. It should look like a month of a real, healthy shop, so numbers that show in
  two places agree. The browser's clock stands still at `NOW` and motion is reduced: no picture
  catches a count between two digits.
- `shots.mjs probe <path>` renders any page and lists what it asked for that nothing answers. An
  "unmatched" line after a render is a part of the page that may say it couldn't be read: look.
- `components/marketing/shots.ts` lists them, one for each product page that shows its page of the
  dashboard. Each has its label and its `beats`: the stops of the tour on that page. A beat is a title, a sentence, and a `focus`, the rectangle it looks at
  in the render's own pixels (`[x, y, width, height]` of 1360×850). The first beat has no focus:
  the whole page. After re-rendering a page whose layout moved, measure its rectangles again.
- `Tour` (`components/marketing/shot.tsx`) shows a page at a time and points at each beat's part:
  an accent ring around it, the rest of the page dimmed but still there, and the beat's words in a
  callout pinned beside the part. It never zooms in on a part: a part without its page around it
  doesn't say what it is.
  - `camera()` keeps the page whole, fitted to the width, and only moves it up or down to bring the
    part in. A window too narrow to show the dashboard at half its own size (a phone) moves in that
    far and no further, which is why the renders are 3×. Never past the picture's edge.
  - `pin()` puts the callout beside the part (right, left, above, below: the first with room), and
    where nothing has room, where it covers the least of the part. Below 560px it sits under the
    picture.
  - A beat's `focus` holds everything its sentence names.
  - It goes on by itself while on screen and while the callout isn't hovered or focused. The tabs
    pick a page, the callout's bars a stop. Under reduced motion nothing moves by itself and the
    camera cuts.
  - The tour fetches the next page’s picture as needed.
  - With one page (a product's own) there are no tabs. With several, the tabs sit on the left
    over the frame and a link into the dashboard on the right (from `lg`).

## Backdrops

`DitherScape` is in theme inks (`inksOf`), reacting to the pointer like `DotField`, paused
offscreen, drawn once under reduced motion, and following the shared mark state:

- `DitherScape` (`dither-scape.tsx`) draws the hills behind the demo and the rising Horizon
  below the closing invitation. It compares the brightness of each 2px cell with a 4×4 Bayer
  matrix and draws the result as dots. Horizon uses the brand’s `horizonBands()` geometry.

Keep a backdrop behind or below the words and the screenshots, never under dense text.

## Below the home page’s demo

- `#products` (`home/grid.tsx`, `home/cards/`) has a card for every product, with a picture that says what it's
  for. The cards go out to the screen's edges (`WIDE`), the words stay on the page's column (`WRAP`), and a card's
  edge lights up near the pointer.
- `#previews` (`home/preview.tsx`) is a pull request's preview open in a browser, with the bot that's
  changing it beside it. The visitor picks what to ask (`ASKS`), Juno works on the branch, and the
  page changes when it pushes. It asks by itself until someone clicks, then waits for them. The page
  is a picture for each set of asks done, with roll's own toolbar over it until it lands, both taken
  by `scripts/marketing-shots/previews.mjs`; run that again after changing the asks or the toolbar.
  The other bots look over the top of the windows, in front of `DitherShore` (`dither-shore.tsx`):
  a shore in the hills' dots, twice as big and in the accent. It's a band that thins out to nothing,
  never a background for the whole section, and each push sends a ripple over it.
- `#how` (`home/night.tsx`) is a night in which the shop breaks: six bots asleep at the edges of the screen
  wake when they have something to do, and the morning waits for a person's yes. What each beat says is how it
  works (its comment names the docs). The bots are `BOTS` in `bots.ts`, heads only (no laptops).
- `#pricing` (`home/price.tsx`) is a month of the shop as a till receipt. It starts with a 40-hour workweek. Only
  running hours are charged, since sleep is free for the rest of a 730-hour month. Plan fees and credits are separate.
  The bot on the receipt is awake for the share of the month the slider says.
- `#ci` (`ci-price.tsx`) is what a month of CI costs here and elsewhere, as rows of blocks
  across the screen (`cost-rows.tsx`). The bills are `ci-bills.ts`: everybody on the plan that's cheapest for
  that month, free minutes taken off, and what's only for starting jobs outlined. The large price is roll's own
  checks, which skip jobs: it says "Coming soon" until customers have them, and never stands without the grey one
  beside it, a GitHub workflow moved to roll as it is, with every job running. A block is what the month costs
  on roll, or a few times that, so the rows are at true scale for any number of changes. Nobody may take another company's price for roll's: theirs is grey and always beside its name, and
  roll's is the only one in the accent, and large. Read the list prices again before changing their date.
  Under it is why (`ci-jobs.tsx`): the jobs of an example shop on a clock, with one's log. Pick what changed,
  and only the jobs that could break run. It goes from change to change by itself until somebody picks. The 17
  and 57 minutes are measured (`docs/code/ci-next.md`); the shop is made up. Every class starts with `ck-`.
- The end (`home/end.tsx`) is a box to write a wish in, which becomes the line to give an agent (`askFor`). Until
  somebody types, it shows ideas one after another.
- The edges of the screen are the bots': `Peek` (`peek.tsx`) leans one in beside a section on a wide screen.

Every grid starts from `grid-cols-[minmax(0,1fr)]`, so a wide child (a canvas, a command line)
can't push a section past a phone's width.
