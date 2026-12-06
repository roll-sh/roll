//! Terraform's `roll_access_policy` writes the whole policy (`PUT /v1/access/policy` replaces it), so
//! a setting it doesn't know would be turned off on every apply, unseen (gap review 9: access
//! reviews were). Every setting of [`roll_access::Policy`] is one the provider takes over
//! (`accessPolicyKeys` in sdk/terraform-provider-roll/internal/provider/access_policy.go); the
//! provider's own test holds that it sends and reads back each one.

/// The policy's settings as `PUT /v1/access/policy` takes them: serde's own list, which its
/// refusal of an unknown field names (`deny_unknown_fields`).
fn policy_settings() -> Vec<String> {
    let err = serde_json::from_str::<roll_access::Policy>(r#"{"not a setting": 1}"#).unwrap_err().to_string();
    let (_, expected) = err.split_once("expected one of").unwrap_or_else(|| panic!("serde's refusal changed: {err}"));
    let mut names: Vec<String> = expected.split('`').skip(1).step_by(2).map(str::to_owned).collect();
    names.sort();
    names
}

/// `accessPolicyKeys` as the provider declares it.
fn terraform_settings() -> Vec<String> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../sdk/terraform-provider-roll/internal/provider/access_policy.go");
    let src = std::fs::read_to_string(path).expect("the Terraform provider's access_policy.go");
    let line = src.lines().find(|l| l.starts_with("var accessPolicyKeys = []string{")).expect("accessPolicyKeys on one line");
    let mut names: Vec<String> = line.split('"').skip(1).step_by(2).map(str::to_owned).collect();
    names.sort();
    names
}

#[test]
fn terraform_takes_over_every_policy_setting() {
    let (policy, terraform) = (policy_settings(), terraform_settings());
    assert!(policy.len() > 10, "read the policy's settings: {policy:?}");
    let missing: Vec<_> = policy.iter().filter(|s| !terraform.contains(s)).collect();
    let extra: Vec<_> = terraform.iter().filter(|s| !policy.contains(s)).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "roll_access_policy would turn {missing:?} off on every apply (give each an attribute: body, fill, accessPolicyKeys), and names {extra:?} roll's policy doesn't have"
    );
}
