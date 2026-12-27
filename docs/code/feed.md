# Explore: the feed and trending

Where a person sees what's moving. Signed in, it's the **Explore** tab of their own Home
(`/dashboard/explore`): what the people they follow did and what moved in the repos they star, with
trending repositories and people to follow beside it. It's a person's, so an org's Home has no such
tab. Signed out, it's the public page `/explore`: trending repositories and people.

The routes are in [http-api.md](http-api.md#explore); the code is `crates/code-control/src/feed/`:
`rank.rs` (the ranking, pure functions), `trending.rs`, `for_you.rs`.

## What it's built from

Nothing new is recorded for ranking. Every signal is a row roll code already writes in the action's
own transaction:

| signal | where |
| --- | --- |
| a person starred a repo, and when | `stars` |
| a person follows an owner, and when | `follows` |
| a person's landings (and their agents'), per repo and day | `contributions` |
| pull requests opened and landed, and releases | `changes`, `releases` |
| a repo's languages (bytes), topics, age, visibility | `repo_summaries`, `repo_topics`, `repos` |

One small table is added, `feed_hidden` (what a person asked not to see). Nothing here runs in the
lander: landing stays O(change).

## Trending

Public repos only, so the list is the same for everyone and can be computed once.

For a window `W` (`day` 24 h, `week` 7 d, `month` 30 d) and each repo with a star or a landing in it:

1. **Weighted, decayed stars.** `S = Σ w(p) · 2^(−age / h)` over the window's stars, half-life
   `h = W / 3`, so yesterday's star counts more than last week's. Each starrer has a weight
   `w(p) = min(1, account_age_days / 7) / √(1 + stars_by_p_last_24h / 5)`: a day-old account, or one
   that starred two hundred repos today, counts for little. A star from the repo's owner or a member
   of its organisation counts 0.
2. **Surprise against the repo's own baseline.** `B` is its mean stars per window over the four
   windows before this one, times 0.42: what a steady stream of stars decays to by step 1, so the two
   are in the same measure. `z = (S − B) / √(B + 3)`. A repo that goes from 2 stars a week to 40
   scores far above one that goes from 2,000 to 2,100: trending is acceleration, not size.
3. **Work happening.** `A = ln(1 + people who landed in W) + 0.4 · ln(1 + landings in W)`. Distinct
   people count more than volume, so one bot landing all day doesn't lift a repo.
4. **Freshness.** `F = 1 + 0.5 · 2^(−repo_age_days / 14)`: a new repo gets up to 1.5×.

`score = F · (max(z, 0) + 0.6 · ln(1 + S) + 0.5 · A)`

A repo is listed only with `Σ w(p) ≥ 1.5` (two real people starred it) or two people landing in it;
empty repos are left out. Ties go to the one with more stars. No owner has more than three
repos in the first 25. `language` filters on the repo's main language, `topic` on its topics.

People trend the same way, on followers gained (weighted and decayed as stars are, against their
own baseline) and their landings in public repos: listed with a weight of 1.5, or three landings.

**A quiet week.** With fewer than eight repos to rank, the answer also carries `recent`: public repos
made or active last, two an owner at most. The page shows them under their own name, never as
trending.

**Computing it.** A few aggregates over indexed columns (`stars.at`, `follows.at`,
`contributions.day`) for the last five windows, on whichever node is asked, at most every five
minutes a window, one computation at a time. An answer up to an hour old is served while the next is
worked out. Nothing is shared between nodes: they read the same rows. What the list names is read
again on every request, so a repo that went private or was deleted since is gone at once.

## For you

Three sets of candidates, each bounded, all from the last 14 days:

1. **Your network** (≤ 500): what the people you follow did: starred a repo, created one, opened a pull
   request (one that landed is told as landed, one that was closed isn't told), landed, followed someone. An org's part is the repos it creates.
2. **Your repos** (≤ 700): pull requests landed, a day at a time, and releases, in repos you starred
   (≤ 300) or landed in (≤ 100) and in the repos of orgs you follow (≤ 300). Your own landings aren't
   news to you, and a day someone you follow already has isn't told twice.
3. **Discovery** (≤ 60): public repos you haven't starred, don't own, don't land in and that nothing
   above tells of, among the ones
   people like you starred, the trending and the recently active, scored
   `0.5 · co + 0.3 · content + 0.2 · trend`:
   - `co` (people like you): for each person `u` who starred something you starred,
     `overlap(u) = |stars(u) ∩ yours| / √(|stars(u)| · |yours|)`; a repo's `co` is
     `Σ overlap(u) / √stars(repo)` over its starrers. The division keeps the few repos everybody
     starred from winning every time.
   - `content`: the cosine between your interests and the repo. Your interests are the languages
     (by share of the code: Markdown, JSON, YAML and TOML say nothing) and topics (weighted by rarity) of what you starred, own and landed in.
   - `trend`: the repo's trending score this week, scaled to 0..1.

Every event is scored `affinity · kind · decay · novelty`:

- **affinity**: 1 for someone you follow, +0.5 if you starred one of their repos, +0.5 if you both
  landed in the same repo; for a repo's own events, 1 if you starred it or follow its org, 1.5 if you
  landed in it.
- **kind**: released 1.6, created a repo 1.4, landed `ln(1 + n)`, opened a pull request 0.9, starred 0.8,
  followed 0.5, a discovery 0.7.
- **decay**: `1 / (1 + age_hours / 12)^1.3`, measured from the feed's `as_of`.
- **novelty**: 0.3 for "ada starred X" when you starred X too, and for someone followed whom you
  follow; 0 for your own actions, someone starring their own repo and anything in `feed_hidden`.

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
`as_of` and an offset, so page two is the continuation of page one.

**Privacy.** Every repo in an item is one the caller reads now (`Code::can_read`, as `starred` does):
what a followed person did in a private repo you can't read isn't there, not even as a count.

**Nothing to go on.** With no follows and no stars the feed is the discoveries alone (closest to the
languages and topics of the person's own repos, when they have any), and `cold: true` so the page can
say what would make it personal.

## Tests

- the ranking (weights, the baseline, roll-ups, spreading, stable pages) as unit tests on its pure
  functions, with fixed rows
- over HTTP, with the auth matrix and that a private repo never shows: `code-control/tests/api.rs`,
  `routes.rs`
- the page's logic (views, filters, an item's sentence): `apps/dashboard/src/lib/feed-api.test.ts`
