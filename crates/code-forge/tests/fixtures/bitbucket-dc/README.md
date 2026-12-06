Webhook payloads from Atlassian's "Event payload" page for Bitbucket Data Center
(https://confluence.atlassian.com/bitbucketserver/event-payload-938025882.html, last modified
2024-11-04), each sample exactly as published, pretty-printed (one tab in the source replaced by a
space so it parses):

| File | The page's sample |
| --- | --- |
| `repo_refs_changed.json` | Repository events, Push (`repo:refs_changed`) |
| `repo_modified.json` | Repository events, Modified (`repo:modified`) |
| `pr_opened.json` | Pull request events, Opened (`pr:opened`) |
| `pr_from_ref_updated.json` | Source branch updated (`pr:from_ref_updated`) |
| `pr_modified.json` | Modified (`pr:modified`) |
| `pr_reviewer_approved.json` | Approved (`pr:reviewer:approved`) |
| `pr_reviewer_unapproved.json` | Unapproved (`pr:reviewer:unapproved`) |
| `pr_reviewer_needs_work.json` | Changes requested: the page's text names the key `pr:reviewer:needs_work`, its sample's `eventKey` says `pr:reviewer:changes_requested`; roll reads both |
| `pr_merged.json` | Merged (`pr:merged`) |
| `pr_declined.json` | Declined (`pr:declined`) |
| `pr_deleted.json` | Deleted (`pr:deleted`; its pull request still says `OPEN`) |
| `pr_comment_added.json` | Comment added (`pr:comment:added`) |
| `pr_comment_edited.json` | Comment edited (`pr:comment:edited`) |

The page's samples carry no inline comment's `anchor`; the tests add one shaped as the REST
reference's `RestComment` has it.
