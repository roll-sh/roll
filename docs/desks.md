# Spaces (desks in the code)

The dashboard calls them **Spaces**; the code and this page say desk. A desk is a part of the dashboard to stand in: a name, an icon and what's on it. The sidebar and Home
show the current desk's things only, a swipe on the sidebar goes to the next one, and each desk keeps
where the person was on it. They're made for people in several orgs, who want one thing in front of
them at a time.

A desk isn't a permission and holds nothing. It chooses what to show; the API decides what anyone may
do, on every request (docs/permissions.md). Deleting a desk deletes nothing that was on it.

"Environment" means production or staging inside a project, so that isn't their name. "Workspaces" is the
agents' area, and close to it: say "space", never "workspace", for one of these.

## What's on one

- **Everything of an owner** (`all`): the person's own things or an org's, what's made later too, less
  what was taken off (`not`).
- **Single projects and bots** (`projects`, `bots`), by id, of any owner.

roll makes one desk for the person's own things and one for each org they're in, once each: one that
was deleted isn't made again. The desk of an org they leave goes with it. The person's own (`dsk_…`)
hold whatever they pick. A project or a bot made on one of those is put on it.

What's on one changes at any time, from wherever the thing is:

- a row's menu, "Spaces": every space it's on is checked, and "New space with it"
- a row dragged onto a space's mark (the mark of a new one makes one with it), with Undo
- the desk's own page (`/dashboard/spaces/<id>`), from the mark's menu, the "+" beside the marks or the list of all of them

Each has a name, a picture and a colour if its person picks one: a tint behind its mark. The picture is one of
some ninety icons, any emoji or a picture of theirs (made 96 px square in the browser and kept with the desk), and
else its org's. It's picked in one popup (`desk-looks.tsx`) from the open mark's picture, a mark's menu or the "+" (each
says "Change … icon"), "Icon" on a card in the list of all of them, or "Change icon" in the page's bar. The icons are a chunk of their own (`desk-icons.tsx`), read only by who has one. One nobody named goes by what's on it (`useCalled`). While a new one is empty the sidebar stays on
the desk they came from.

What isn't on the desk isn't in the sidebar, on Home, in the inbox or in Code's repositories. It's still found: ⌘K
searches everything, the top bar counts every request and says whose each is, the inbox says how much waits in the other spaces, and a link to a project opens on a desk
that has it. A desk's mark has a dot while something on it waits for the person.

## Whose things are whose

Where a desk holds everything of one owner, that goes without saying. Anywhere else a project and a bot each wear
their owner's picture and name, in the sidebar and on Home (`ownerOf`, `whoseProject`, `whoseBot`). Home says over its
headline whose it is, with how many people are in it (`home-whose.tsx`); a press opens the org's people.

Every page says which space it's in, first in its top bar (`here.tsx`; a press opens all of them): not for somebody with
one space and no organisation, and not on a space's own page.
A project's bar names its owner only where the space doesn't.

Home, the inbox and Workspaces show what's on the desk unless its person picked whose for one of them (`shows`): any of
the owners, or everybody's (Workspaces: their own or an org's they run), and more than one if they like. Each page is one
row in the sidebar however many there are, and never the same name twice. At the row's end is whose it is (`whose.tsx`): the
one owner's name, or a mark for each, the open one with its name and a dot on one where something waits. A mark goes to that
owner's (`/dashboard?of=org_1`; the first has the plain address, and the row's own name goes to it). The arrows, or the
open mark, tick whose there are (`whose-menu.tsx`), in the order they're ticked; one always stays. The desk's own page
has the same as chips. Only that page changes: the sidebar's lists, the app's context and where a new project goes stay the desk's. A page of that kind stands in `Showing`
(`showing.tsx`), under which `useDesk` is what the page shows and `useSpace` the desk itself; what stands around the page
(`WholeSpace`) is the desk's. Somebody in no organisation sees none of it.

- **The inbox** shows the desk's own: a repository is where its owner is, or where a project that holds it is
  (`lib/on-space.ts`). A line over the list says so, with how many more wait elsewhere, and a press shows all of them,
  each with its owner's mark, which is the same choice as "Everything" in the sidebar. "Mark all read" marks only what's shown. The sidebar's
  count is the desk's too, from the newest hundred unread.
- **Workspaces**, and the agents counted on Home, in the sidebar and on a repository, are the organisation's on its desk, for those who
  run it (the server shows an org's agents to its owners and admins only), and else the person's own. The address
  carries the owner (`?owner=`), so what's opened from there is theirs too; a link to one agent with no owner is to
  the person's own. The page names whose it shows and lets them pick another they run. Notifications stay about
  the person's own agents while they're on any other page, and so does the desktop app's Agents window.

Beside a public page (`components/sheet/`) the slim sidebar holds the open desk's with no swiping; a mark, once it's open, goes to
that desk's page in the dashboard.

## Going from one to another

| how | where |
| --- | --- |
| two fingers sideways on the sidebar; a finger, in a phone's drawer | the next one or the one before; past the last, a new one |
| the marks at the sidebar's foot, or its top | that one |
| ⌃1 to ⌃9 on a Mac, Alt+1 to Alt+9 elsewhere | that one, while typing too |
| `[` and `]` | the one before and the next (in Workspaces they go between its views) |
| `G` then `D`, or the desk's name | all of them: put in order, edit, delete, make |
| ⌘K, "Switch to …" | that one |
| the desktop app: ⌃Tab and ⌃⇧Tab, and its Spaces menu | the next one, the one before, or any |

A browser keeps ⌃Tab for its own tabs, so that one is the desktop app's alone.

Each desk keeps its page and the bot's panel beside it (`DeskPlace`), and goes back to them. Back in the
browser goes back to the desk a page was opened on. Two tabs can stand on two desks.

## How the switcher looks

The person's choice, kept with their desks (`Switcher`), from the open mark's menu (a click on it) or the list of all of them:

- icons with the open one's name (what it starts as), icons alone, names in a line, or a list. More than fit
  in the line go by with the swipe
- square or round
- at the sidebar's foot, or above its lists

The marks are one line, with no heading over it (the user's request). At its end the "+" makes a space or an
organisation, or edits the open one. A press on the open one's mark has its icon, its page and all of them. A new space has a mark of its own only once
they swipe or go to it. In the list of all of them every card has its "Edit" too.

## Temporary ones

A desk can last a day, a week or a month. Its mark has a ring that gets shorter. When its time is up
the desk goes and a notice says so, with "Keep the space". The last desk never goes.

## How it moves

One number (`deskMotion`: from which desk, to which, how far) moves everything: the sidebar is a
native scroller with a snap point for each desk, so it follows the hand, and its position is that number. A
key or a mark scrolls it over 340 ms. The page slides along with it, the next desk's page comes in
as it was left (a copy of its picture, kept in memory only), and where the two meet a wave of roll's dots
crosses both. With reduced motion the desk simply changes.

Nothing may move once the slide is over:

- The picture stays over the real page until all of that is there (nothing came or went in it for 150 ms, 3 s at the
  most), then fades. A click or a scroll on the page takes it away at once.
- The picture is what the next visit shows, to the pixel: it leaves out room that was only kept for the visit
  it was taken on (`data-room`, `lib/kept-place.ts`).
- What comes in with an animation on a page of its own is at its end on one they swiped to.
- The desks beside the open one that weren't opened yet in this tab are drawn ahead, out of sight, while nothing else
  happens (`components/desks/ahead.tsx`). Only a desk that opens on Home: one left on a project shows its icon
  and name the first time after a reload.
- What was read for a desk stays (`lib/known.ts`), so going back loads nothing twice; it's asked again behind what's shown.

The page changes once the swipe has settled, never during it: each page draws a sidebar of its own,
and a new one under the fingers would end the gesture. Only a person's own swipe goes to a desk; a
scroll the browser makes by itself is put back.

Nothing in the sidebar may be laid out anew under a swipe either: Safari then puts the scroller on its snap point at once,
which skips a desk or pulls it back. So the bots' heads stand still meanwhile (`lib/heads-held.ts`), and a further desk is
drawn only as it's about to show, never halfway.

## Where it is in the code

- `lib/desks.ts`: the desks, what's on each, their places. `lib/org-scope.ts`'s context follows
  the desk: whose billing the sidebar reads and where a new project goes.
- `lib/desk-switch.ts`: going to one, and what a page says about the desk it's on.
  `lib/desk-keys.ts`: the keys. `lib/desk-stills.ts`: the pages' pictures.
- `components/desks/`: the sidebar's scroller, name and marks (`sidebar-desks.tsx`), what a swipe draws
  (`stage.tsx`), the desks drawn ahead for it (`ahead.tsx`), all of them (`overview.tsx`, with the switcher's looks: `switcher-look.tsx`), a mark's menu (`mark-menu.tsx`), a row's "Spaces" (`on-desks.tsx`), what one is called (`called.ts`), the page that makes or changes one (`desk-form.tsx`, its name and picture in the page's bar: `desk-title.tsx`; what stands on it is `desk-cards.tsx`), and what runs on every
  dashboard page (`desk-host.tsx`), and the space's name in every top bar (`here.tsx`).
- The desktop app: `setDesks` and `onDesk` on its bridge (`apps/desktop/src/shared/bridge.ts`), the menu
  in `src/main/menu.ts`.

## Not yet

Desks are kept in the browser (`localStorage`, for each account), so another computer starts with
roll's own ones. Keeping them with the account needs a route and a table.
