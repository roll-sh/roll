//! roll code's calls that only a person makes (or a bot, for comments), and roll apps' (a person's
//! own recent queries), and the 403 they get from anyone else. A grant with no person behind it (a token the operator made) reaches roll code as
//! the operator, who is nobody to comment, react, star, follow or watch as, so the product always
//! refuses it. rolld's gate refuses the same grant with the same answer before it asks anyone
//! (`roll_access::catalog::Row::refuses_without_person`): a person is never asked to approve a
//! call that can't run.

/// The 403's `code`, from roll code and from the gate alike.
pub const CODE: &str = "not_a_person";

/// Posting a comment on a change or an issue.
pub const COMMENTS: &str = "comments are a person's or a bot's: sign in, or use your own token";
/// Starring a repo, and following an owner.
pub const FOLLOWING: &str = "following and starring are a person's: sign in, or use your own token";
/// Reacting to a change, an issue or a comment.
pub const REACTIONS: &str = "reactions are a signed-in person's";
/// Watching a repo's releases.
pub const RELEASE_WATCH: &str = "only a signed-in person watches a repo's releases";
/// Reading or clearing one's recent queries in a roll apps Data tab (`…/template/history`).
pub const QUERY_HISTORY: &str = "recent queries are a person's own: sign in, or use your own token";
