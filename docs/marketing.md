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
- The home page has six sections. The deployment demo leads into the product grid, bots at
  work, a preview you change by asking a bot, the sandbox calculator and a closing invitation.
- `/products`: the catalogue. A directory of every product, then a section per family with the
  same cards (see "The product pages").
- A product page: seven sections, each with its own composition (see "The product pages"). Agents,
  Code, Secrets, Redis, Storage and Tasks have pages of their own, each with a section below.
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
    dashboard has for them (`menus/mark.tsx`). The door you're at opens wide: it shows the bento's drawing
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

`StageHero` in `components/marketing/stage-hero.tsx` is one headline, one sentence and the real
dashboard on autopilot. Pip, Nova and Kit, the bots in that dashboard's sidebar, sit on its top
edge. Each bot is in its own sandbox with its size and hourly price on the front. The boxes come up one
after another on load. When the shop goes idle, the bots sleep and
the price drops to free.

The boxes lead with the hourly rate, since a month's price alone reads as rent. On a wide screen they
add what a month costs if it runs 24/7. The calculator also has presets for a 40-hour workweek
and a month asleep.

Don't say all of roll runs on AWS: the sandboxes run on roll's own fleet.

`SCENES` in `deploy-demo.tsx` holds the steps. The pictures are the dashboard rendered by
`scripts/marketing-shots/deploy.mjs` (`shots.mjs deploy`, or `deploy dark-3` for one), the same shop
as the product pages'. After rendering, check each step's `cursor` and `focus` (what a phone looks
at) against its picture. The demo pauses with its button, offscreen or in a
hidden tab. With reduced motion it shows the live shop.

"Set up with AI" copies `AGENT_PROMPT` (`lib/marketing.ts`), one sentence for a coding agent. The page
it names, `public/SKILL.md`, has the steps, sign-up included ([accounts.md](accounts.md#signing-up-from-an-agent)).

The calculator, at `#pricing`, uses `SANDBOX_RATE` for roll and the published
compute rates for E2B and Daytona. Verify those prices before changing their date.
Sleep is free there because the sandbox's 8 GB is within every plan's free sleeping disk
(`ASLEEP_FREE_GB` in `lib/marketing.ts`, the plans' `asleep_free_gb`): keep the amounts next to
the claim, and change both together.

The hero uses the `valley` setting of `DitherScape` to frame the bots with hills.

Around the words float the logos of subscriptions people can bring (`PLANS`), in their own colours
(`--logo-*`), some of those the model gateway signs in to (`docs/code/gateway.md`, "Subscriptions").

The hills come with the page as a still (`.stage-land`, 6 KB, preloaded) until their canvas has drawn
its first frame. After changing `DitherScape`'s valley, make it again with
`apps/dashboard/scripts/marketing-shots/land.mjs`.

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

## The bento grid

`Bento` (`components/marketing/bento.tsx`) lays products out four columns wide (two below `xl`). An
item is a product's slug; `*slug` makes its card two columns wide. `columns={3}` is for a grid that
shares its row with something else (the catalogue's family rail).

- A card is the icon and name, one sentence (`what` bright, `insteadOf` muted) and the product's
  drawing. A wide card adds `compat` and its first three features, with the drawing on the right.
- On a phone the narrow cards sit two to a row without their drawings.
- A new product needs a drawing in `ART`; without one it still gets its card.

### Drawings

`components/marketing/art/` has one drawing per product, grouped by family, built from `kit.tsx`:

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

A product's own page shows the same idea on a bigger sheet: `art/hero.tsx` maps each slug to a
560×400 drawing (`HERO`; `hero-data.tsx`, `hero-messaging.tsx`, `hero-build.tsx`,
`hero-platform.tsx`). The rules are the card drawings', plus:

- It's the card's picture with room to say more, not a second idea: Postgres is still branches on
  a time axis, now with each branch's compute and the wake.
- Every label is true of roll. A number comes from the product's `facts` (`awake in 0.66 s`,
  `resumes in 13 ms`), a hostname from the docs (`web-pr1240-shop.preview.roll.site`), a command
  from the CLI.
- A wire never crosses a label: start it past the text, or route it round.
- A new product needs an entry in `HERO`; without one its page shows the card drawing.

## The product pages

Agents, Code, Secrets, Redis and Storage have a page of their own, and Postgres and Apps are built
from the plain pages' kit (both below). Every other `/products/<slug>` is
`routes/products/$product.tsx`: the sections in `components/marketing/product-page.tsx`, in this order. No two in a row share a composition, and
each has one picture.

| Section | Composition | Picture |
| --- | --- | --- |
| `ProductHero` | words on the left, a framed stage on the right | the product's hero drawing, `compat` in the stage's footer |
| `ProductFacts` | three numbers across, split by hairlines | bars to scale under a fact with `against` |
| `ProductConnect` | a definition list beside a tabbed code panel | the code |
| `ProductDashboard` | centred heading over the full width | the real render, with the tour's camera |
| `ProductDemo` | a `bg-panel` band | the product's demo in a `Scene` |
| `ProductFeatures` | the heading pins on the left, a 2×2 grid on the right | each feature's icon |
| `ProductStart` | words beside a terminal | the product's terminal, typed |

- No page ends with cards of other products (the owner's request): the header's menu and the footer have them all.
- The hero's headline is the product's `tagline`; its name sits over it with its icon. On a phone
  the stage shows the card drawing instead, whose labels are still readable at that width.
- `ProductFacts` counts each number up once. A fact with `against` draws both sides in one unit
  (`Versus`), named as the benchmark's doc names them; `factsNote` says where it was measured.
- `ProductConnect` is the compatibility story: `headline` in one line, then what it speaks, what
  connects and what it replaces, beside `CodePanel` (`code-panel.tsx`).
  - The snippets are `lib/marketing-connect.ts` (`SNIPPETS`, two or three a product): the CLI, then
    the clients people already have. Each is taken from a README or a doc named in the comment
    over it. Never write one from memory: a flag that doesn't exist is worse than no snippet.
  - The panel tints with the tokens only (comments, strings, keywords), and keeps a minimum
    height so a short tab doesn't move the page.
- `ProductDashboard` and `ProductDemo` appear only for a product that has a render (`shotFor`) or
  a demo (`visual`).
- `ProductFeatures` numbers the four `features`, each with its `icon`, and says what isn't there
  yet (`status`) beside them, not in small print at the bottom.

`/products` (`routes/products/index.tsx`, `components/marketing/catalogue.tsx`):

- The hero is centred over `HorizonScape` without its sun, the skyline under the install line.
- `Directory` overlaps it: one frame, a column per family, every product with its icon, name and
  `compat`. It's the whole catalogue on one screen, and each family's heading jumps to its section.
- `Families` is a section per family: a rail that pins on the left (its number, name, `lede` and
  the four families as a contents list) and the family's cards in a three-column `Bento` on the
  right. Which cards are wide is `LAYOUT` there.
- It closes on the install line.

A product in `lib/marketing.ts` has, beside what the cards use: `headline`, `facts` (with
`against` where there's a comparison in the docs), `features` (each with an `icon`), `status`,
`scenes` (the terminal's) and `visual` (which demo).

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

`/products/postgres` and `/products/apps` (`components/marketing/plain/`) are the landing page's kind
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

| Postgres | What you do | Apps | What you do |
| --- | --- | --- | --- |
| three copies on the real table (`loose.tsx`) | let a bot loose on its copy | every version of a website (`versions.tsx`) | put an older one back online |
| the week (`week.tsx`, `wall.ts`: a dot for every order) | drag back past the mistake, restore or copy | the folder (`folder.tsx`) | pick what's in it and run `roll up` |
| the connection (`connect.tsx`) | run your own code, which wakes the database | the traffic (`traffic.tsx`, `walk.ts`) | draw a week and see its month's cost |
| the end | | the end (`name.tsx`) | type your app's name |

- They only say what somebody gets on roll.sh today. Postgres' `status` (`lib/marketing.ts`) says
  under the buttons that it isn't open yet: delete that line when `ROLL_PG_TRIAL` goes. The price of
  an hour is `APP_HOUR`, the free allowance `APPS_FREE_USD` (the stack's `AppsAccountUsd`). A wake takes
  21 to 26 seconds there, so the page says about 25: change it when that does.
- What `folder.tsx` shows is what `crates/apps-build` detects. Never write one from memory.
- A scene plays once by itself if nobody touches it (`secrets-page/script.ts`) and moves only on screen
  (`building/ticker.ts`). Under reduced motion the week and the website are shown put right.
- Every class starts with `pl-` (`plain.css`). The gelato shop's website is black and white with the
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

The first two are in theme inks (`inksOf`), both reacting to the pointer like `DotField`, paused
offscreen, drawn once under reduced motion, and following the shared mark state:

- `HorizonScape` (`horizon-scape.tsx`): the dotted horizon behind the heroes: the skyline a fraction
  of the height (`horizon`), and Horizon's three bands in dots as a sun in the middle (`sun`).
- `DitherScape` (`dither-scape.tsx`) draws the hills behind the demo and the rising Horizon
  below the closing invitation. It compares the brightness of each 2px cell with a 4×4 Bayer
  matrix and draws the result as dots. Horizon uses the brand’s `horizonBands()` geometry.

Keep a backdrop behind or below the words and the screenshots, never under dense text.

## Below the home page’s demo

- `#products` starts with app hosting and shows the full catalogue. The card icons and drawing
  highlights share family colours from `globals.css`. The first deploy and resume timings are
  medians from the shared host measurements in `docs/apps/README.md`.
- `#how` (`crew-sides.tsx`) is one line of text with six bots leaning in from both edges of the
  screen, each with one bubble: its job title and what it's doing now. No stages, numbers or names: it has
  to be understood at a glance. Their jobs are code and operations, and only what a bot can do
  (docs/code/bots.md §5.12). The bots are `BOTS` in `bots.ts`, with heads the hero doesn’t use, and
  heads only (no laptops).
- Each section sets its heading its own way: beside the text (`#products`), in the middle of the
  bots (`#how`), stacked over the windows (`#previews`), beside the panel (`#pricing`).
- The edges of the screen are the bots': `Peek` leans one in beside a section on a wide screen.
- `#previews` (`preview-chat.tsx`) is a pull request's preview open in a browser, with the bot that's
  changing it beside it. The visitor picks what to ask (`ASKS`), Juno works on the branch, and the
  page changes when it pushes. It asks by itself until someone clicks, then waits for them. The page
  is a picture for each set of asks done, with roll's own toolbar over it until it lands, both taken
  by `scripts/marketing-shots/previews.mjs`; run that again after changing the asks or the toolbar.
  The other bots look over the top of the windows, in front of `DitherShore` (`dither-shore.tsx`):
  a shore in the hills' dots, twice as big and in the accent. It's a band that thins out to nothing,
  never a background for the whole section, and each push sends a ripple over it.
- `#pricing` starts with a 40-hour workweek. The estimate charges running hours only, since sleep is free for the
  remainder of a 730-hour month. Plan fees and credits are separate. The bot at its edge works for
  the share of a month the slider says, and sleeps the rest.
- The closing section offers the dashboard and the CLI install command above the landscape.

`scene.tsx` has what the demos share: `Scene` (the frame a demo sits in, cut into panes by its own
hairlines), `Versus`, `Halftone` (the bento's `Dither` for bars and fills), `Steps` and `NOTE`.
Every grid starts from `grid-cols-[minmax(0,1fr)]`, so a wide child (a canvas, a command line)
can't push a section past a phone's width.

## Demos

`branch-timeline` and `stream-flow` follow AGENTS.md's motion rules: canvas or SVG, paused
offscreen, a still frame under reduced motion. Each product page frames its demo in “Try it”.

- `branch-timeline`: what can branch and how, main's history with branches forking from where it
  was clicked, and the real CLI command for the newest branch (`cmd` on each kind follows
  `roll-cli`'s flags: Postgres takes `--at` as RFC 3339).
- `stream-flow`: producers, six partitions, sealed segments tiering to object storage and a
  consumer group. Framed (a product page), its `Steps` light one part at a time.
- `scale-sim` (the apps page): requests a second over four instance lanes, the wake from zero
  marked with its measured time, and what it bills beside a server that never sleeps.
