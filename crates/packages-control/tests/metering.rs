//! Metering: a day recorded once, roll's own pulls free, the trash counted, the spend cap.

mod common;

use axum::http::{Method, StatusCode};
use common::*;
use packages_control::fake::FakeMeter;
use std::sync::Arc;

#[tokio::test]
async fn a_day_is_recorded_once_and_internal_pulls_are_free() {
    let e = env();
    let meter = Arc::new(FakeMeter::default());
    e.pk.set_meter(meter.clone());
    e.owners.set_account(&e.acme, "org_acme");
    let layer = vec![7u8; 4096];
    let tok = e.push_token("rlc_acme", "acme/api").await;
    let md = e.push_image(&tok, "acme/api", "1", "amd64", &[&layer]).await;
    let ld = digest(&layer);
    // Somebody pulls the layer; roll apps pulls it too, with its minted login.
    assert_eq!(e.get(&format!("/v2/acme/api/blobs/{ld}"), Some(&tok)).await.status, StatusCode::OK);
    let app = e.pk.mint_app_token("svc_1", "acme/api").unwrap();
    e.creds.add_handle("apps:svc_1", packages_control::Caller { subject: packages_control::Subject::App { service: "svc_1".into(), push: false }, grant: None, handle: Some("apps:svc_1".into()), internal: false });
    e.owners.allow("app:svc_1", &e.acme, packages_control::Perm::Read);
    let a = e.get(&format!("/v2/acme/api/blobs/{ld}"), Some(&format!("Bearer {app}"))).await;
    assert_eq!(a.status, StatusCode::OK);
    assert_eq!(e.pk.resolve_image("acme/api", "1"), Some((md, false)));

    // Two hourly samples today; the day ends.
    let day0 = T0 - T0.rem_euclid(DAY);
    e.run_jobs().await;
    e.at(T0 + HOUR);
    e.run_jobs().await;
    assert!(meter.recorded.lock().is_empty(), "a day is recorded after it ends");
    e.at(day0 + DAY + HOUR);
    let r = e.run_jobs().await;
    assert_eq!(r.metered_days, 1);
    let rec = meter.recorded.lock().clone();
    let egress = rec.iter().find(|u| u.key.starts_with("packages:egress:")).unwrap();
    assert_eq!(egress.account, "org_acme");
    assert!((egress.quantity - 4096.0 / 1e9).abs() < 1e-12, "only the outside pull: {}", egress.quantity);
    let stored = rec.iter().find(|u| u.key.starts_with("packages:stored:")).unwrap();
    assert!(stored.quantity > 0.0 && stored.unit == "GB-hour");
    // Again: nothing new.
    e.at(day0 + DAY + 2 * HOUR);
    assert_eq!(e.run_jobs().await.metered_days, 0);
    assert_eq!(meter.recorded.lock().len(), rec.len());
}

#[tokio::test]
async fn the_trash_is_stored_and_a_spend_cap_stops_pushes_not_pulls() {
    let e = env();
    let meter = Arc::new(FakeMeter::default());
    e.pk.set_meter(meter.clone());
    e.owners.set_account(&e.acme, "org_acme");
    let tok = e.push_token("rlc_acme", "acme/api").await;
    e.push_image(&tok, "acme/api", "1", "amd64", &[b"bytes"]).await;
    e.api(Method::DELETE, "/v1/packages/owners/acme/packages/api", Some("rlc_acme"), None).await;
    assert_eq!(e.run_jobs().await.sampled, 1, "a package in the trash still counts");
    let usage = e.api(Method::GET, "/v1/packages/owners/acme/usage?days=1", Some("rlc_acme"), None).await.json();
    assert!(usage["stored_bytes"].as_i64().unwrap() > 0);
    assert_eq!(e.api(Method::GET, "/v1/packages/owners/acme/usage", Some("rlc_rita"), None).await.status, StatusCode::FORBIDDEN);

    meter.capped.lock().insert("org_acme".into());
    let tok = e.push_token("rlc_acme", "acme/web").await;
    let a = e.call(Method::POST, "/v2/acme/web/blobs/uploads/", Some(&tok), &[], axum::body::Body::empty()).await;
    assert_eq!((a.status, a.code().as_str()), (StatusCode::FORBIDDEN, "DENIED"));
    assert_eq!(a.json()["errors"][0]["detail"]["code"], "spend_cap_reached");
}
