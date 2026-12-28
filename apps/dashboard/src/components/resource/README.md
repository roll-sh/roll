# The page of an opened card

A click on a card of the canvas opens its page over the canvas. The frame is here and is the same for
every kind: the places in the dashboard's sidebar, the top row, the address, ⌘K and keys, opening and closing, what's shown while something
loads or can't. A kind brings its places and what's in them.

## Adding a kind

1. `<kind>/places.ts` exports `places: readonly Place[]`. It's in the first load, so only names and
   icons (every place has one). The first is the overview; `more: true` puts one in the second group.
2. `<kind>/page.tsx` exports `{ Page, before? } satisfies KindPage` by default. `Page` gets
   `{ card, project, can }` and answers with one `<ResourcePage places={{ overview: …, … }} />`.
3. One line in `page.ts` (`loads`) and one in `places.ts` (`all`).

From then on the card opens the page in development and the panel beside the canvas everywhere else. A
kind goes in `ready` (`page.ts`) once its page does everything that panel and the old page did. Then the
old page is deleted.

`postgres/` is the one to read first.

## Rules

- **The sidebar holds the places** (`side.tsx`): it slides from everywhere there is to go to the opened
  card's places, with the way back above them (`workspace/side-slide.tsx`, `side-places.tsx`). The top row says what's open and
  how it does, and holds what can be done. Where the sidebar is away (a phone, hidden in the desktop app)
  the places are tabs in the top row, and those with `more` under "…".
- **The first frame waits for nothing.** `card` has the name, the state and the size. `useKnown` has
  what was heard last time and asks again behind it. Put it in `<Heard>`, which draws loading, no
  permission, offline and failed with "Try again".
- **`before(ref)`** asks ahead (`ahead`) for what the overview shows. It runs when somebody points at
  the card, or when nothing else happens, for many cards. Never what wakes the resource, opens what's
  stored in it, or is written in an audit log.
- **Reads start beside each other, never one after another.** A link to a page draws its frame on the server
  (`coming.tsx`), loads the page's code and runs `before` while the project is still being read, all of it at
  once. The page is drawn when the project is known, and the rest of the canvas comes later. So:
  - Everything the first screen needs is in `before`, by the card's `ref`, and by what its address says (`asked`,
    only there when an address opens the page). The `useKnown` of
    the same path finds the answer or waits for the one on its way; it doesn't ask twice.
  - The paths it asks are in `lib/first-asks.ts` too, for whoever asks before the page's code is here: the HTML of
    its address, and a press on its card. Change both together (first-asks.test.tsx).
  - Ask for a second thing only when its address really needs the first answer. Then ask for it in `before`
    too, where the first answer arrives. Often the page's address has a name the server takes as well as the
    id: `numbersSoon` asks by that, and hands the answer over once the id is known (`postgres/data.ts`).
  - A question that names a number ("52 clients are closed") asks `nowOf(of, series)` first. It answers
    null after 600 ms or when nobody knows: then say it in words, never as a 0. Name a series that's read in the same
    moments as its third word where the thing may have none of it at all, as a database without a pooler.
  - `<Heard>` goes around the part that needs an answer, not around the whole page. Two of them inside each
    other wait for the slower one, though both were asked at once.
  - `card` may know only its `ref` in that first moment: its name is empty. Give `ResourcePage` `name` and `sub`
    from your own answer, which is there first and is newer. Never show an id because a name isn't known yet.
  - `waiting={<Outline />}` on the overview's `<Heard>` keeps the shape the frame had.
- **A change shows at once.** `setKnown` puts it there, `saving(path, run)` sends it: what's asked for in the
  meantime may not know of it, and isn't shown over it. Then `again()`.
- **Nothing stored and no password goes through `lib/known.ts`.** Rows, values, messages and files live
  in the component that shows them, asked for by a click. An answer that also has a password is read
  without it (`postgres/data.ts`), and the password is asked for when somebody copies it
  (`copySecret`).
- **The card, the project and who may what** come from `useOpenCard()` in `open.ts`. It's a file of its own:
  made again with a component's file, an open page would lose its card in development.
- **`can`** says what to leave out: `change`, `manage`, and `contents` (open what's stored), which is
  apart from the other two. It's what rolld said for this person (`GET …/projects/{id}/can`), and never a yes
  on a guess: until it has said, only an admin has any. rolld decides again when something is done, so a
  refusal still has to read well. On its own it's what holds in every environment. A page with environments
  asks `can.in(environment)` with the one it really shows, never the one the address names, and gives
  `ResourcePage` the same `environment`. `can.anywhere` is for a button that asks for the environment after.
  `can.ask` has what they may not but can ask for: `<AskAdmins environment={…} />` offers that by itself. A
  repository's is always a yes, because roll code decides: ask that.
- **The address holds what's on screen**: `place`, `branch`, `env`, `metric`, `range`, `to` (when the
  window ended), `at` (the moment it's about), `note`, `item`, and a kind's own words. `usePageAddress()`
  reads (`asked`) and changes it (`go({ range: "7d" })`, `null` leaves one out). Defaults are left out.
  Going to another place keeps `branch`, `env`, `range`, `to`, `at` and `note`. Never put something stored in it, and never open contents because of it.
- **A link to a card** is `cardHref(project, card, asked)` or, when the project isn't known, `openHref(card, asked)`
  (`/dashboard/open/<kind>/<ref>`, address.ts), never written by hand. That address opens anything: in the
  canvas it's on (`whereIs`, where.ts), or by itself when it's in no project. Its `branch` may be a name or an id
  (`asksFor`). A page by itself has `project.id === ""`: ask nothing of a project then, and offer nothing that needs one.
- **A place that was opened stays as it was left**, with what was typed in it. Don't clear it when
  somebody goes away, and don't ask "leave without saving?".
- **Actions are said once**, in `actions`: "…", ⌘K and the one-letter key read the same list. `a` and
  `g` are taken, and 1 to 9 go to the places.
- **`needs: "change"`** (or `manage`, `contents`) on a place or an action, and `mainNeeds` for `main`, say
  which right they take. The frame leaves them out of the top row, "…", ⌘K and the keys for whoever hasn't
  got it. The address of such a place says who can open it. Outside the page `placesOf(kind, can)` is the list.
  A button of your own inside a place asks `can` itself.
- **A question before something is done** is `confirmAction`, from a form that floats (`PopoverPopup`) too: the
  question lies over it, and the form is as it was when the answer is no. It says what's lost as far as it's known: about how much was
  written since (`countedSince`), who uses it by name, who is cut off (`nowOf`). All of it is asked at once, in 600 ms at most
  (`inHand`), and what nobody knows is left out, never a 0. A name is typed (`word`) where a whole resource goes, and where
  something protected is changed, as Postgres's main branch when it's restored. Any other branch asks once.
- **`main`** is the page's own button. It stays in the top row on a phone.
- **A place under "…" has its name over it**, because no tab is marked there: the frame writes it as the page's
  `<h1>` (`named.tsx`). What it takes from a kind is under "A place under …" below.
- **`href`** on a place leads to a page of its own (`href: (ref) => "/" + ref`): a real link, in ⌘K and on
  its number like the others. Back returns to the opened card. A repository's own pages (`/acme/shop/changes`)
  opened from a project stand beside the same places, under the same top row (`repo/frame.tsx`). A cookie
  of the browser session remembers the project (`lib/repo-in-project.ts`), so a reload is drawn right on
  the server. What's opened from its public front page is public too; Back from there is the dashboard again.
- **`beside`** is a column next to whichever place is open: `beside={open && <Beside title="…" close={…}>…</Beside>}`.
  The place gets narrower and lays itself out again, so size what's in it by its container (`@container rb`,
  `cqw`), never by the window. On a phone the column has the whole place. Escape closes it first. The same
  `<Beside>` works inside a place, next to a part that's in a flex row.
- **`notice`** stands over every place, as `<Lost>` does. **`logo`** is for a page that knows its mark better
  than its card; the card's stays until then.
- **What a page and the project offer** both go to ⌘K, the `?` list and the keys (`offer("page" | "project", …)`,
  lib/opened.ts). The frame says the page's. Where both want a letter it's the page's.
- **Escape and keys belong to what's on top.** A dialog, a menu or a field has them first (`keyTaken`,
  lib/opened.ts). A question you draw into the page itself takes its own Escape and stops it there. In a
  field, Escape puts back what was there (yours, with `preventDefault`), the next one leaves the field
  (the frame's), and the one after closes what's open.
- **An address that names what isn't here says so** in one line: the frame does it for a card and a place,
  a page for what's its own, as a branch (`<Lost clear={…}>`). The same words whether it's gone, never was,
  or isn't for this person.
- `<UsedBy />` says which apps use what's open, each a link: "api and web use it", or what `one` and `all` say instead ("web has its address"). `<WhoCan />` in Settings says which
  people can open what's stored (`right="change"` who can change it; `environment={env.name}` for a kind that has
  them, without which it isn't about any), `<AppsThatCan />` which apps, and `<KeysThatCan />` which keys and agents (it says so
  when it can't see them all; a key somebody else has in the project has no name). Every kind that stores something has the three.
  `<SizeRange />` sets the smallest and the largest size something may have. Return a promise from its `onChange`
  to ask first, where a size can close connections or lose something: it stays where it was put until then.
- **What breaks stays by itself** (`<Apart>`): a place or a page that throws says so where it is, with another try,
  and the canvas and every other page go on. Don't catch it yourself.
- **A change takes as long as it takes** (doing.tsx). Only what a page reads by itself is given up after 15
  seconds (lib/in-time.ts). `<Still>` says from then on that it still goes on, and for how long; offer to stop it only where
  the server really can. When its answer is lost (`NoAnswer`) nobody knows whether it happened: say that and offer a look at what's
  there, never the same change again. `useKept`, `wrong` and `refusal` do it by themselves; an error you put in better words
  goes through `reworded`, which leaves that one alone.
- **A list that's saved whole** (lib/only-mine.ts) goes through `saveMine`: somebody else may have changed it since the page
  read it. It reads right before, changes that, and hands over the way back, which takes back only this change. Say what an
  entry is called (`key`) where entries can be changed: when somebody else changed the same one, nothing is saved and it says
  so. `read` hands over the version where the server has one (`If-Match`), and `write` sends it.
- Settings are built from `settings.tsx`. `useKept().save` shows a change at once and says so when it
  wasn't saved: in the notice, or with `refused` and `<Refused>` under the control that went back. `DeleteForGood` takes `back="7 days"` where a deleted one can be brought back. A section's
  `id` is its link, `?place=settings&item=<id>`: point at it with `go({ place: "settings", item: "network" })`.
  `<Setting id="password">` is a row with a link of its own, `item=who.password`: it's brought into sight and its button has the focus. Nothing opens
  by itself, and where the row isn't there it's a link to the section.
  The section somebody came to, pressed or typed in is marked in the list until they scroll on.
  What went wrong with something says `role="alert"` where it stands: the page then brings it into sight, over the notice.
- **What's refused comes back to where it was typed.** A name in `<AddLine>` that `useKept().save` (or `useNoticed`) couldn't save is in its
  field again, with why under it: `add` only has to call `save` right away, and answers `false` after a no to what it asked. A control of your own does it with `heard(hear, run)` (heard.ts).
- **The focus never falls to the page.** The shell has it (components/agents/focus-rescue.ts): what's taken away gives it to the
  next one of its kind, also after a question, and what's off while it works has it back after. A panel beside a place (`<Beside>`) gives it back to what opened it.
- **A button that isn't its form's own says `type="button"`**, also in a part that has no form itself, as somebody will put it
  in one. Without it a press on "More" sends the form. `<Button>` and what's in `settings.tsx` and `values.tsx` say it already.
- Names with values (a secret, a service's variable) are built from `values.tsx`, their list and its bars from `values-list.css`. Every value on screen comes
  from `useShown()`: one at a time, covered again after twenty seconds, or when the window or the tab is left. The one exception is
  "Show all in …" on a service (`useAll`, service/vars.ts): every value of one environment, until "Hide them", a save, another
  environment, or the tab, the place or the page is left. Only the window losing the focus doesn't cover them. What shows one
  by itself, as a password in an address, says `useCovered(shown, hide)` (covered.ts). A key or password that was just made and
  is shown once is `useShownOnce("the new key")` (here.ts): gone when its part is left, also when the answer comes later. `Typed` is covered while somebody types,
  and `plain` only for a reference to another value. `pasted.ts` reads a pasted `.env` or a file.

## Styles

- **A shared part brings its own styles**: the file that uses a class imports the stylesheet that has it, also when a
  page happens to load it already. Otherwise the part looks right only where somebody was before. A part a second kind
  needs moves up here, with its styles in a file of its own (`copy.tsx` and `copy.css`, `past.tsx` and `past.css`).
- **A kind's stylesheet starts every rule at a class of its own** (`.ls-line > .se-ended`, not `.ls-line > em`). All of
  them stay loaded once a page was open, so a rule on a shared class alone changes every other kind.
- `<CopyButton>` is in `copy.tsx`: `plain` is one without an edge. Switched or left before the value is in, nothing is copied and
  nothing is said: where the button stays while what it copies from is switched (a branch, an environment, a tool), `of` says what
  that is. A part with a `key` needs none. A button of your own does the same with `useCopies` (here.ts), and what's shown with `useStill`. `why(e)` in `why.ts` says in words what a server refused.

## A place under "…"

The frame writes its name in a line over it, at the content's own left edge. That line is the place's first line:
nothing of a bar's kind comes under it.

- **`<PlaceTools of={<BranchMenu />}>…</PlaceTools>`**, anywhere in the place, puts its own buttons and its Find at the
  end of that line. `of` is which branch or environment it shows, right after the name. When they don't fit, on a
  phone, they go under the name; a Find with `flex: 1 1 220px` then has the whole width. In a place with a tab they
  stand where they're written, so a piece that's in both works. `@container rb` holds in the line too.
- **Don't write the name again.** A first group called the same ("Slow commands" in Slow commands) loses its title.
- **`<PlaceTitle><Mark />Postgres</PlaceTitle>`** is the name of one thing opened in it (`item`), or of a form: it takes
  the place's own, which becomes the way back: "Sources / Postgres". `back` when going back is more than closing
  `item`; `through` for the steps between. On a phone it's an arrow. A form has no arrow or heading of its own then.
- An `<h1>` in the place itself takes the line away: there's never two.
- **The left edge** is `var(--pad)`, which the frame sets for every place, with or without a tab. The line over an overview's chart is
  `var(--over)` high, so every kind's chart begins at the same height. Both know the phone. A place that stands in the middle says how wide it is, padding
  included, in `places.ts` (`column: 1080`), and the name stands over it. Settings have theirs.
- Under the line the content starts within 14px. The line has an edge as soon as something is under it: don't draw one.

## The chart and the spend

Every product answers both the same way (docs/numbers.md), so a page only names its numbers:

```tsx
const readings: readonly Reading[] = [
  { key: "commands", name: "Commands", ...as.rate }, // a rate that can be slow: `usePaced` picks sec, min, hour or day (redis/overview.tsx)
  { key: "memory_bytes", name: "Memory", ...as.bytes },
];
const window = useWindow(asked);
const numbers = useNumbers(`/v1/redis/databases/${card.ref}`, window);

<Ranges {...window} pick={…} ahead={…} />
<Chart of={numbers} readings={readings} metric={asked.metric} pick={(metric) => go({ metric }, true)} to={window.to} />
<Spend bill={…} parts={{ compute: "Compute" }} />
```

- `key` is a name in the answer's `series`. One the server doesn't send is left out, and the first it
  does send is the open chart. On a server without the route `Chart` is nothing at all: look at your page
  that way too.
- `from` works a value out of several (CPU as a part of its size). `below` is a second, lower chart under
  every number, as a compute's size.
- `wrong` says beside a number's name what went wrong with it: `{ key, say: (n) => `${n} failed`, counted? }`, with
  ticks under the line where it did. One rule for every page: **red is for what's wrong now** and needs somebody.
  A count over the range (`counted`) is grey.
- `also: { key: "latency_p99_ms", name: "p99" }` draws a second line of the same kind, thinner and quieter, and
  names both with their values where the chart is pointed at. Left out where the server doesn't have it.
- Asleep, not measured, and awake with nothing to measure each look different, and none is drawn as zero. `none: "Not
  measured yet"` on a reading says the last in its own words.
  Where nothing ran for another reason, `rests` says so: `{ from, to?, say: "Down", bad: true }`, without `to`
  while it still is. Keep the same list while nothing in it changed. Words need room in the part they're about and are left
  out where it's too narrow. Only the last `bad` one always has them, beside it if need be.
- `marks` are moments on it: `{ at, label, href?, bad? }`, `at` in unix seconds. `useDeployMarks()` has
  the deploys of the services that use what's open (`useOpenCard().usedBy`).
- A series with a step a day (`step_s: 86400`) says days in UTC. Its line ends with yesterday, and today is a ring with
  "Today $2.10" beside it, so half a day never looks like a fall. Its number says "so far today" ("today" on a phone).
- `useUsual(path, created_at)` is the range to open with: a day, or less where less than that was recorded.
- The longest range is 30 days, which is what `/numbers` has. Where a server keeps 90 in another answer, as a service's
  `/metrics` does, the page asks for them: `useWindow(asked, usual, "90d")` and `<Ranges {...window} most="90d">`.
  Look it up in the product's code first.
- **Nothing waits for the spend**, which can take more than a second. Give `<Spend>` its place right away with
  `bill={undefined}`: it keeps its size, and what it cost fades in. Nothing beside it may move then.
- A `bill` with `metered: false`, and `none`, have no spend: leave the part out.
- `follow` lights the day in the spend that's pointed at in the chart: give both the same ref. `sync` is the
  other way: what's beside the chart points it at a moment.
- `since` is when it was made (unix seconds): the chart begins a little before that. Give it to `<Ranges>` too, which
  then leaves out the ranges that would show no more. What stands under the chart on the same time begins at `begins()`
  (`trace.ts`). `at={window.at}` marks the moment the address is about.
- **A figure beside its line is the line's last step, never the status**: the server puts there what the thing has right
  now, and two requests are always a moment apart. `Chart` does it by itself. `now` on `below` is what the page heard: it
  stands in where the line has no last step, as what's stored while it sleeps, and when it changes the chart asks for
  its line again. `now: "asleep"` says so at once, and the tiles say nothing: their last step is still of the time
  it was awake. A store that sleeps goes on giving what it stores, so its page says `runs={false}` instead.
- **One that runs never has a row of dashes.** Where nothing was measured for a while (`runs`, or a `now` that isn't
  "asleep"), the tiles show the last there is, quietly, with "at 01:25", and the chart says "Not measured" where the line
  ends. One that's new says "No measurement yet".
- **Going back to a moment** is `useMoment({ start, end })` and `<Timeline of={moment}>` (`moment.tsx`): the moment said, typed
  or pasted to the second, or picked on the line of its past (`past.tsx`; `by` is what says best when it was used). The
  page gives the first and the last second it has, puts `moment.gone` in its own sentence ("in the last 42 seconds"),
  and turns its buttons off while `moment.off`. In a form it's `<MomentField>`. Nothing rounds a moment, or moves it to one it
  has: what it can't go back to isn't taken, and the field says why. In a sentence it's `momentAt` (`trace.ts`).
- `postgres/overview.tsx` has all of it.

## SQL: one console and one table browser

`sql/` has both, for every kind with SQL. Never write another. A kind gives them a `SqlHost` (`host.ts`) in
`<SqlHere value={…}>`: how its tables are listed, how a statement runs and its own `Dialect` (`dialect.ts`: what's a
name, a quote and a comment, what only reads, how a value is written). `postgres/sql.tsx` and `serverless/sql.tsx` are
the two there are.

- `run` gets `reads: true` for what only reads by its looks, and the server then has to refuse a change. The looks alone
  decide nothing.
- What a database says no with is a `Refused`: with `what` the console offers the way on, and with `from` it marks the
  right statement of several.
- `look` is made with `useCallback`: rows are read again whenever it's another one.
- `stop`, `Asleep` and a table's `bytes` are left out where a database has none of it.

`serverless/` is the whole page of roll sqlite and roll mysql. What the two do differently is a `Product`
(`product.ts`); a page of theirs has nothing else of its own.

## Flying from the card

The card's name and tile, its big number and its drawing move into the page. The canvas marks them
`data-canvas`, `data-card-key`, `data-card-face`, `data-card-title`, `data-card-number` and
`data-card-drawing`. A page marks where the last two land with `data-page-number` and
`data-page-drawing`. Without them the page only fades in.
