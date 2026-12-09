# The feed and trending

`/feed` is where a person lands to see what's moving: a feed built from who they follow and what
they star ("For you"), the repositories gaining attention fastest ("Trending"), and the people
behind them. Anonymous visitors get Trending; the personal feed needs a person.

Status: the dashboard page is built against this contract. The server side (`code-control`) is
not built yet; when it is, the routes below move into `docs/code/http-api.md`.

## What it's built from

Nothing new is recorded for ranking. Every signal is a row roll code already writes in the action's
own transaction:

| signal | where |
| --- | --- |
| a person starred a repo, and when | `stars` |
| a person follows an owner, and when | `follows` |
| landings, pull requests opened and reviews, per person, repo and day | `contributions` |
| a repo's languages (bytes), topics, age, visibility | `repos`, `repo_topics` |

Two small tables are added: `trending` (the computed lists, below) and `feed_hidden` (what a person
asked not to see). Nothing here runs in the lander: landing stays O(change).

## Trending

Public repos only, so the list is the same for everyone and can be computed once.

For a window `W` (`day` 24 h, `week` 7 d, `month` 30 d) and each repo with a star or a landing in it:

1. **Weighted, decayed stars.** `S = Σ w(p) · 2^(−age / h)` over the window's stars, half-life
   `h = W / 3`, so yesterday's star counts more than last week's. Each starrer has a weight
   `w(p) = min(1, account_age_days / 7) / √(1 + stars_by_p_last_24h / 5)`: a day-old account, or one
   that starred two hundred repos today, counts for little. A star from the repo's owner or a member
   of its organisation counts 0.
2. **Surprise against the repo's own baseline.** `B` is its mean stars per window over the four
   windows before this one. `z = (S − B) / √(B + 3)`. A repo that goes from 2 stars a week to 40
   scores far above one that goes from 2,000 to 2,100: trending is acceleration, not size.
3. **Work happening.** `A = ln(1 + people who landed in W) + 0.4 · ln(1 + landings in W)`. Distinct
   people count more than volume, so one bot landing all day doesn't lift a repo.
4. **Freshness.** `F = 1 + 0.5 · 2^(−repo_age_days / 14)`: a new repo gets up to 1.5×.

`score = F · (max(z, 0) + 0.6 · √S + 0.5 · A)`

A repo is listed only with `Σ w(p) ≥ 1.5` (two real people starred it) or two people landing in it;
archived and empty repos are left out. Ties go to the newer last star. No owner has more than three
repos in the first 25. `language` filters on the repo's main language, `topic` on its topics.

People trend the same way, on followers gained (weighted and decayed as stars are, against their
own baseline) plus `ln(1 + landings in W)`.

**Computing it.** One aggregate over `stars` and `contributions` for the last five windows, on the
node that holds the lease `code:trending` (a single node: a timer), at most every five minutes per
window. The result is written to `trending` (`window`, `rank`, `repo`, `score`, `stars_gained`,
`landings`, `contributors`, `daily`, `computed_at`) and every node answers from it with one indexed
read. A repo that went private or was deleted since is dropped when the list is read.

## For you

Three sets of candidates, each bounded, all from the last 14 days:

1. **Your network** (≤ 500): what the people you follow did: starred a repo, created one, opened pull
   requests, landed them, followed someone.
2. **Your repos** (≤ 300): landings in repos you starred or contributed to, a day at a time.
3. **Discovery** (≤ 60): repos you haven't starred and don't own, scored
   `0.5 · co + 0.3 · content + 0.2 · trend`:
   - `co` (people like you): for each person `u` who starred something you starred,
     `overlap(u) = |stars(u) ∩ yours| / √(|stars(u)| · |yours|)`; a repo's `co` is
     `Σ overlap(u) / √stars(repo)` over its starrers. The division keeps the few repos everybody
     starred from winning every time.
   - `content`: the cosine between your interests and the repo. Your interests are the languages
     (by share of bytes) and topics (weighted by rarity) of what you starred and landed in.
   - `trend`: the repo's trending score this week, scaled to 0..1.

Every event is scored `affinity · kind · decay · novelty`:

- **affinity**: 1 for someone you follow, +0.5 if you starred one of their repos, +0.5 if you both
  landed in the same repo; for a repo's own events, 1 if you starred it, 1.5 if you landed in it.
- **kind**: created a repo 1.4, landed `ln(1 + n)`, opened a pull request 0.9, starred 0.8,
  followed 0.5, a discovery 0.7.
- **decay**: `1 / (1 + age_hours / 12)^1.3`, measured from the feed's `as_of`.
- **novelty**: 0.3 when it's about a repo you already starred ("ada starred X"); 0 for your own
  actions and for anything in `feed_hidden`.

Then, in order:

1. **Roll up.** One person's same kind of event within a day becomes one item ("ada starred 3
   repositories"). Several followed people starring one repo become one item, weighted
   `1 + 0.5 · (k − 1)`: agreement among people you chose to follow is the strongest signal there is.
2. **Spread out.** Items are taken greedily by `score · 0.6^(times its actor is in the last five
   taken) · 0.6^(times its repo is)`, and every fifth place goes to a discovery when one is left.
3. **Say why.** Every item carries its `reason` (you follow ada; you starred `rollhq/clsx`; popular
   with people who starred `rollhq/itoa`; trending in Rust). The page shows it, and "Not interested"
   writes `feed_hidden`.

**Pages are stable.** The ranking is a pure function of the rows and `as_of`; the cursor carries
`as_of` and an offset, so page two is the continuation of page one however long it took to ask.

**Privacy.** Every repo in an item is one the caller reads (`Code::repo_views`, as `starred` does):
what a followed person did in a private repo you can't read isn't there, not even as a count.

**Nothing to go on.** With no follows and no stars the feed is trending repos (in the languages of
the person's own repos when they have any), people to follow, and `cold: true` so the page can say
what would make it personal.

## HTTP

Timestamps are Unix seconds, as in the rest of roll code's API.

```
GET /v1/code/trending?window=day|week|month&language=<name>&topic=<topic>&limit=<n> → Trending
    everyone, anonymous included. limit 25, at most 100. 400 for an unknown window.
    Trending { window, computed_at, items: TrendingRepo[],
               languages: string[] /* main languages in this window's list, by count */ }
    TrendingRepo { rank, repo: Repo, stars_gained, landings, contributors,
                   daily: number[]   /* stars a day over the window, oldest first; hours for day */,
                   people: Owner[]   /* up to 3 who landed in it in the window, most landings first */ }

GET /v1/code/trending/people?window=day|week|month&limit=<n> → TrendingPeople
    TrendingPeople { window, computed_at, items: TrendingPerson[] }
    TrendingPerson { rank, owner: Owner, followers_gained, landings,
                     repo: Repo | null /* their public repo that gained the most */,
                     viewer_follows: boolean }

GET /v1/code/feed?cursor=<cursor>&limit=<n> → Feed
    a person only (a session or their own token): 401 anonymous, 403 for an org's, agent's or review
    app's token. limit 30, at most 100.
    Feed { items: FeedItem[], next: string | null, as_of: number, cold: boolean }
    FeedItem { id, at: number /* the newest thing it rolls up */,
               kind: "starred" | "created" | "opened" | "landed" | "followed" | "suggested",
               actors: Owner[]   /* who did it; empty for a repo's own landings and for suggested */,
               repos: Repo[]     /* what it's about */,
               owners: Owner[]   /* followed: who was followed */,
               count: number     /* opened, landed: how many pull requests; otherwise 0 */,
               reason: { kind: "following" | "starred" | "contributed" | "similar" | "language"
                               | "topic" | "trending",
                         detail: string /* the person, repo, language or topic it names */ } }

GET /v1/code/feed/suggestions → { repos: {repo: Repo, reason}[], people: {owner: Owner, reason}[] }
    a person only. Six of each at most: the best discoveries, and people followed by those you follow.

POST /v1/code/feed/hide {repo?: "owner/name", owner?: "name"} → 204
    a person only. Exactly one of the two; 400 otherwise. Idempotent.
```

## Tests

- the ranking (weights, the baseline, roll-ups, spreading, stable pages) as unit tests on its pure
  functions, with fixed rows
- over HTTP, with the auth matrix and that a private repo never shows: `code-control/tests/api.rs`,
  `routes.rs`
- the page's logic (tabs, filters, an item's sentence): `apps/dashboard/src/lib/feed-api.test.ts`
