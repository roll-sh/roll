//! The spec's error body and codes (`{"errors": [{"code", "message", "detail"}]}`).

use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    BlobUnknown,
    BlobUploadInvalid,
    BlobUploadUnknown,
    DigestInvalid,
    ManifestBlobUnknown,
    ManifestInvalid,
    ManifestUnknown,
    NameInvalid,
    NameUnknown,
    SizeInvalid,
    Unauthorized,
    Denied,
    Unsupported,
    TooManyRequests,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::BlobUnknown => "BLOB_UNKNOWN",
            Code::BlobUploadInvalid => "BLOB_UPLOAD_INVALID",
            Code::BlobUploadUnknown => "BLOB_UPLOAD_UNKNOWN",
            Code::DigestInvalid => "DIGEST_INVALID",
            Code::ManifestBlobUnknown => "MANIFEST_BLOB_UNKNOWN",
            Code::ManifestInvalid => "MANIFEST_INVALID",
            Code::ManifestUnknown => "MANIFEST_UNKNOWN",
            Code::NameInvalid => "NAME_INVALID",
            Code::NameUnknown => "NAME_UNKNOWN",
            Code::SizeInvalid => "SIZE_INVALID",
            Code::Unauthorized => "UNAUTHORIZED",
            Code::Denied => "DENIED",
            Code::Unsupported => "UNSUPPORTED",
            Code::TooManyRequests => "TOOMANYREQUESTS",
        }
    }

    /// The status the code answers with by default.
    pub fn status(self) -> u16 {
        match self {
            Code::BlobUnknown | Code::BlobUploadUnknown | Code::ManifestUnknown | Code::NameUnknown => 404,
            Code::BlobUploadInvalid | Code::DigestInvalid | Code::ManifestBlobUnknown | Code::ManifestInvalid | Code::NameInvalid | Code::SizeInvalid => 400,
            Code::Unauthorized => 401,
            Code::Denied => 403,
            Code::Unsupported => 405,
            Code::TooManyRequests => 429,
        }
    }

    fn message(self) -> &'static str {
        match self {
            Code::BlobUnknown => "blob unknown to registry",
            Code::BlobUploadInvalid => "blob upload invalid",
            Code::BlobUploadUnknown => "blob upload unknown to registry",
            Code::DigestInvalid => "provided digest did not match uploaded content",
            Code::ManifestBlobUnknown => "manifest references a manifest or blob unknown to registry",
            Code::ManifestInvalid => "manifest invalid",
            Code::ManifestUnknown => "manifest unknown to registry",
            Code::NameInvalid => "invalid repository name",
            Code::NameUnknown => "repository name not known to registry",
            Code::SizeInvalid => "provided length did not match content length",
            Code::Unauthorized => "authentication required",
            Code::Denied => "requested access to the resource is denied",
            Code::Unsupported => "the operation is unsupported",
            Code::TooManyRequests => "too many requests",
        }
    }
}

/// One error, as answered: the code, a status (the code's unless overridden: `SIZE_INVALID` is 413
/// for a body too big), a message and a detail.
#[derive(Clone, Debug, PartialEq)]
pub struct OciError {
    pub code: Code,
    pub status: u16,
    pub message: String,
    pub detail: Value,
}

impl OciError {
    pub fn new(code: Code) -> OciError {
        OciError { code, status: code.status(), message: code.message().to_string(), detail: Value::Null }
    }

    pub fn msg(code: Code, message: impl Into<String>) -> OciError {
        OciError { message: message.into(), ..OciError::new(code) }
    }

    pub fn with_status(mut self, status: u16) -> OciError {
        self.status = status;
        self
    }

    pub fn with_detail(mut self, detail: Value) -> OciError {
        self.detail = detail;
        self
    }

    /// The JSON body.
    pub fn body(&self) -> Value {
        let mut e = json!({ "code": self.code.as_str(), "message": self.message });
        if !self.detail.is_null() {
            e["detail"] = self.detail.clone();
        }
        json!({ "errors": [e] })
    }
}

impl std::fmt::Display for OciError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for OciError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_body_is_the_specs() {
        let e = OciError::new(Code::ManifestUnknown);
        assert_eq!(e.status, 404);
        assert_eq!(e.body(), json!({ "errors": [{ "code": "MANIFEST_UNKNOWN", "message": "manifest unknown to registry" }] }));
        let e = OciError::msg(Code::Denied, "spend cap").with_detail(json!({ "code": "spend_cap_reached" }));
        assert_eq!(e.body()["errors"][0]["detail"]["code"], "spend_cap_reached");
        assert_eq!(OciError::new(Code::SizeInvalid).with_status(413).status, 413);
    }
}
