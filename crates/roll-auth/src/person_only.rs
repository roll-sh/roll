//! roll code's calls that only a person makes (or a bot, for comments), and roll apps' (a person's
//! own recent queries), and the 403 they get from anyone else. A grant with no person behind it (a token the operator made) reaches roll code as
//! the operator, who is nobody to comment, react, star, follow or watch as, so the product always
//! refuses it. rolld's gate refuses the same grant with the same answer before it asks anyone
//! (`roll_access::catalog::Row::refuses_without_person`): a person is never asked to approve a
//! call that can't run.

/// The 403's `code`, from roll code and from the gate alike.
pub const CODE: &str = "not_a_person";

/// A refusal: what the act is, then what the caller (often an agent, which can't sign in) does.
macro_rules! refusal {
    ($act:literal) => {
        concat!($act, ": this token has no person behind it. Tell the user; they can do it themselves, or connect with their own token")
    };
}

/// Posting a comment on a change or an issue (a bot's token comments too).
pub const COMMENTS: &str = refusal!("commenting is a person's or a bot's own act");
/// Uploading a picture for a comment (a bot's token too, as its comments).
pub const PICTURES: &str = refusal!("uploading a comment's picture is a person's or a bot's own act");
/// Choosing what of roll code reaches one's email.
pub const EMAIL: &str = refusal!("email settings are a person's own");
/// Watching a repo (what of its activity reaches one's inbox).
pub const WATCHING: &str = refusal!("watching a repo is a person's own act");
/// Starring a repo, and following an owner.
pub const FOLLOWING: &str = refusal!("following and starring are a person's own acts");
/// Reacting to a change, an issue or a comment.
pub const REACTIONS: &str = refusal!("reacting is a person's own act");
/// Accepting or declining an invitation to collaborate on a repo.
pub const COLLABORATION: &str = refusal!("accepting an invitation to a repo is a person's own act");
/// Saving, changing or deleting one's own saved replies.
pub const SAVED_REPLIES: &str = refusal!("saved replies are a person's own");
/// Reading one's own feed, and hiding things from it.
pub const FEED: &str = refusal!("the feed is a person's own");
/// Watching a repo's releases.
pub const RELEASE_WATCH: &str = refusal!("watching a repo's releases is a person's own act");
/// Reading or clearing one's recent queries in a roll apps Data tab (`…/template/history`).
pub const QUERY_HISTORY: &str = refusal!("recent queries are a person's own");
