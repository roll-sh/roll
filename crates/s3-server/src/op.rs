//! What a request does, by its method and the subresource in its query, in the order the routers go by (`object::route`, `bucket::route`,
//! `config::route`). The action that policies are asked about is that operation's.

use crate::config::SUBRESOURCES;
use crate::ctx::Ctx;
use axum::http::Method;

/// What a request on an object does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ObjectOp {
    Get,
    Head,
    ListParts,
    GetTagging,
    GetRetention,
    GetLegalHold,
    GetAcl,
    GetAttributes,
    GetTorrent,
    Render,
    /// Also a copy, and an append.
    Put,
    UploadPart,
    PutTagging,
    PutRetention,
    PutLegalHold,
    PutAcl,
    Rename,
    CreateUpload,
    CompleteUpload,
    Restore,
    Select,
    Delete,
    AbortUpload,
    DeleteTagging,
}

impl ObjectOp {
    /// `None`: no method for an object.
    pub fn of(ctx: &Ctx) -> Option<Self> {
        // (A website only shows pages.)
        if ctx.website { Self::named(&ctx.method, |_| false) } else { Self::named(&ctx.method, |s| ctx.has(s)) }
    }

    fn named(method: &Method, has: impl Fn(&str) -> bool) -> Option<Self> {
        Some(match *method {
            Method::GET if has("uploadId") => Self::ListParts,
            Method::GET if has("tagging") => Self::GetTagging,
            Method::GET if has("retention") => Self::GetRetention,
            Method::GET if has("legal-hold") => Self::GetLegalHold,
            Method::GET if has("acl") => Self::GetAcl,
            Method::GET if has("attributes") => Self::GetAttributes,
            Method::GET if has("torrent") => Self::GetTorrent,
            Method::GET if has("x-roll-transform") => Self::Render,
            Method::GET => Self::Get,
            Method::HEAD => Self::Head,
            Method::PUT if has("uploadId") || has("partNumber") => Self::UploadPart,
            Method::PUT if has("tagging") => Self::PutTagging,
            Method::PUT if has("retention") => Self::PutRetention,
            Method::PUT if has("legal-hold") => Self::PutLegalHold,
            Method::PUT if has("acl") => Self::PutAcl,
            Method::PUT if has("renameObject") => Self::Rename,
            Method::PUT => Self::Put,
            Method::POST if has("uploads") => Self::CreateUpload,
            Method::POST if has("uploadId") => Self::CompleteUpload,
            Method::POST if has("restore") => Self::Restore,
            Method::POST if has("select") => Self::Select,
            Method::DELETE if has("uploadId") => Self::AbortUpload,
            Method::DELETE if has("tagging") => Self::DeleteTagging,
            Method::DELETE => Self::Delete,
            _ => return None,
        })
    }

    /// The IAM action it is.
    pub fn action(self, versioned: bool) -> &'static str {
        match self {
            Self::Get | Self::Head | Self::Render | Self::Select => if versioned { "s3:GetObjectVersion" } else { "s3:GetObject" },
            Self::ListParts => "s3:ListMultipartUploadParts",
            Self::GetTagging => if versioned { "s3:GetObjectVersionTagging" } else { "s3:GetObjectTagging" },
            Self::GetRetention => "s3:GetObjectRetention",
            Self::GetLegalHold => "s3:GetObjectLegalHold",
            Self::GetAcl => if versioned { "s3:GetObjectVersionAcl" } else { "s3:GetObjectAcl" },
            Self::GetAttributes => if versioned { "s3:GetObjectVersionAttributes" } else { "s3:GetObjectAttributes" },
            Self::GetTorrent => "s3:GetObjectTorrent",
            Self::Put | Self::UploadPart | Self::Rename | Self::CreateUpload | Self::CompleteUpload => "s3:PutObject",
            Self::PutTagging => "s3:PutObjectTagging",
            Self::PutRetention => "s3:PutObjectRetention",
            Self::PutLegalHold => "s3:PutObjectLegalHold",
            Self::PutAcl => "s3:PutObjectAcl",
            Self::Restore => "s3:RestoreObject",
            Self::Delete => if versioned { "s3:DeleteObjectVersion" } else { "s3:DeleteObject" },
            Self::AbortUpload => "s3:AbortMultipartUpload",
            Self::DeleteTagging => "s3:DeleteObjectTagging",
        }
    }
}

/// What a request on a bucket does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BucketOp {
    Head,
    List,
    Location,
    GetVersioning,
    ListVersions,
    GetObjectLock,
    GetCors,
    GetLifecycle,
    ListUploads,
    PutCors,
    PutLifecycle,
    PutVersioning,
    PutObjectLock,
    /// Without any subresource it makes the bucket, which is asked for on its own (`bucket::create`).
    Put,
    DeleteCors,
    DeleteLifecycle,
    Delete,
    DeleteObjects,
    /// A form, which uploads an object.
    Post,
    /// One of [`SUBRESOURCES`].
    Config(&'static str, Verb),
}

/// What is done to a configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verb {
    Read,
    Write,
    Delete,
}

impl BucketOp {
    /// `None`: no method for a bucket.
    pub fn of(ctx: &Ctx) -> Option<Self> {
        Self::named(&ctx.method, |s| ctx.has(s))
    }

    fn named(method: &Method, has: impl Fn(&str) -> bool) -> Option<Self> {
        if let Some(sub) = SUBRESOURCES.iter().copied().find(|s| has(s)) {
            return Some(Self::Config(
                sub,
                match *method {
                    Method::GET => Verb::Read,
                    Method::PUT => Verb::Write,
                    Method::DELETE => Verb::Delete,
                    _ => return None,
                },
            ));
        }
        Some(match *method {
            Method::HEAD => Self::Head,
            Method::GET if has("location") => Self::Location,
            Method::GET if has("versioning") => Self::GetVersioning,
            Method::GET if has("versions") => Self::ListVersions,
            Method::GET if has("object-lock") => Self::GetObjectLock,
            Method::GET if has("cors") => Self::GetCors,
            Method::GET if has("lifecycle") => Self::GetLifecycle,
            Method::GET if has("uploads") => Self::ListUploads,
            Method::GET => Self::List,
            Method::PUT if has("cors") => Self::PutCors,
            Method::PUT if has("lifecycle") => Self::PutLifecycle,
            Method::PUT if has("versioning") => Self::PutVersioning,
            Method::PUT if has("object-lock") => Self::PutObjectLock,
            Method::PUT => Self::Put,
            Method::DELETE if has("cors") => Self::DeleteCors,
            Method::DELETE if has("lifecycle") => Self::DeleteLifecycle,
            Method::DELETE => Self::Delete,
            Method::POST if has("delete") => Self::DeleteObjects,
            Method::POST => Self::Post,
            _ => return None,
        })
    }

    /// The IAM action it is. `None`: nothing is done so to that configuration.
    pub fn action(self) -> Option<&'static str> {
        Some(match self {
            Self::Head | Self::List => "s3:ListBucket",
            Self::Location => "s3:GetBucketLocation",
            Self::GetVersioning => "s3:GetBucketVersioning",
            Self::ListVersions => "s3:ListBucketVersions",
            Self::GetObjectLock => "s3:GetBucketObjectLockConfiguration",
            Self::GetCors => "s3:GetBucketCORS",
            Self::GetLifecycle => "s3:GetLifecycleConfiguration",
            Self::ListUploads => "s3:ListBucketMultipartUploads",
            Self::PutCors | Self::DeleteCors => "s3:PutBucketCORS",
            Self::PutLifecycle | Self::DeleteLifecycle => "s3:PutLifecycleConfiguration",
            Self::PutVersioning => "s3:PutBucketVersioning",
            Self::PutObjectLock => "s3:PutBucketObjectLockConfiguration",
            Self::Put => "s3:CreateBucket",
            Self::Delete => "s3:DeleteBucket",
            Self::DeleteObjects => "s3:DeleteObject",
            Self::Post => "s3:PutObject",
            Self::Config(sub, verb) => {
                // (Read, written, deleted.)
                let (read, write, delete) = match sub {
                    "tagging" => ("s3:GetBucketTagging", "s3:PutBucketTagging", "s3:PutBucketTagging"),
                    "policyStatus" => ("s3:GetBucketPolicyStatus", "", ""),
                    "policy" => ("s3:GetBucketPolicy", "s3:PutBucketPolicy", "s3:DeleteBucketPolicy"),
                    "publicAccessBlock" => ("s3:GetBucketPublicAccessBlock", "s3:PutBucketPublicAccessBlock", "s3:PutBucketPublicAccessBlock"),
                    "ownershipControls" => ("s3:GetBucketOwnershipControls", "s3:PutBucketOwnershipControls", "s3:PutBucketOwnershipControls"),
                    "acl" => ("s3:GetBucketAcl", "s3:PutBucketAcl", ""),
                    "encryption" => ("s3:GetEncryptionConfiguration", "s3:PutEncryptionConfiguration", "s3:PutEncryptionConfiguration"),
                    "website" => ("s3:GetBucketWebsite", "s3:PutBucketWebsite", "s3:DeleteBucketWebsite"),
                    "logging" => ("s3:GetBucketLogging", "s3:PutBucketLogging", ""),
                    "accelerate" => ("s3:GetAccelerateConfiguration", "s3:PutAccelerateConfiguration", ""),
                    "requestPayment" => ("s3:GetBucketRequestPayment", "s3:PutBucketRequestPayment", ""),
                    "replication" => ("s3:GetReplicationConfiguration", "s3:PutReplicationConfiguration", "s3:PutReplicationConfiguration"),
                    "notification" => ("s3:GetBucketNotification", "s3:PutBucketNotification", ""),
                    "analytics" => ("s3:GetAnalyticsConfiguration", "s3:PutAnalyticsConfiguration", "s3:PutAnalyticsConfiguration"),
                    "metrics" => ("s3:GetMetricsConfiguration", "s3:PutMetricsConfiguration", "s3:PutMetricsConfiguration"),
                    "inventory" => ("s3:GetInventoryConfiguration", "s3:PutInventoryConfiguration", "s3:PutInventoryConfiguration"),
                    "intelligent-tiering" => ("s3:GetIntelligentTieringConfiguration", "s3:PutIntelligentTieringConfiguration", "s3:PutIntelligentTieringConfiguration"),
                    _ => return None,
                };
                return Some(match verb {
                    Verb::Read => read,
                    Verb::Write => write,
                    Verb::Delete => delete,
                })
                .filter(|a| !a.is_empty());
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every configuration the router knows has its action.
    #[test]
    fn configurations_have_actions() {
        for sub in SUBRESOURCES {
            let action = BucketOp::Config(sub, Verb::Read).action().unwrap_or_else(|| panic!("{sub} has no action"));
            assert!(action.starts_with("s3:Get"), "{sub}: {action}");
        }
    }
}
