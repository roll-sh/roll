//! What each action of storage's IAM API needs (`POST /v1/storage/iam`: one route, the body's
//! `Action` says what it does). Reads and simulations are `read`, the rest `admin`. One that
//! answers a credential, or sets one the caller then knows, needs `reveal` too, as
//! `POST /v1/storage/keys` does. An action that isn't listed needs both.

use roll_auth::scope::Action;
use serde_json::Value;

const READ: &[&str] = &[
    "GenerateCredentialReport",
    "GetAccessKeyLastUsed",
    "GetAccountAuthorizationDetails",
    "GetAccountPasswordPolicy",
    "GetAccountSummary",
    "GetContextKeysForCustomPolicy",
    "GetContextKeysForPrincipalPolicy",
    "GetCredentialReport",
    "GetGroup",
    "GetGroupPolicy",
    "GetLoginProfile",
    "GetOpenIDConnectProvider",
    "GetPolicy",
    "GetPolicyVersion",
    "GetRole",
    "GetRolePolicy",
    "GetSAMLProvider",
    "GetSSHPublicKey",
    "GetServerCertificate",
    "GetUser",
    "GetUserPolicy",
    "ListAccessKeys",
    "ListAccountAliases",
    "ListAttachedGroupPolicies",
    "ListAttachedRolePolicies",
    "ListAttachedUserPolicies",
    "ListEntitiesForPolicy",
    "ListGroupPolicies",
    "ListGroups",
    "ListGroupsForUser",
    "ListMFADevices",
    "ListOpenIDConnectProviders",
    "ListPolicies",
    "ListPolicyVersions",
    "ListRolePolicies",
    "ListRoleTags",
    "ListRoles",
    "ListSAMLProviderTags",
    "ListSAMLProviders",
    "ListSSHPublicKeys",
    "ListServerCertificateTags",
    "ListServerCertificates",
    "ListSigningCertificates",
    "ListUserPolicies",
    "ListUserTags",
    "ListUsers",
    "ListVirtualMFADevices",
    "SimulateCustomPolicy",
    "SimulatePrincipalPolicy",
];

const ADMIN: &[&str] = &[
    "AddUserToGroup",
    "AttachGroupPolicy",
    "AttachRolePolicy",
    "AttachUserPolicy",
    "CreateAccountAlias",
    "CreateGroup",
    // Its keys are its issuer's, read from the issuer: nothing here sets them.
    "CreateOpenIDConnectProvider",
    "CreatePolicy",
    "CreatePolicyVersion",
    "CreateRole",
    "CreateUser",
    "DeactivateMFADevice",
    "DeleteAccessKey",
    "DeleteAccountAlias",
    "DeleteAccountPasswordPolicy",
    "DeleteGroup",
    "DeleteGroupPolicy",
    "DeleteLoginProfile",
    "DeleteOpenIDConnectProvider",
    "DeletePolicy",
    "DeletePolicyVersion",
    "DeleteRole",
    "DeleteRolePermissionsBoundary",
    "DeleteRolePolicy",
    "DeleteSAMLProvider",
    "DeleteSSHPublicKey",
    "DeleteServerCertificate",
    "DeleteSigningCertificate",
    "DeleteUser",
    "DeleteUserPermissionsBoundary",
    "DeleteUserPolicy",
    "DeleteVirtualMFADevice",
    "DetachGroupPolicy",
    "DetachRolePolicy",
    "DetachUserPolicy",
    // The device's seed was answered as it was made, which needed `reveal`. Its two codes last a
    // minute, so a call held for a person could never go through.
    "EnableMFADevice",
    "PutGroupPolicy",
    "PutRolePermissionsBoundary",
    "PutRolePolicy",
    "PutUserPermissionsBoundary",
    "PutUserPolicy",
    "RemoveUserFromGroup",
    "ResyncMFADevice",
    "SetDefaultPolicyVersion",
    "TagRole",
    "TagSAMLProvider",
    "TagServerCertificate",
    "TagUser",
    "UntagRole",
    "UntagSAMLProvider",
    "UntagServerCertificate",
    "UntagUser",
    "UpdateAccessKey",
    "UpdateAccountPasswordPolicy",
    "UpdateAssumeRolePolicy",
    "UpdateRole",
    "UpdateRoleDescription",
    "UpdateSSHPublicKey",
    "UpdateServerCertificate",
    "UpdateSigningCertificate",
    "UpdateUser",
    // It opens nothing, and its private key isn't kept.
    "UploadServerCertificate",
];

/// Answers a credential, or sets one the caller knows.
const CREDENTIAL: &[&str] = &[
    // A console password the caller chose.
    "ChangePassword",
    // The key's secret.
    "CreateAccessKey",
    "CreateLoginProfile",
    // Whoever holds the key of the metadata's certificate signs people in.
    "CreateSAMLProvider",
    // The device's seed.
    "CreateVirtualMFADevice",
    "UpdateLoginProfile",
    "UpdateSAMLProvider",
    // The caller holds the private half (nothing in roll accepts either yet).
    "UploadSSHPublicKey",
    "UploadSigningCertificate",
];

#[derive(Clone, Copy, PartialEq)]
enum Needs {
    Read,
    Admin,
    /// `admin` and `reveal`.
    Both,
}

const ACTIONS: &[(Needs, &[&str])] = &[(Needs::Read, READ), (Needs::Admin, ADMIN), (Needs::Both, CREDENTIAL)];

fn needs(b: &Value) -> Needs {
    let a = b.get("Action").and_then(Value::as_str).unwrap_or("");
    ACTIONS.iter().find(|(_, listed)| listed.contains(&a)).map_or(Needs::Both, |(n, _)| *n)
}

/// The call's own action ([`crate::catalog::Act::Body`]).
pub(crate) fn action(b: &Value) -> Action {
    if needs(b) == Needs::Read { Action::Read } else { Action::Admin }
}

/// What it needs beside it ([`crate::catalog::Row::needs_too`]).
pub(crate) fn also(b: &Value) -> Vec<Action> {
    if needs(b) == Needs::Both { vec![Action::Reveal] } else { Vec::new() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Every action the server takes is listed once, and nothing else is: a new one is decided
    /// here before it's served as anything but the strictest.
    #[test]
    fn every_iam_action_storage_serves_is_listed() {
        let source = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../s3-server/src/iam/mod.rs")).unwrap();
        let (_, rest) = source.split_once("match action.as_str() {").expect("the server's dispatch");
        let (arms, _) = rest.split_once("_ => return Err(").expect("its last arm");
        let mut served: Vec<&str> = arms.split('"').skip(1).step_by(2).collect();
        let mut listed: Vec<&str> = ACTIONS.iter().flat_map(|(_, l)| l.iter().copied()).collect();
        served.sort_unstable();
        listed.sort_unstable();
        assert!(served.len() > 100, "{served:?}");
        assert_eq!(listed, served);
    }

    #[test]
    fn a_credential_or_an_unknown_action_needs_reveal_too() {
        for a in CREDENTIAL.iter().copied().chain(["CreateServiceSpecificCredential", "GetSessionToken", "createaccesskey", ""]) {
            let b = json!({ "Action": a });
            assert_eq!((action(&b), also(&b)), (Action::Admin, vec![Action::Reveal]), "{a:?}");
        }
        for b in [json!({}), json!(null), json!({ "Action": ["ListUsers"] })] {
            assert_eq!((action(&b), also(&b)), (Action::Admin, vec![Action::Reveal]), "{b}");
        }
        for a in ADMIN {
            let b = json!({ "Action": a });
            assert_eq!((action(&b), also(&b)), (Action::Admin, vec![]), "{a}");
        }
        for a in READ {
            let b = json!({ "Action": a });
            assert_eq!((action(&b), also(&b)), (Action::Read, vec![]), "{a}");
        }
    }
}
