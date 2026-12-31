//! `/v1/apps` (docs/apps/http-api.md). JSON in and out, errors as `{"error": …}`, with a `code`
//! where a client acts on why ([`crate::Code`]).
//!
//! Every route under `/v1/apps/services/{id}` runs on the service's owner: a node that isn't
//! forwards it there (`Cluster::dispatch`), so the deploy queue, the instances and the live
//! logs are always the owner's. No route checks a token: rolld's gate does (docs/apps/README.md,
//! "Permissions and MCP").

use crate::logs::LogLine;
use crate::model::{By, Trigger};
use crate::audit::Pending;
use roll_auth::stay;
use roll_uploads::Sent;
use crate::{Apps, Audit, Error, lease_key};
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{Extensions, HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use bytes::Bytes;
use serde::Deserialize;
use serde_json::{Value, json};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

type S = State<Arc<Apps>>;
type R = Result<Response, Error>;

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = match &self {
            Error::BadRequest(_) => StatusCode::BAD_REQUEST,
            Error::NotFound(_) => StatusCode::NOT_FOUND,
            Error::Refused(crate::Code::RegionUnavailable, _) => StatusCode::BAD_REQUEST,
            Error::Conflict(_) | Error::Refused(..) => StatusCode::CONFLICT,
            Error::TooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            Error::SignedOut(_) => StatusCode::UNAUTHORIZED,
            Error::Forbidden(_) | Error::StepUpRequired(_) | Error::NotAPerson(_) | Error::ApprovalRequired(..) => StatusCode::FORBIDDEN,
            Error::Unavailable(_) | Error::Full(..) => StatusCode::SERVICE_UNAVAILABLE,
            Error::TooSoon(..) => StatusCode::TOO_MANY_REQUESTS,
            Error::Db(_) | Error::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        if matches!(self, Error::Internal(_)) {
            tracing::warn!(error = %self, "apps: internal error");
        }
        // (A database failure says only its log reference: `Error::Db`.)
        let mut body = json!({ "error": self.to_string() });
        match &self {
            Error::Refused(code, _) => body["code"] = json!(code.as_str()),
            Error::SignedOut(_) => body["code"] = json!("unauthorized"),
            Error::StepUpRequired(_) => body["code"] = json!("step_up_required"),
            Error::NotAPerson(_) => body["code"] = json!(roll_auth::person_only::CODE),
            Error::ApprovalRequired(a) => {
                body["code"] = json!(a.code);
                if let Some(l) = &a.lasting {
                    body["lasting"] = l.clone();
                }
                if let Some(l) = &a.link {
                    body["link"] = json!(l);
                }
            }
            _ => {}
        }
        let mut r = (status, Json(body)).into_response();
        if let Error::TooSoon(secs, _) | Error::Full(secs, _) = &self {
            r.headers_mut().insert(header::RETRY_AFTER, axum::http::HeaderValue::from(*secs));
        }
        r
    }
}

impl From<roll_auth::stay::Refused> for Error {
    fn from(why: roll_auth::stay::Refused) -> Error {
        use roll_auth::stay::Refused;
        match why {
            Refused::Gone => Error::SignedOut(why.to_string()),
            Refused::NotThis => Error::Forbidden(why.to_string()),
            Refused::Unsure => Error::Unavailable(why.to_string()),
        }
    }
}

fn body(b: &Bytes) -> Result<Value, Error> {
    if b.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(b).map_err(|e| Error::BadRequest(format!("invalid body: {e}")))
}

/// A page's answer header: the `after` of the page that follows it. Absent on the last page.
pub const NEXT_AFTER: axum::http::HeaderName = axum::http::HeaderName::from_static("x-roll-next-after");

fn ok<T: serde::Serialize>(v: T) -> R {
    Ok(Json(v).into_response())
}

pub fn router(apps: Arc<Apps>) -> Router {
    let env = "/v1/apps/services/{id}/environments/{env}";
    let service_routes = Router::new()
        .route("/v1/apps/services/{id}", get(get_service).patch(patch_service).delete(delete_service))
        .route("/v1/apps/services/{id}/restore", post(restore_service))
        .route("/v1/apps/services/{id}/links", get(links))
        .route("/v1/apps/services/{id}/activity", get(activity))
        .route("/v1/apps/services/{id}/links/{kind}/{ref}", put(put_link).delete(delete_link))
        .route("/v1/apps/services/{id}/links/{kind}/{ref}/rotate", post(rotate_link))
        .route("/v1/apps/events", get(events))
        .route("/v1/apps/services/{id}/changes", get(changes))
        .route("/v1/apps/projects/{project}/notifications", get(targets).post(add_target))
        .route("/v1/apps/projects/{project}/notifications/me", get(my_notifications).put(set_my_notifications))
        .route("/v1/apps/projects/{project}/limits", get(limits).put(set_limits))
        .route("/v1/apps/projects/{project}/activity", get(project_activity))
        .route("/v1/apps/projects/{project}/signing", get(signing).put(set_signing).delete(delete_signing))
        .route("/v1/apps/projects/{project}/usage", get(project_usage))
        .route("/v1/apps/projects/{project}/drains", get(drains).post(add_drain))
        .route("/v1/apps/projects/{project}/export", post(export_project))
        .route("/v1/apps/projects/{project}/status-page", get(status_page).put(put_status_page).delete(delete_status_page))
        .route("/v1/apps/projects/{project}/board", get(board).put(put_board))
        .route("/v1/apps/projects/{project}/traffic", get(project_traffic))
        .route("/v1/apps/services/{id}/environments/{env}/silences", get(silences).post(add_silence))
        .route("/v1/apps/services/{id}/environments/{env}/silences/{sid}", axum::routing::delete(end_silence))
        .route("/v1/apps/services/{id}/environments/{env}/domains/{host}/configure", post(configure_domain))
        .route("/v1/apps/services/{id}/environments/{env}/domains/{host}/claim", post(claim_domain))
        .route("/v1/apps/projects/{project}/status-page/domain", get(status_domain).post(set_status_domain).delete(delete_status_domain))
        .route("/v1/apps/projects/{project}/status-page/domain/verify", post(verify_status_domain))
        .route("/v1/apps/projects/{project}/status-page/incidents", get(status_incidents).post(post_status_incident))
        .route("/v1/apps/projects/{project}/status-page/incidents/{iid}/updates", post(update_status_incident))
        .route("/v1/apps/projects/{project}/preview-domain", get(preview_domain).post(set_preview_domain).delete(delete_preview_domain))
        .route("/v1/apps/projects/{project}/preview-domain/verify", post(verify_preview_domain))
        .route("/v1/apps/projects/{project}/drains/{did}", axum::routing::delete(delete_drain).patch(update_drain))
        .route("/v1/apps/projects/{project}/drains/{did}/test", post(test_drain))
        .route("/v1/apps/projects/{project}/chat", post(bind_chat))
        .route("/v1/apps/projects/{project}/notifications/{nid}", axum::routing::delete(delete_target).patch(update_target))
        .route("/v1/apps/projects/{project}/notifications/{nid}/test", post(test_target))
        .route("/v1/apps/projects/{project}/notifications/{nid}/deliveries", get(deliveries))
        .route("/v1/apps/projects/{project}/notifications/{nid}/deliveries/{did}/redeliver", post(redeliver))
        .route("/v1/apps/projects/{project}/alerts", get(alerts))
        .route("/v1/apps/projects/{project}/alerts/{aid}", get(alert))
        .route("/v1/apps/projects/{project}/alerts/{aid}/ack", post(ack_alert))
        .route("/v1/apps/services/{id}/registry", put(put_registry).delete(delete_registry))
        .route("/v1/apps/services/{id}/deploys", get(service_deploys))
        .route("/v1/apps/services/{id}/git-login", put(put_git_login).delete(delete_git_login))
        .route("/v1/apps/services/{id}/github", put(put_github).delete(delete_github))
        .route("/v1/apps/services/{id}/environments", get(environments))
        .route("/v1/apps/services/{id}/move", post(move_service))
        .route("/v1/apps/services/{id}/transfer", post(offer_transfer))
        .route("/v1/apps/services/{id}/transfers", get(service_transfers))
        .route("/v1/apps/projects/{project}/transfers", get(project_transfers))
        .route(env, get(get_env).put(put_env).delete(delete_env))
        .route(&format!("{env}/deploys"), get(deploys).post(create_deploy))
        .route(&format!("{env}/registry-login"), post(registry_login))
        .route(&format!("{env}/deploys/{{dep}}"), get(get_deploy))
        .route(&format!("{env}/deploys/{{dep}}/logs"), get(deploy_logs))
        .route(&format!("{env}/deploys/{{dep}}/commits"), get(deploy_commits))
        .route(&format!("{env}/deploys/{{dep}}/image"), get(deploy_image))
        .route(&format!("{env}/deploys/{{dep}}/vulnerabilities"), get(deploy_vulnerabilities))
        .route(&format!("{env}/deploys/{{dep}}/sbom"), get(deploy_sbom))
        .route(&format!("{env}/deploys/{{dep}}/provenance"), get(deploy_provenance))
        .route(&format!("{env}/checks/{{check}}/screenshot"), get(check_screenshot))
        .route(&format!("{env}/checks/{{check}}/trace"), get(check_trace))
        .route(&format!("{env}/deploys/{{dep}}/explain"), post(explain_deploy))
        .route(&format!("{env}/deploys/{{dep}}/approve"), post(approve_deploy))
        .route(&format!("{env}/deploys/{{dep}}/pin"), post(pin_deploy).delete(unpin_deploy))
        .route(&format!("{env}/deploys/{{dep}}/source"), get(deploy_source))
        .route(&format!("{env}/function"), get(function_files))
        .route(&format!("{env}/deploys/{{dep}}/output"), get(deploy_output))
        .route(&format!("{env}/deploys/{{dep}}/rollback"), post(rollback))
        .route(&format!("{env}/views/{{name}}"), get(get_view).put(put_view).delete(delete_view))
        .route(&format!("{env}/deploys/{{dep}}/rollout"), post(rollout_action))
        .route(&format!("{env}/rollback"), post(rollback_previous))
        .route(&format!("{env}/data-rollback"), get(data_rollback))
        .route(&format!("{env}/deploys/{{dep}}/cancel"), post(cancel))
        .route(&format!("{env}/redeploy"), post(redeploy))
        .route(&format!("{env}/config/rotate"), post(rotate_config))
        .route(&format!("{env}/template/rotate"), post(rotate_template))
        .route(&format!("{env}/template/tables"), get(template_tables))
        .route(&format!("{env}/template/tables/{{table}}/columns"), get(template_columns))
        .route(&format!("{env}/template/query"), post(template_query))
        .route(&format!("{env}/template/queries"), get(saved_queries).post(save_query))
        .route(&format!("{env}/template/history"), get(query_history).delete(clear_query_history))
        .route(&format!("{env}/template/queries/{{q}}"), axum::routing::patch(change_saved_query).delete(delete_saved_query))
        .route(&format!("{env}/template/queries/{{q}}/versions"), get(query_versions))
        .route(&format!("{env}/template/queries/{{q}}/versions/{{v}}"), get(query_version))
        .route(&format!("{env}/template/queries/{{q}}/versions/{{v}}/restore"), post(restore_query_version))
        .route(&format!("{env}/template/queries/{{q}}/links"), get(query_links).post(add_query_link))
        .route(&format!("{env}/template/queries/{{q}}/links/{{link}}"), axum::routing::delete(delete_query_link))
        .route(&format!("{env}/push"), get(push_states))
        .route(&format!("{env}/promote"), post(promote))
        .route(&format!("{env}/hook"), post(put_hook).delete(delete_hook))
        .route(&format!("{env}/volume/backups"), get(backups).post(backup_volume))
        .route(&format!("{env}/volume/backups/{{bid}}/restore"), post(restore_volume))
        .route(&format!("{env}/restart"), post(restart))
        .route(&format!("{env}/cache/purge"), post(purge_cache))
        .route(&format!("{env}/instances/{{name}}/restart"), post(restart_instance))
        .route(&format!("{env}/files"), get(read_files).put(write_files))
        .route(&format!("{env}/sleep"), post(sleep))
        .route(&format!("{env}/data/reset"), post(reset_data))
        .route(&format!("{env}/preview-seed"), post(seed_again))
        .route(&format!("{env}/wake"), post(wake))
        .route(&format!("{env}/variables"), get(variables).patch(change_variables))
        .route(&format!("{env}/diff"), get(env_diff))
        .route(&format!("{env}/pending"), get(pending))
        .route(&format!("{env}/variables/values"), get(reveal))
        .route(&format!("{env}/variables/move"), post(move_variables))
        .route(&format!("{env}/logs"), get(env_logs))
        .route(&format!("{env}/metrics"), get(metrics))
        .route(&format!("{env}/advice"), get(advice))
        .route(&format!("{env}/slo"), get(slo))
        .route(&format!("{env}/routes"), get(routes))
        .route(&format!("{env}/analytics"), get(analytics))
        .route(&format!("{env}/visit"), post(visit))
        .route(&format!("{env}/visitors"), get(visitors))
        .route(&format!("{env}/visitors/{{visitor}}"), axum::routing::delete(sign_out_visitor))
        .route(&format!("{env}/fetch"), get(fetch_page).post(send_request))
        .route(&format!("{env}/vitals"), get(vitals))
        .route(&format!("{env}/csp-reports"), get(csp_reports))
        .route(&format!("{env}/app-metrics"), get(app_metrics))
        .route(&format!("{env}/errors"), get(errors))
        .route(&format!("{env}/errors/{{fingerprint}}"), axum::routing::patch(error_state))
        .route(&format!("{env}/forms"), get(forms))
        .route(&format!("{env}/forms/{{form}}/submissions"), get(form_submissions))
        .route(&format!("{env}/forms/{{form}}/submissions/{{sub}}"), axum::routing::delete(delete_form_submission))
        .route(&format!("{env}/traces"), get(traces))
        .route(&format!("{env}/profiles"), get(profiles))
        .route(&format!("{env}/traces/{{trace}}"), get(trace))
        .route(&format!("{env}/usage"), get(usage))
        .route(&format!("{env}/runs"), get(runs).post(run_now))
        .route(&format!("{env}/runs/{{run}}"), get(get_run))
        .route(&format!("{env}/runs/{{run}}/logs"), get(run_logs))
        .route(&format!("{env}/runs/{{run}}/cancel"), post(cancel_run))
        .route(&format!("{env}/shell"), get(shell))
        .route(&format!("{env}/exec"), get(exec))
        .route(&format!("{env}/tunnel"), get(tunnel))
        .route(&format!("{env}/shell/sessions"), post(open_session))
        .route(&format!("{env}/shell/sessions/{{sh}}"), axum::routing::delete(close_session))
        .route(&format!("{env}/shell/sessions/{{sh}}/screen"), get(session_screen))
        .route(&format!("{env}/shell/sessions/{{sh}}/keys"), post(session_keys))
        .route(&format!("{env}/shell/sessions/{{sh}}/resize"), post(session_resize))
        .route(&format!("{env}/private-network"), get(private_network).put(set_private_network).delete(delete_private_network))
        .route(&format!("{env}/data/copy"), post(data_copy))
        .route(&format!("{env}/data/copy/{{copy}}"), get(data_copy_status).delete(data_copy_cancel))
        .route(&format!("{env}/data/copy/{{copy}}/cutover"), post(data_copy_cutover))
        .route(&format!("{env}/sandboxes"), get(sandboxes).post(create_sandbox))
        .route(&format!("{env}/sandboxes/{{sbx}}"), get(get_sandbox).delete(delete_sandbox))
        .route(&format!("{env}/sandboxes/{{sbx}}/exec"), post(sandbox_exec))
        .route(&format!("{env}/sandboxes/{{sbx}}/files"), get(sandbox_get_file).put(sandbox_put_file).layer(DefaultBodyLimit::max(crate::sandboxes::MAX_FILE)))
        .route(&format!("{env}/jobs"), get(jobs).post(start_job))
        .route(&format!("{env}/jobs/{{job}}"), get(get_job))
        .route(&format!("{env}/jobs/{{job}}/logs"), get(job_logs))
        .route(&format!("{env}/jobs/{{job}}/cancel"), post(cancel_job))
        .route(&format!("{env}/domains"), get(domains).post(add_domain))
        .route(&format!("{env}/domains/{{host}}/verify"), post(verify_domain))
        .route(&format!("{env}/domains/{{host}}"), axum::routing::delete(delete_domain).patch(patch_domain))
        .route_layer(axum::middleware::from_fn_with_state(apps.clone(), on_owner))
        // Before the owner: the gateway's mark is the node that took the request's to see.
        .route_layer(axum::middleware::from_fn_with_state(apps.clone(), crate::mcp_env::guard));
    let transfer_routes = Router::new()
        .route("/v1/apps/transfers/{tid}/accept", post(accept_transfer))
        .route("/v1/apps/transfers/{tid}/cancel", post(cancel_transfer))
        .route_layer(axum::middleware::from_fn_with_state(apps.clone(), on_transfer_owner));
    Router::new()
        .route("/v1/apps", get(overview))
        .route("/v1/apps/plan", post(plan))
        .route("/v1/apps/quote", post(quote))
        .route("/v1/apps/ssh", get(ssh_info))
        .route("/v1/apps/regions", get(regions))
        .route("/v1/apps/egress-ips", get(egress_ips))
        .route("/v1/apps/health", get(health))
        .route("/v1/apps/import", post(import))
        // A mail's one-click unsubscribe link: public (rolld's gate lets it through), its signed
        // token the only credential.
        .route("/v1/apps/unsubscribe", get(unsubscribe_page).post(unsubscribe))
        .route("/v1/apps/services", get(list_services).post(create_service))
        .route("/v1/apps/projects/{project}/services", get(project_services).post(create_project_service))
        .merge(service_routes)
        .merge(transfer_routes)
        .with_state(apps.clone())
        .merge(hooks_router(apps))
}

/// Run a service's route on its owner.
async fn on_owner(State(apps): S, req: Request, next: Next) -> Response {
    let Some(raw) = req.uri().path().strip_prefix("/v1/apps/services/").map(|r| r.split('/').next().unwrap_or("").to_string()) else {
        return next.run(req).await;
    };
    // The id as the handlers read it: `svc%5Fx` (a client may encode `_`) is `svc_x`, so one
    // service has one lease and one owner, however its id was spelled.
    let id = percent_encoding::percent_decode_str(&raw).decode_utf8_lossy().into_owned();
    // A deleted service is no service but to restore it or delete it for good.
    let root = req.uri().path().trim_end_matches('/') == format!("/v1/apps/services/{raw}");
    let keeps = (root && req.method() == axum::http::Method::DELETE) || req.uri().path() == format!("/v1/apps/services/{raw}/restore");
    if !keeps {
        let sid = id.clone();
        if let Ok((_, Some(_))) = apps.db(move |s| s.service_any(&sid)).await {
            return Error::NotFound(format!("no service {id}")).into_response();
        }
    }
    let cluster = apps.deps.cluster.clone();
    cluster.dispatch_waiting_with(&lease_key(&id), req, |req, guard| crate::public::answered(guard, next.run(req))).await
}

/// Run a transfer's route on its service's owner (accepting moves the service there). A transfer
/// that isn't known runs here, to its 404.
async fn on_transfer_owner(State(apps): S, req: Request, next: Next) -> Response {
    let Some(tid) = req.uri().path().strip_prefix("/v1/apps/transfers/").and_then(|r| r.split('/').next()).map(|t| percent_encoding::percent_decode_str(t).decode_utf8_lossy().into_owned()) else {
        return next.run(req).await;
    };
    let Ok(t) = apps.db(move |s| s.transfer(&tid)).await else { return next.run(req).await };
    let cluster = apps.deps.cluster.clone();
    cluster.dispatch_waiting_with(&lease_key(&t.service), req, |req, guard| crate::public::answered(guard, next.run(req))).await
}

async fn offer_transfer(State(apps): S, Path(id): Path<String>, ext: Extensions, Json(body): Json<Value>) -> R {
    need_fresh(&ext, "transferring a service")?;
    Ok((StatusCode::CREATED, Json(apps.offer_transfer(&id, body, actor(&ext), recorded_maker(&ext)).await?)).into_response())
}

async fn service_transfers(State(apps): S, Path(id): Path<String>) -> R {
    ok(apps.transfers(Some(&id), None).await?)
}

async fn project_transfers(State(apps): S, Path(project): Path<String>) -> R {
    ok(apps.transfers(None, Some(&project)).await?)
}

async fn accept_transfer(State(apps): S, Path(tid): Path<String>, ext: Extensions) -> R {
    ok(apps.accept_transfer(&tid, [roll_auth::Grant::on(&ext), roll_auth::SessionGrant::on(&ext)], asker(&ext), actor(&ext), &roll_auth::Fixed::on(&ext)).await?)
}

async fn cancel_transfer(State(apps): S, Path(tid): Path<String>, ext: Extensions) -> R {
    ok(apps.cancel_transfer(&tid, actor(&ext)).await?)
}

async fn status_page(State(apps): S, Path(project): Path<String>) -> R {
    ok(apps.get_status_page(&project).await?)
}

async fn put_status_page(State(apps): S, Path(project): Path<String>, b: Bytes) -> R {
    ok(apps.put_status_page(&project, body(&b)?).await?)
}

async fn status_incidents(State(apps): S, Path(project): Path<String>) -> R {
    ok(apps.incidents(&project).await?)
}

async fn post_status_incident(State(apps): S, Path(project): Path<String>, b: Bytes) -> R {
    Ok((StatusCode::CREATED, Json(apps.post_incident(&project, body(&b)?).await?)).into_response())
}

async fn update_status_incident(State(apps): S, Path((project, iid)): Path<(String, String)>, b: Bytes) -> R {
    apps.update_incident(&project, &iid, body(&b)?).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn delete_status_page(State(apps): S, Path(project): Path<String>) -> R {
    apps.delete_status_page(&project).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn preview_domain(State(apps): S, Path(project): Path<String>) -> R {
    ok(apps.preview_domain(&project).await?)
}

async fn set_preview_domain(State(apps): S, Path(project): Path<String>, b: Bytes) -> R {
    Ok((StatusCode::CREATED, Json(apps.set_preview_domain(&project, body(&b)?).await?)).into_response())
}

async fn claim_domain(State(apps): S, Path((id, env, host)): Path<(String, String, String)>) -> R {
    ok(apps.claim_domain(&id, &env, &host).await?)
}

async fn configure_domain(State(apps): S, Path((id, env, host)): Path<(String, String, String)>, ext: Extensions, b: Bytes) -> R {
    ok(apps.configure_domain(&id, &env, &host, body(&b)?, asker(&ext), actor(&ext)).await?)
}

async fn silences(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    ok(apps.silences(&id, &env).await?)
}

async fn add_silence(State(apps): S, Path((id, env)): Path<(String, String)>, b: Bytes) -> R {
    Ok((StatusCode::CREATED, Json(apps.add_silence(&id, &env, body(&b)?).await?)).into_response())
}

async fn end_silence(State(apps): S, Path((id, env, sid)): Path<(String, String, String)>) -> R {
    apps.end_silence(&id, &env, &sid).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn board(State(apps): S, Path(project): Path<String>) -> R {
    ok(apps.board(&project).await?)
}

async fn put_board(State(apps): S, Path(project): Path<String>, b: Bytes) -> R {
    ok(apps.put_board(&project, body(&b)?).await?)
}

#[derive(Deserialize)]
struct TrafficQuery {
    /// Since when (unix ms; default an hour ago).
    since: Option<i64>,
}

/// The calls between a project's services ([`crate::flows`]).
async fn project_traffic(State(apps): S, Path(project): Path<String>, Query(q): Query<TrafficQuery>) -> R {
    ok(apps.project_traffic(&project, q.since).await?)
}

async fn status_domain(State(apps): S, Path(project): Path<String>) -> R {
    ok(apps.status_domain(&project).await?)
}

async fn set_status_domain(State(apps): S, Path(project): Path<String>, b: Bytes) -> R {
    Ok((StatusCode::CREATED, Json(apps.set_status_domain(&project, body(&b)?).await?)).into_response())
}

async fn verify_status_domain(State(apps): S, Path(project): Path<String>) -> R {
    ok(apps.verify_status_domain(&project).await?)
}

async fn delete_status_domain(State(apps): S, Path(project): Path<String>) -> R {
    apps.delete_status_domain(&project).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn verify_preview_domain(State(apps): S, Path(project): Path<String>) -> R {
    ok(apps.verify_preview_domain(&project).await?)
}

async fn delete_preview_domain(State(apps): S, Path(project): Path<String>) -> R {
    apps.delete_preview_domain(&project).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn overview(State(apps): S) -> R {
    let services = apps.services(None).await?;
    let mut o = apps.overview();
    o["services"] = serde_json::to_value(services).expect("JSON");
    ok(o)
}

/// What a service would cost at most, before it's made: `{ run }` as `NewService`'s (checked as
/// it is), answered at this node's prices.
async fn quote(State(apps): S, b: Bytes) -> R {
    let v = body(&b)?;
    let run: crate::model::Run = serde_json::from_value(v.get("run").cloned().unwrap_or_else(|| json!({}))).map_err(|e| Error::BadRequest(format!("run: {e}")))?;
    ok(apps.cfg.prices.quote(&run.normalized()?))
}

/// A project in one file, read (no service made): a roll.toml's `[apps]` and `[databases]`, or
/// a Compose file turned into them, checked as `roll up --all` checks them. The dashboard's import
/// plans against the project with it and makes what's missing through the usual routes.
async fn import(State(apps): S, b: Bytes) -> R {
    use apps_build::project::{VarSpec, compose_to_toml, entry_kind, entry_run, entry_source, parse_project};
    let v = body(&b)?;
    let text = |k: &str| v.get(k).and_then(Value::as_str);
    if [text("roll_toml"), text("compose"), text("render"), text("fly"), text("railway"), text("heroku"), text("procfile")].into_iter().flatten().any(|t| t.len() > 1 << 20) {
        return Err(Error::BadRequest("the file is at most 1 MiB".into()));
    }
    // A repo's own roll.toml (a "deploy to roll" link): its root's, at a revision or its head.
    let from_repo = match text("repo") {
        None => None,
        Some(repo) => {
            let sources = apps.deps.sources.clone().ok_or_else(|| Error::BadRequest("roll code isn't on this node".into()))?;
            let rev = match text("revision") {
                Some(r) => sources.revision(repo, r).await,
                None => sources.resolve(repo, None).await,
            }
            .map_err(|e| Error::BadRequest(format!("{repo}: {e}")))?;
            let bytes = sources.read_file(repo, &rev.sha, "roll.toml").await.map_err(|e| Error::BadRequest(format!("{repo}: {e}")))?;
            let bytes = bytes.ok_or_else(|| Error::BadRequest(format!("{repo} has no roll.toml at its root to deploy from (or one over 64 KiB)")))?;
            if bytes.len() > 1 << 20 {
                return Err(Error::BadRequest("the file is at most 1 MiB".into()));
            }
            Some(String::from_utf8(bytes).map_err(|_| Error::BadRequest(format!("{repo}'s roll.toml isn't UTF-8")))?)
        }
    };
    // A public Git repository's (a "deploy to roll" link for GitHub, GitLab…): its branch's head,
    // or the default one's; the file's folders become services built from the repository.
    let from_git = match text("git") {
        None => None,
        Some(url) => {
            if from_repo.is_some() {
                return Err(Error::BadRequest("give one of repo or git".into()));
            }
            crate::git_source::check_url(url, apps.cfg.allow_private).map_err(Error::BadRequest)?;
            let remote = crate::git_source::Remote::public(apps.cfg.allow_private, url);
            let (sha, branch) = crate::git_source::head(&remote, text("branch")).await.map_err(|e| Error::BadRequest(format!("{url}: {e:#}")))?;
            let bytes = crate::git_source::read_file(&remote, &sha, "roll.toml").await.map_err(|e| Error::BadRequest(format!("{url}: {e:#}")))?;
            let bytes = bytes.ok_or_else(|| Error::BadRequest(format!("{url} has no roll.toml at its root to deploy from")))?;
            Some((url.to_string(), branch, String::from_utf8(bytes).map_err(|_| Error::BadRequest(format!("{url}'s roll.toml isn't UTF-8")))?))
        }
    };
    let (git_url, git_branch) = from_git.as_ref().map(|(u, b, _)| (Some(u.clone()), Some(b.clone()))).unwrap_or_default();
    let repo = text("repo").map(str::to_string);
    let from_repo = from_repo.or(from_git.map(|(_, _, t)| t));
    // Another platform's file (Render's Blueprint, fly.toml, railway.json, Heroku's app.json and
    // Procfile), read as roll.toml with notes on what isn't carried over.
    let platform: Vec<(&str, String)> = ["render", "fly", "railway", "heroku"].into_iter().filter_map(|k| Some((k, text(k)?.to_string()))).collect();
    let procfile = text("procfile").map(str::to_string);
    let given = [from_repo.is_some(), text("roll_toml").is_some(), text("compose").is_some()].into_iter().filter(|b| *b).count() + platform.len();
    if given != 1 {
        return Err(Error::BadRequest("give one of roll_toml, compose, render, fly, railway, heroku (with procfile), repo or git".into()));
    }
    let (toml_text, notes) = match (from_repo, text("roll_toml"), text("compose"), platform.into_iter().next()) {
        (Some(t), _, _, _) => (t, Vec::new()),
        (_, Some(t), _, _) => (t.to_string(), Vec::new()),
        // Off the runtime's threads: a large file is a few hundred milliseconds of parsing.
        (_, _, Some(c), _) => {
            let c = c.to_string();
            tokio::task::spawn_blocking(move || compose_to_toml(&c)).await.map_err(|e| Error::Internal(e.to_string()))?.map_err(|e| Error::BadRequest(e.to_string()))?
        }
        (_, _, _, Some((kind, t))) => tokio::task::spawn_blocking(move || match kind {
            "render" => apps_build::imports::render_to_toml(&t),
            "fly" => apps_build::imports::fly_to_toml(&t),
            "railway" => apps_build::imports::railway_to_toml(&t),
            _ => apps_build::imports::heroku_to_toml(&t, procfile.as_deref()),
        })
        .await
        .map_err(|e| Error::Internal(e.to_string()))?
        .map_err(|e| Error::BadRequest(e.to_string()))?,
        _ => return Err(Error::BadRequest("give one of roll_toml, compose, render, fly, railway, heroku, repo or git".into())),
    };
    let f = parse_project(&toml_text).map_err(|e| Error::BadRequest(e.to_string()))?;
    let apps: serde_json::Map<String, Value> = f
        .apps
        .iter()
        .map(|(n, a)| {
            let source = match entry_kind(a) {
                "repo" => json!({ "kind": "repo", "repo": a.repo, "root": a.root }),
                "git" => json!({ "kind": "git", "url": a.git, "root": a.root }),
                // A template's is its image; the service is made with `template` too.
                "image" => entry_source(a),
                // A folder of the repository the file came from: built from it, at that folder
                // (an upload would need `roll up`, and a link has no checkout to run it in).
                _ if repo.is_some() => json!({ "kind": "repo", "repo": repo, "root": a.root.as_deref().filter(|r| *r != ".") }),
                _ if git_url.is_some() => json!({ "kind": "git", "url": git_url, "root": a.root.as_deref().filter(|r| *r != ".") }),
                _ => json!({ "kind": "upload", "root": a.root.as_deref().unwrap_or(".") }),
            };
            // A folder of a Git URL follows the branch the file was read from.
            let branch = a.branch.clone().or_else(|| (entry_kind(a) == "upload").then(|| git_branch.clone()).flatten());
            let links: Vec<Value> = a.links.iter().map(|l| json!({ "kind": apps_build::project::link_kind(&f, l), "name": l })).collect();
            // What to set as it is, what to make (a secret, once), and what to ask whoever makes it.
            let mut fixed = serde_json::Map::new();
            let (mut generate, mut ask) = (Vec::new(), Vec::new());
            for (k, spec) in &a.variables {
                match spec {
                    VarSpec::Value(val) => {
                        fixed.insert(k.clone(), json!(val));
                    }
                    VarSpec::Generate(_) => generate.push(json!(k)),
                    VarSpec::Ask(q) => ask.push(json!({ "name": k, "ask": q.ask, "default": q.default })),
                }
            }
            // Its other environments: a branch, its own run settings, variables as they are.
            let environments: serde_json::Map<String, Value> = a
                .environments
                .iter()
                .map(|(e, env)| (e.clone(), json!({ "branch": env.branch, "run": env.run.as_ref().map(|t| serde_json::to_value(t).unwrap_or_default()).unwrap_or_else(|| json!({})), "variables": env.variables })))
                .collect();
            let build = a.build.as_ref().map(|t| serde_json::to_value(t).unwrap_or_default()).unwrap_or_else(|| json!({}));
            (n.clone(), json!({ "environments": environments, "source": source, "template": a.template, "branch": branch, "run": entry_run(a), "build": build, "links": links, "variables": fixed, "generate": generate, "ask": ask }))
        })
        .collect();
    ok(json!({ "roll_toml": toml_text, "notes": notes, "apps": apps, "databases": f.databases }))
}

/// `POST /v1/apps/plan`: what a build would detect, for a repo at a revision or for files.
async fn plan(State(apps): S, b: Bytes) -> R {
    let v = body(&b)?;
    let overrides: crate::model::Build = crate::model::merge(&Default::default(), v.get("build"), "build")?;
    if let Some(files) = v.get("files") {
        let map: std::collections::BTreeMap<String, String> = serde_json::from_value(files.clone()).map_err(|e| Error::BadRequest(format!("files: {e}")))?;
        if map.len() > 2000 || map.values().map(String::len).sum::<usize>() > 8 << 20 {
            return Err(Error::BadRequest("files is at most 2000 files and 8 MiB".into()));
        }
        // As a new web service would build (a Procfile's `web:`).
        let o = apps_build::Overrides { process: Some("web".into()), ..overrides.overrides() };
        let p = apps_build::plan(&apps_build::MapTree(map), &o).map_err(|e| Error::BadRequest(e.to_string()))?;
        return ok(p);
    }
    // A roll code repo at a revision, or a public Git URL at its branch's head (fetched as its
    // deploy would fetch it), before anything is made.
    enum From<'a> {
        Repo(Arc<dyn crate::integrations::Sources>, String, String),
        Git(crate::git_source::Remote<'a>, String),
    }
    let from = match (v.get("repo").and_then(Value::as_str), v.get("git").and_then(Value::as_str)) {
        (Some(repo), None) => {
            let sources = apps.deps.sources.clone().ok_or_else(|| Error::BadRequest("roll code isn't on this node".into()))?;
            let rev = match v.get("revision").and_then(Value::as_str) {
                Some(r) => sources.revision(repo, r).await,
                None => sources.resolve(repo, None).await,
            }
            .map_err(|e| Error::BadRequest(format!("{repo}: {e}")))?;
            From::Repo(sources, repo.to_string(), rev.sha)
        }
        (None, Some(url)) => {
            crate::git_source::check_url(url, apps.cfg.allow_private).map_err(Error::BadRequest)?;
            // A private repository's: the login the service would be made with.
            let login = match (v["git_login"]["username"].as_str(), v["git_login"]["password"].as_str()) {
                (Some(u), Some(p)) => Some((u.to_string(), p.to_string())),
                _ => None,
            };
            let remote = crate::git_source::Remote::new(apps.cfg.allow_private, url, login);
            let (sha, _) = crate::git_source::head(&remote, v.get("branch").and_then(Value::as_str)).await.map_err(|e| Error::BadRequest(format!("{url}: {e:#}")))?;
            From::Git(remote, sha)
        }
        _ => return Err(Error::BadRequest("one of repo, git or files is required".into())),
    };
    let dir = apps.cfg.home.join("apps").join("plans").join(crate::model::random(12));
    tokio::fs::create_dir_all(&dir).await.map_err(anyhow::Error::from)?;
    let result = async {
        match &from {
            From::Repo(sources, repo, sha) => sources.materialize(repo, sha, &dir).await?,
            From::Git(remote, sha) => {
                crate::git_source::materialize(remote, sha, &dir).await?;
            }
        }
        // `roots`: the tree's folders that build on their own, to choose one from (a monorepo).
        if v.get("roots") == Some(&Value::Bool(true)) {
            let d = dir.clone();
            let roots = tokio::task::spawn_blocking(move || apps_build::candidates(&apps_build::DirTree::new(d))).await.map_err(|e| Error::Internal(e.to_string()))?;
            return Ok(json!({ "roots": roots }));
        }
        let root = match v.get("root").and_then(Value::as_str) {
            Some(r) => crate::model::in_tree(&dir, "root", r, true)?,
            None => dir.clone(),
        };
        // What a build would use: roll.toml `[app]` over the settings sent, said in the notes.
        use crate::config::Apply;
        let (mut build, mut said) = match crate::config::read(&root)? {
            Some(app) => {
                let (b, _, said) = app.apply(&overrides, &crate::model::Run::default(), None)?;
                (b, said)
            }
            None => (overrides, Vec::new()),
        };
        // As a build does: a root inside a JS workspace plans from the repo's root.
        let mut context = root.clone();
        if let Some(r) = v.get("root").and_then(Value::as_str)
            && build.builder == crate::model::Builder::Auto
            && std::fs::symlink_metadata(root.join("Dockerfile")).is_err()
            && let Some(ws) = apps_build::workspace_app(&apps_build::DirTree::new(&dir), r)
        {
            said.push(ws.note);
            build.build = build.build.or(ws.build);
            build.start = build.start.or(ws.start);
            context = dir.clone();
        }
        // As a new web service would build (a Procfile's `web:`), but from a workspace's root: its
        // Procfile is the repo's.
        let process = (context == root).then(|| "web".to_string());
        let o = apps_build::Overrides { process, ..build.overrides() };
        let p = tokio::task::spawn_blocking(move || apps_build::plan(&apps_build::DirTree::new(context), &o)).await.map_err(|e| Error::Internal(e.to_string()))?;
        p.map(|mut p| {
            p.notes.splice(0..0, said);
            serde_json::to_value(p).expect("JSON")
        })
        .map_err(|e| Error::BadRequest(e.to_string()))
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&dir).await;
    ok(result?)
}

#[derive(Deserialize)]
struct ProjectQuery {
    project: Option<String>,
    /// The deleted services instead, kept for a restore.
    deleted: Option<bool>,
    /// A page: at most this many (1–500; 100 when only `after` is given). Neither: all of them.
    limit: Option<usize>,
    /// The page after this service (the last one of the page before).
    after: Option<String>,
}

async fn list_services(State(apps): S, ext: Extensions, Query(q): Query<ProjectQuery>) -> R {
    if q.deleted == Some(true) {
        return ok(apps.deleted_services(q.project).await?);
    }
    if q.limit.is_some() || q.after.is_some() {
        // A grant's page is cut from the services it may read (a person's token: that their session
        // reads too), so the id below is one of them.
        let (page, next) = apps.services_page(q.project, q.after, q.limit.unwrap_or(100), [roll_auth::Grant::on(&ext), roll_auth::SessionGrant::on(&ext)]).await?;
        let mut resp = Json(page).into_response();
        if let Some(v) = next.and_then(|id| axum::http::HeaderValue::from_str(&id).ok()) {
            resp.headers_mut().insert(NEXT_AFTER, v);
        }
        return Ok(resp);
    }
    ok(apps.services(q.project).await?)
}

async fn project_services(State(apps): S, Path(project): Path<String>) -> R {
    ok(apps.services(Some(project)).await?)
}

async fn create_service(State(apps): S, ext: Extensions, b: Bytes) -> R {
    let b = body(&b)?;
    crate::mcp_env::may_make(&ext, b["name"].as_str().unwrap_or_default())?;
    let values: Vec<&str> = b["variables"].as_object().into_iter().flatten().filter_map(|(_, v)| v.as_str()).collect();
    if let (Some(project), Some(name)) = (b["project"].as_str(), b["name"].as_str())
        && values.iter().any(|v| v.contains("${{"))
    {
        apps.check_references(project, name, crate::model::PRODUCTION, &values, asker(&ext)).await?;
    }
    let mut b = b;
    let site = functions_for(&apps, &ext, &mut b).await?;
    let deploys = b["project"].as_str().is_some_and(|p| may(&ext, &crate::gate_resource(p, None, crate::model::PRODUCTION, false, Some(true)), roll_auth::scope::Action::Deploy));
    let s = apps.create_service(b, actor(&ext), Some(asker(&ext)), deploys).await?;
    keep_functions_for(&apps, site, &s.id).await?;
    Ok((StatusCode::CREATED, Json(s)).into_response())
}

/// `functions_for` in a new service's body ("Run its functions", review 33, finding 3): the site
/// whose functions it runs, the one service its edge paths go to, kept by id
/// ([`crate::store::Store::functions_of`]). Only here, never a `PATCH`: a `functions` build in the
/// site's project, one per site, and where the site has a production it asks what changing
/// production's code asks (its visitors' requests on those paths go there, cookies and all).
async fn functions_for(apps: &Arc<Apps>, ext: &Extensions, b: &mut Value) -> Result<Option<String>, Error> {
    let Some(site) = b.as_object_mut().and_then(|o| o.remove("functions_for")).filter(|v| !v.is_null()) else { return Ok(None) };
    let site = site.as_str().ok_or_else(|| Error::BadRequest("functions_for is the site's service id".into()))?.to_string();
    let svc = apps.service(&site).await?;
    if b["project"].as_str() != Some(svc.project.as_str()) {
        return Err(Error::BadRequest(format!("functions_for: {} is a service of another project", svc.name)));
    }
    if b["build"]["builder"] != "functions" {
        return Err(Error::BadRequest("functions_for: a site's functions are built by the functions builder (build.builder \"functions\")".into()));
    }
    let sid = site.clone();
    if let Some(had) = apps.db(move |s| s.functions_of(&sid)).await? {
        return Err(Error::Conflict(format!("{} runs its functions in {had} already", svc.name)));
    }
    let sid = site.clone();
    if apps.db(move |s| s.environment_if(&sid, crate::model::PRODUCTION)).await?.is_some() {
        check_production_code(apps, ext, &site, "running a site's functions in front of production").await?;
    }
    Ok(Some(site))
}

/// The new service kept as `site`'s functions service ([`functions_for`]); a second made at the
/// same moment isn't (the first stays).
async fn keep_functions_for(apps: &Arc<Apps>, site: Option<String>, id: &str) -> Result<(), Error> {
    if let Some(site) = site {
        let id = id.to_string();
        apps.keep_functions(&site, &id).await?;
    }
    Ok(())
}

async fn create_project_service(State(apps): S, Path(project): Path<String>, ext: Extensions, b: Bytes) -> R {
    let mut v = body(&b)?;
    if let Some(p) = v.get("project").and_then(Value::as_str)
        && p != project
    {
        return Err(Error::BadRequest("project in the body isn't the path's".into()));
    }
    crate::mcp_env::may_make(&ext, v["name"].as_str().unwrap_or_default())?;
    let deploys = may(&ext, &crate::gate_resource(&project, None, crate::model::PRODUCTION, false, Some(true)), roll_auth::scope::Action::Deploy);
    v["project"] = Value::String(project);
    let site = functions_for(&apps, &ext, &mut v).await?;
    let s = apps.create_service(v, actor(&ext), Some(asker(&ext)), deploys).await?;
    keep_functions_for(&apps, site, &s.id).await?;
    Ok((StatusCode::CREATED, Json(s)).into_response())
}

async fn get_service(State(apps): S, Path(id): Path<String>) -> R {
    ok(apps.service(&id).await?)
}

async fn patch_service(State(apps): S, Path(id): Path<String>, ext: Extensions, b: Bytes) -> R {
    let b = body(&b)?;
    crate::mcp_env::may_make(&ext, b["name"].as_str().unwrap_or_default())?;
    let reveals = |on: &roll_auth::scope::Resource| may(&ext, on, roll_auth::scope::Action::Reveal);
    let gate = crate::ProductionCode { what: "changing the code production runs", fresh: need_fresh(&ext, "changing the code production runs"), reveals: &reveals, who: asker(&ext) };
    let s = apps.patch_service(&id, b, actor(&ext), gate).await?;
    apps.settings_changed();
    ok(s)
}

/// 204 for a delete (a restore can follow); a deleted service's delete is for good, and answers
/// what became of its roll secrets folders when it had any (deleted as the caller, or kept and
/// why).
async fn delete_service(State(apps): S, Path(id): Path<String>, ext: Extensions) -> R {
    need_fresh(&ext, "deleting a service")?;
    match apps.delete_service(&id, actor(&ext), asker(&ext), recorded_maker(&ext)).await? {
        Some(v) => ok(v),
        None => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}

async fn restore_service(State(apps): S, Path(id): Path<String>, ext: Extensions) -> R {
    ok(apps.restore_service(&id, actor(&ext)).await?)
}

async fn links(State(apps): S, Path(id): Path<String>) -> R {
    ok(apps.links(&id).await?)
}

#[derive(Deserialize)]
struct ActivityQuery {
    /// Every kind of event, not only the audit trail: the service's timeline.
    all: Option<String>,
    /// Older than this event (its `seq`): the next page back.
    before: Option<i64>,
}

async fn activity(State(apps): S, Path(id): Path<String>, Query(q): Query<ActivityQuery>) -> R {
    ok(apps.activity(&id, truthy(&q.all), q.before).await?)
}

#[derive(Deserialize)]
struct ProjectActivityQuery {
    /// One service's entries (its id).
    service: Option<String>,
    /// One actor's, as entries name them.
    actor: Option<String>,
    /// One kind without `audit.` (`settings`), or the start of several (`drain`).
    action: Option<String>,
    /// Older than this event (its `seq`): the next page back.
    before: Option<i64>,
    limit: Option<usize>,
}

/// A project's audit log: its own changes and every service's, newest first, a page at a time.
async fn project_activity(State(apps): S, Path(project): Path<String>, Query(q): Query<ProjectActivityQuery>) -> R {
    if let Some(a) = &q.action
        && (a.is_empty() || a.len() > 64 || !a.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'.'))
    {
        return Err(Error::BadRequest("action is an audit kind without audit. (settings, variables, drain)".into()));
    }
    let limit = q.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        return Err(Error::BadRequest("limit is 1 to 200".into()));
    }
    let f = crate::store::ActivityFilter { service: q.service, actor: q.actor, action: q.action, before: q.before };
    ok(apps.project_activity(&project, f, limit).await?)
}

async fn put_link(State(apps): S, Path((id, kind, r)): Path<(String, String, String)>, ext: Extensions, b: Bytes) -> R {
    // A link sets production's variables at its next deploy (review 33, finding 5): made or
    // changed where production is, it asks what a variable written there asks.
    let sid = id.clone();
    if apps.db(move |s| s.environment_if(&sid, crate::model::PRODUCTION)).await?.is_some() {
        check_production_code(&apps, &ext, &id, "linking what production's variables come from").await?;
    }
    let entry = Audit::service("link.added", &id, "", actor(&ext), json!({ "kind": kind, "ref": r }));
    let l = apps.put_link(&id, &kind, &r, body(&b)?, Some(entry)).await?;
    // Where the service's variables live in roll secrets, its link's keys go there too, as the
    // caller; refused, roll apps resolves the link there as before (the environment's log says so).
    // A stale session roll secrets asks to confirm it's them is asked the same: the link stays
    // (roll apps resolves it meanwhile), and setting it again once they have keeps it and moves
    // its keys.
    let moved = apps.link_into_folders(&id, &kind, &r, asker(&ext), actor(&ext)).await;
    apps.settings_changed();
    match moved {
        Err(e @ Error::StepUpRequired(_)) => return Err(e),
        Err(e) => tracing::warn!(service = %id, kind = %kind, error = %e, "apps: a new link's keys couldn't go into roll secrets"),
        Ok(()) => {}
    }
    ok(l)
}

/// A template's password changed in its server, stored, and the services that link it redeployed
/// with it; the old one revoked once nothing that linked it before runs (`template_rotate.rs`).
/// 202 while a redeploy is still going.
async fn rotate_template(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions) -> R {
    need_fresh_on(&ext, &env, "rotating production's database password")?;
    let rot = apps.rotate_template(&id, &env, asker(&ext), actor(&ext)).await?;
    Ok((if rot.live { StatusCode::OK } else { StatusCode::ACCEPTED }, Json(rot)).into_response())
}

/// `GET …/template/tables?source=`: a template database's tables (MySQL), collections (MongoDB) or
/// queues (RabbitMQ), read in its live instance (`template_data.rs`), or a linked Postgres'
/// (`pg:<ref>`), read as the caller through roll Postgres' own read-only route (`data_source.rs`).
async fn template_tables(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions, q: Result<Query<DataSourceQuery>, axum::extract::rejection::QueryRejection>) -> R {
    match source_of(q)? {
        crate::data_source::Source::Template => ok(apps.template_tables(&id, &env).await?),
        crate::data_source::Source::Pg(r) => ok(apps.pg_tables(&id, &env, &r, &pg_caller(&apps, &ext)?).await?),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ColumnsQuery {
    /// The table's database (MySQL's schema), when it isn't the app's.
    database: Option<String>,
    /// `template` (the default) or `pg:<ref>`.
    source: Option<String>,
    /// A linked Postgres' schema (`public` when none).
    schema: Option<String>,
}

/// `GET …/template/tables/{table}/columns?database=` (a template's) or `?source=pg:<ref>&schema=`
/// (a linked Postgres'): a table's columns (MySQL, Postgres) or a collection's fields (MongoDB),
/// the Data tab's editor's completion (`template_data.rs`, `data_source.rs`).
async fn template_columns(State(apps): S, Path((id, env, table)): Path<(String, String, String)>, ext: Extensions, Query(q): Query<ColumnsQuery>) -> R {
    match crate::data_source::Source::parse(q.source.as_deref())? {
        crate::data_source::Source::Template if q.schema.is_some() => Err(Error::BadRequest("schema names a linked Postgres' schema (with source pg:<ref>); a template's is database".into())),
        crate::data_source::Source::Template => ok(apps.template_columns(&id, &env, &table, q.database.as_deref()).await?),
        crate::data_source::Source::Pg(_) if q.database.is_some() => Err(Error::BadRequest("a linked Postgres' schema is schema, not database".into())),
        crate::data_source::Source::Pg(r) => ok(apps.pg_columns(&id, &env, &r, q.schema.as_deref().unwrap_or("public"), &table, &pg_caller(&apps, &ext)?).await?),
    }
}

/// Who a linked Postgres' read runs as: the caller, or the 403 for one roll can't run it as.
fn pg_caller(apps: &Apps, ext: &Extensions) -> Result<crate::integrations::Acting, Error> {
    crate::template_data::pg_asker(acting(apps, ext).ok())
}

/// `POST …/template/query {query | saved, limit, format?}`: one read run in a MySQL or MongoDB
/// template's live instance, its rows cut at the limit and 1 MiB. Rows are data: every run that
/// reached the server is audited as `audit.template.queried` (how many came back, or `failed`, and
/// a saved query's id; never the query, which can hold a value). With `format`, the answer is a
/// file to download, streamed past its first MiB (`template_stream.rs`).
async fn template_query(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions, b: Bytes) -> R {
    let ask: crate::template_data::QueryAsk = serde_json::from_slice(&b).map_err(|e| Error::BadRequest(format!("invalid body: {e}")))?;
    let (format, saved) = (ask.format, ask.saved.clone());
    // A linked Postgres' read runs as the caller (`data_source.rs`).
    let who = acting(&apps, &ext).ok();
    match format {
        Some(f) => Ok(download(apps.template_download(&id, &env, ask, actor(&ext), who).await?, f, saved.as_deref().unwrap_or("query"))),
        None => ok(apps.template_query(&id, &env, ask, actor(&ext), opener(&ext), who).await?),
    }
}

/// `?source=`: where a Data tab read runs (`data_source.rs`), the template database by default.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DataSourceQuery {
    source: Option<String>,
}

fn source_of(q: Result<Query<DataSourceQuery>, axum::extract::rejection::QueryRejection>) -> Result<crate::data_source::Source, Error> {
    let Ok(Query(q)) = q else { return Err(Error::BadRequest("takes only source (template or pg:<ref>)".into())) };
    crate::data_source::Source::parse(q.source.as_deref())
}

/// A download as a file: CSV or JSON. A cut CSV's last line says so (`# roll: `), and answered
/// whole, its `X-Roll-Cut` too; streamed, how it ended is its last words (`template_stream.rs`). Never kept by a cache on the way (rows
/// are data; Cloudflare keeps answers by their URL's extension).
fn download(d: crate::template_stream::Download, f: crate::template_data::Format, name: &str) -> Response {
    download_stale(d, f, name, None)
}

/// An answer as JSON, with `stale` (why it's a link's kept result past its `max_age`) when it is.
fn with_stale(a: &crate::template_data::Answer, stale: Option<&str>) -> Value {
    let mut v = serde_json::to_value(a).expect("an answer serializes");
    if let Some(why) = stale {
        v["stale"] = json!(why);
    }
    v
}

/// [`download`], a JSON file saying `stale` when it is.
fn download_stale(d: crate::template_stream::Download, f: crate::template_data::Format, name: &str, stale: Option<&str>) -> Response {
    use crate::template_data::Format;
    use crate::template_stream::Download;
    let name: String = name.chars().map(|c| if c == ' ' { '-' } else { c }).filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')).take(100).collect();
    let name = if name.is_empty() { "query".to_string() } else { name };
    let (kind, ext) = match f {
        Format::Csv => ("text/csv; charset=utf-8", "csv"),
        Format::Json => ("application/json", "json"),
    };
    let headers = [
        (header::CONTENT_TYPE, kind.to_string()),
        (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}.{ext}\"")),
        (header::CACHE_CONTROL, "private, no-store".to_string()),
    ];
    let a = match d {
        Download::Whole(a) => a,
        Download::Streamed(s) => return (headers, axum::body::Body::from_stream(s.body(f))).into_response(),
    };
    let body = match f {
        Format::Csv => crate::template_data::csv(&a),
        Format::Json => with_stale(&a, stale).to_string(),
    };
    let mut r = (headers, body).into_response();
    if let Some(cut) = a.cut {
        let cut = serde_json::to_value(cut).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
        r.headers_mut().insert("x-roll-cut", axum::http::HeaderValue::from_str(&cut).expect("a cut is a word"));
    }
    r
}

/// Whose history `…/template/history` is: the signed-in person, or the one whose own token it is,
/// never a name in the request (an admin reads only their own). Anyone else keeps none: 403
/// `not_a_person`, as rolld's gate answers a grant with no person first (the catalogue's row).
fn history_person(ext: &Extensions) -> Result<String, Error> {
    opener(ext).ok_or(Error::NotAPerson(roll_auth::person_only::QUERY_HISTORY))
}

/// `GET …/template/history`: the caller's own last runs in the environment, newest first, with
/// their text.
async fn query_history(State(apps): S, Path((id, env)): Path<(String, String)>, q: Result<Query<DataSourceQuery>, axum::extract::rejection::QueryRejection>, ext: Extensions) -> R {
    ok(apps.query_history(&id, &env, &source_of(q)?, &history_person(&ext)?).await?)
}

/// `DELETE …/template/history`: the caller's own runs there gone, audited with how many (never a
/// text).
async fn clear_query_history(State(apps): S, Path((id, env)): Path<(String, String)>, q: Result<Query<DataSourceQuery>, axum::extract::rejection::QueryRejection>, ext: Extensions) -> R {
    let (person, source) = (history_person(&ext)?, source_of(q)?);
    let entry = Audit::service("template.history_cleared", &id, &env, actor(&ext), json!({ "source": source.key() }));
    let n = apps.audit_deferred(entry, apps.clear_query_history(&id, &env, &source, &person), |r| r.as_ref().ok().map(|n| vec![("runs", json!(n))])).await?;
    ok(json!({ "deleted": n }))
}

async fn saved_queries(State(apps): S, Path((id, env)): Path<(String, String)>, q: Result<Query<DataSourceQuery>, axum::extract::rejection::QueryRejection>) -> R {
    ok(apps.saved_queries(&id, &env, &source_of(q)?).await?)
}

/// `POST …/template/queries {name, query}`: audited by its id, never its text.
async fn save_query(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions, b: Bytes) -> R {
    let entry = Audit::service("template.query_saved", &id, &env, actor(&ext), json!({}));
    let saved = apps.audit_deferred(entry, apps.save_query(&id, &env, body(&b)?, actor(&ext)), |r| r.as_ref().ok().map(|s| vec![("saved", json!(s.id))])).await?;
    Ok((StatusCode::CREATED, Json(saved)).into_response())
}

/// `PATCH …/template/queries/{q} {name?, query?}`: audited as `template.query_changed` when its
/// text changes (never the text; the version it is now), else `template.query_renamed`.
async fn change_saved_query(State(apps): S, Path((id, env, q)): Path<(String, String, String)>, ext: Extensions, b: Bytes) -> R {
    let v = body(&b)?;
    if v.get("query").is_some() {
        need_fresh_if_linked(&apps, &ext, &id, &env, &q).await?;
    }
    let what = if v.get("query").is_some() { "template.query_changed" } else { "template.query_renamed" };
    let entry = Audit::service(what, &id, &env, actor(&ext), json!({ "saved": q }));
    ok(apps.audit_deferred(entry, apps.change_saved_query(&id, &env, &q, v, actor(&ext)), |r| r.as_ref().ok().map(|s| vec![("version", json!(s.version))])).await?)
}

/// `GET …/template/queries/{q}/versions`: who wrote each earlier text and when, never the text.
async fn query_versions(State(apps): S, Path((id, env, q)): Path<(String, String, String)>) -> R {
    ok(apps.query_versions(&id, &env, &q).await?)
}

/// `GET …/template/queries/{q}/versions/{v}`: one earlier text.
async fn query_version(State(apps): S, Path((id, env, q, v)): Path<(String, String, String, String)>) -> R {
    ok(apps.query_version(&id, &env, &q, &v).await?)
}

/// `POST …/template/queries/{q}/versions/{v}/restore`: the text back to that version's (the one it
/// had kept as a version), audited as `template.query_restored` with the version restored and the
/// version it is now.
async fn restore_query_version(State(apps): S, Path((id, env, q, v)): Path<(String, String, String, String)>, ext: Extensions) -> R {
    need_fresh_if_linked(&apps, &ext, &id, &env, &q).await?;
    let entry = Audit::service("template.query_restored", &id, &env, actor(&ext), json!({ "saved": q, "from": v }));
    ok(apps.audit_deferred(entry, apps.restore_query_version(&id, &env, &q, &v, actor(&ext)), |r| r.as_ref().ok().map(|s| vec![("version", json!(s.version))])).await?)
}

async fn delete_saved_query(State(apps): S, Path((id, env, q)): Path<(String, String, String)>, ext: Extensions) -> R {
    apps.audit_change(Audit::service("template.query_deleted", &id, &env, actor(&ext), json!({ "saved": q })), apps.delete_saved_query(&id, &env, &q)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// A linked query's text changes what its links hand out: as making a link, a step-up (and, at
/// rolld's gate, `admin`; review 28, finding 3).
async fn need_fresh_if_linked(apps: &Arc<Apps>, ext: &Extensions, id: &str, env: &str, q: &str) -> Result<(), Error> {
    if apps.query_links(id, env, q).await?.is_empty() { Ok(()) } else { need_fresh(ext, "changing the text of a saved query its links hand out") }
}

async fn query_links(State(apps): S, Path((id, env, q)): Path<(String, String, String)>) -> R {
    ok(apps.query_links(&id, &env, &q).await?)
}

/// `POST …/template/queries/{q}/links {days?, max_age?}`: a link that runs the saved query for
/// whoever holds it, its path (the token in it) answered once.
async fn add_query_link(State(apps): S, Path((id, env, q)): Path<(String, String, String)>, ext: Extensions, b: Bytes) -> R {
    need_fresh(&ext, "making a link that hands out a saved query's rows")?;
    let entry = Audit::service("template.query_link_made", &id, &env, actor(&ext), json!({ "saved": q }));
    // Who it reads as from now on, asked again on every read (`LinkMakers`).
    let maker = acting(&apps, &ext).map_err(|_| Error::Forbidden("a link reads as whoever made it: sign in, or use a token".into()))?;
    let link = apps.audit_deferred(entry, apps.add_query_link(&id, &env, &q, body(&b)?, actor(&ext), maker), |r| r.as_ref().ok().map(|l| vec![("link", l["id"].clone()), ("expires_at", l["expires_at"].clone())])).await?;
    Ok((StatusCode::CREATED, Json(link)).into_response())
}

async fn delete_query_link(State(apps): S, Path((id, env, q, link)): Path<(String, String, String, String)>, ext: Extensions) -> R {
    apps.audit_change(Audit::service("template.query_link_revoked", &id, &env, actor(&ext), json!({ "saved": q, "link": link })), apps.delete_query_link(&id, &env, &q, &link)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// A new credential for the link, its environments redeployed with it, the old one revoked once
/// nothing runs with it (`rotate.rs`). 202 while a redeploy is still going.
async fn rotate_link(State(apps): S, Path((id, kind, r)): Path<(String, String, String)>, ext: Extensions, b: Bytes) -> R {
    // A link is the service's, production's too.
    need_fresh(&ext, "rotating a link's credential")?;
    // Audited by the rotation itself, once the swap commits.
    // Keys roll secrets issued in the service's folder rotate there as the caller.
    let rot = apps.rotate_link(&id, &kind, &r, if b.is_empty() { json!({}) } else { body(&b)? }, asker(&ext), actor(&ext)).await?;
    Ok((if rot.live { StatusCode::OK } else { StatusCode::ACCEPTED }, Json(rot)).into_response())
}

async fn delete_link(State(apps): S, Path((id, kind, r)): Path<(String, String, String)>, ext: Extensions) -> R {
    // Its keys in the service's roll secrets folders first, as the caller: refused, it stays linked.
    apps.unlink_from_folders(&id, &kind, &r, asker(&ext), actor(&ext)).await?;
    apps.delete_link(&id, &kind, &r, Audit::service("link.removed", &id, "", actor(&ext), json!({ "kind": kind, "ref": r }))).await?;
    apps.settings_changed();
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn update_drain(State(apps): S, Path((project, did)): Path<(String, String)>, ext: Extensions, b: Bytes) -> R {
    ok(apps.update_drain(&project, &did, body(&b)?, actor(&ext)).await?)
}

async fn test_drain(State(apps): S, Path((project, did)): Path<(String, String)>) -> R {
    ok(apps.test_drain(&project, &did).await?)
}

async fn export_project(State(apps): S, Path(project): Path<String>, b: Bytes) -> R {
    ok(apps.export_project(&project, body(&b)?).await?)
}

async fn drains(State(apps): S, Path(project): Path<String>) -> R {
    ok(apps.drains(&project).await?)
}

async fn add_drain(State(apps): S, Path(project): Path<String>, ext: Extensions, b: Bytes) -> R {
    let d = apps.add_drain(&project, body(&b)?, actor(&ext)).await?;
    Ok((StatusCode::CREATED, Json(d)).into_response())
}

async fn delete_drain(State(apps): S, Path((project, id)): Path<(String, String)>, ext: Extensions) -> R {
    apps.delete_drain(&project, &id, actor(&ext)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Deserialize)]
struct MonthQuery {
    month: Option<String>,
}

/// A month's use by service and environment, with this month's projection.
async fn project_usage(State(apps): S, Path(project): Path<String>, Query(q): Query<MonthQuery>) -> R {
    ok(apps.project_usage_view(&project, q.month.as_deref()).await?)
}

async fn signing(State(apps): S, Path(project): Path<String>) -> R {
    ok(apps.signing(&project).await?)
}

async fn set_signing(State(apps): S, Path(project): Path<String>, ext: Extensions, b: Bytes) -> R {
    ok(apps.set_signing(&project, body(&b)?, actor(&ext)).await?)
}

async fn delete_signing(State(apps): S, Path(project): Path<String>, ext: Extensions) -> R {
    apps.delete_signing(&project, actor(&ext)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn limits(State(apps): S, Path(project): Path<String>) -> R {
    ok(apps.limits(&project).await?)
}

async fn set_limits(State(apps): S, Path(project): Path<String>, ext: Extensions, b: Bytes) -> R {
    ok(apps.set_limits(&project, body(&b)?, actor(&ext)).await?)
}

async fn targets(State(apps): S, Path(project): Path<String>) -> R {
    ok(apps.targets(&project).await?)
}

async fn add_target(State(apps): S, Path(project): Path<String>, ext: Extensions, b: Bytes) -> R {
    let t = apps.add_target(&project, body(&b)?, Some(Audit::project("notification.added", &project, actor(&ext), json!({})))).await?;
    Ok((StatusCode::CREATED, Json(t)).into_response())
}

/// A `chat` target: one of roll code's chat installs posting a project's events, with buttons a
/// person presses to act as themselves. A person's call (who administers the install is asked),
/// never a token's.
async fn bind_chat(State(apps): S, Path(project): Path<String>, ext: Extensions, b: Bytes) -> R {
    use crate::integrations::ChatBinder;
    let operator = roll_auth::Operator::on(&ext);
    let by = match (token(&ext), ext.get::<roll_auth::SignedIn>()) {
        (Some(_), _) => None,
        (None, Some(u)) if !operator => Some(ChatBinder::Person(u.user.clone())),
        (None, _) if operator || apps.cfg.open => Some(ChatBinder::Operator),
        _ => None,
    };
    let t = apps.bind_chat(&project, by, body(&b)?, actor(&ext)).await?;
    Ok((StatusCode::CREATED, Json(t)).into_response())
}

/// Who `…/notifications/me` is: the signed-in person, or the person whose own token it is. The
/// operator, and a token that isn't a person's, get no project email: 400.
fn me(ext: &Extensions) -> Result<String, Error> {
    let none = || Error::BadRequest("no person: …/notifications/me is a person's own email (sign in, or use your own token); the operator gets none".into());
    if let Some(g) = token(ext) {
        return g.user.as_deref().filter(|u| u.starts_with("usr_")).map(str::to_string).ok_or_else(none);
    }
    ext.get::<roll_auth::SignedIn>().map(|u| u.user.clone()).ok_or_else(none)
}

async fn my_notifications(State(apps): S, Path(project): Path<String>, ext: Extensions) -> R {
    ok(apps.my_notifications(&project, &me(&ext)?).await?)
}

async fn set_my_notifications(State(apps): S, Path(project): Path<String>, ext: Extensions, b: Bytes) -> R {
    ok(apps.set_my_notifications(&project, &me(&ext)?, body(&b)?).await?)
}

#[derive(Deserialize)]
struct UnsubscribeQuery {
    #[serde(default)]
    t: String,
}

/// A small page of its own (no dashboard, no session), every value escaped.
fn unsubscribe_html(status: StatusCode, heading: &str, lead: &str, form: Option<&str>) -> Response {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let form = form.map_or(String::new(), |t| {
        format!(
            "<form method=\"post\" action=\"?t={}\"><input type=\"hidden\" name=\"List-Unsubscribe\" value=\"One-Click\"><button type=\"submit\">Unsubscribe</button></form>",
            esc(t)
        )
    });
    let page = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><meta name=\"robots\" content=\"noindex\"><title>roll</title>\
         <style>body{{margin:0;font:14px/1.6 -apple-system,BlinkMacSystemFont,'Segoe UI',Helvetica,Arial,sans-serif;background:#000;color:#ededed}}main{{max-width:420px;margin:12vh auto;padding:0 16px}}h1{{font-size:20px;font-weight:600;letter-spacing:-0.04em;margin:0 0 8px}}p{{color:#a1a1a1;margin:0 0 20px}}button{{font:inherit;background:#ededed;color:#000;border:0;border-radius:8px;padding:9px 16px;cursor:pointer}}\
         @media (prefers-color-scheme:light){{body{{background:#fff;color:#0a0a0a}}p{{color:#525252}}button{{background:#0a0a0a;color:#fff}}}}</style></head>\
         <body><main><h1>{}</h1><p>{}</p>{form}</main></body></html>",
        esc(heading),
        esc(lead)
    );
    (status, [(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], page).into_response()
}

fn bad_unsubscribe() -> Response {
    unsubscribe_html(StatusCode::BAD_REQUEST, "This link doesn't work", "It isn't one roll made, or it's expired. Your notification settings in roll change what reaches you.", None)
}

/// `GET /v1/apps/unsubscribe?t=…`: what the link does and a button to do it. A GET never acts
/// (mail scanners open links).
async fn unsubscribe_page(State(apps): S, Query(q): Query<UnsubscribeQuery>) -> Response {
    if apps.unsubscribe_token(&q.t).is_none() {
        return bad_unsubscribe();
    }
    unsubscribe_html(StatusCode::OK, "Unsubscribe from this project's email?", "You won't get roll apps' email notifications from this project. Your notification settings in roll turn them back on.", Some(&q.t))
}

/// `POST /v1/apps/unsubscribe?t=…` (RFC 8058; a mail program's one click, or the page's button):
/// the link's person gets none of the project's email now. The token is the credential and a POST
/// is never a scanner's, so the body isn't read: mail programs send `List-Unsubscribe=One-Click`
/// urlencoded or as `multipart/form-data` (RFC 8058's own example).
async fn unsubscribe(State(apps): S, Query(q): Query<UnsubscribeQuery>) -> Response {
    match apps.unsubscribe(&q.t).await {
        Ok(()) => unsubscribe_html(StatusCode::OK, "You're unsubscribed", "This project's roll apps email won't reach you. Your notification settings in roll turn it back on.", None),
        Err(Error::BadRequest(_)) => bad_unsubscribe(),
        Err(e) => e.into_response(),
    }
}

async fn update_target(State(apps): S, Path((project, nid)): Path<(String, String)>, ext: Extensions, b: Bytes) -> R {
    ok(apps.update_target(&project, &nid, body(&b)?, actor(&ext)).await?)
}

async fn delete_target(State(apps): S, Path((project, nid)): Path<(String, String)>, ext: Extensions) -> R {
    apps.delete_target(&project, &nid, actor(&ext)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn test_target(State(apps): S, Path((project, nid)): Path<(String, String)>, ext: Extensions) -> R {
    ok(apps.test_target(&project, &nid, person(&ext)).await?)
}

async fn deliveries(State(apps): S, Path((project, nid)): Path<(String, String)>) -> R {
    ok(apps.deliveries(&project, &nid).await?)
}

async fn redeliver(State(apps): S, Path((project, nid, did)): Path<(String, String, String)>) -> R {
    ok(apps.redeliver(&project, &nid, &did).await?)
}

#[derive(Deserialize)]
struct AlertsQuery {
    /// `open` (the default), `closed` or `all`.
    state: Option<String>,
    /// Older than this alert's `seq`: the next page.
    before: Option<i64>,
    limit: Option<usize>,
}

async fn alerts(State(apps): S, Path(project): Path<String>, Query(q): Query<AlertsQuery>) -> R {
    let state = crate::store::AlertState::parse(q.state.as_deref())?;
    ok(apps.alerts(&project, state, q.before, q.limit).await?)
}

async fn alert(State(apps): S, Path((project, aid)): Path<(String, String)>) -> R {
    ok(apps.alert(&project, &aid).await?)
}

async fn ack_alert(State(apps): S, Path((project, aid)): Path<(String, String)>, ext: Extensions) -> R {
    ok(apps.ack_alert(&project, &aid, actor(&ext)).await?)
}

#[derive(Deserialize)]
struct EventsQuery {
    after: Option<i64>,
    limit: Option<usize>,
    /// `1`: no events, only the newest cursor (a reader that starts from now).
    latest: Option<u8>,
}

/// `GET /v1/apps/events?after=&limit=`: what happened to services, in order, after a cursor;
/// `next` is the cursor for the following call. `?latest=1` answers only the newest cursor.
async fn events(State(apps): S, Query(q): Query<EventsQuery>) -> R {
    match (q.latest, q.after) {
        (Some(1), None) => {
            let next = apps.db(|s| s.last_event_seq()).await?;
            return ok(json!({ "events": [], "next": next }));
        }
        (Some(1), Some(_)) => return Err(Error::BadRequest("latest=1 starts from now: leave out after".into())),
        (Some(_), _) => return Err(Error::BadRequest("latest is 1 or left out".into())),
        (None, _) => {}
    }
    let after = q.after.unwrap_or(0);
    let limit = q.limit.unwrap_or(100);
    let (events, envs) = apps.db(move |s| Ok((s.events(after, limit)?, s.all_environments()?))).await?;
    let next = events.last().map_or(after, |e| e.seq);
    // A preview's events can quote its app (a failed build's error): marked from outside, as
    // its logs are; an environment that's gone counts as one (it fails closed).
    let lasting: std::collections::HashSet<(String, String)> = envs.into_iter().filter(|e| !e.ephemeral).map(|e| (e.service, e.name)).collect();
    let mut list = serde_json::to_value(&events).map_err(|e| Error::Internal(e.to_string()))?;
    for (v, e) in list.as_array_mut().into_iter().flatten().zip(&events) {
        if !lasting.contains(&(e.service.clone(), e.environment.clone())) {
            mark_outside(v);
        }
    }
    ok(json!({ "events": list, "next": next }))
}

/// `GET /v1/apps/services/{id}/changes`: server-sent `changed` events, one when something about
/// the service changed (a deploy moved, an instance woke or slept, a setting changed), so a page
/// reads it again instead of polling. `ready` first; nothing in them but the event.
async fn changes(State(apps): S, Path(id): Path<String>) -> R {
    apps.service(&id).await?;
    // It ends when the service goes to another owner (as every stream of it does).
    let gone = apps.open_stream(&id).await?;
    let (tx, rx) = tokio::sync::mpsc::channel::<&'static str>(4);
    tokio::spawn(async move {
        let mut sub = apps.subscribe_changes();
        let mut last = apps.instances_digest(&id);
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        if tx.send("ready").await.is_err() {
            return;
        }
        loop {
            let changed = tokio::select! {
                r = sub.recv() => match r {
                    Ok(s) => s == id,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => true,
                    Err(_) => return,
                },
                _ = tick.tick() => {
                    let now = apps.instances_digest(&id);
                    let moved = now != last;
                    last = now;
                    moved
                }
                _ = tx.closed() => return,
                _ = gone.cancelled() => return,
            };
            // A full channel is a viewer behind on ticks it would read as one anyway.
            if changed && let Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) = tx.try_send("changed") {
                return;
            }
        }
    });
    let stream = futures::stream::unfold(rx, |mut rx| async move {
        let e = rx.recv().await?;
        Some((Ok::<_, Infallible>(Event::default().event(e).data("{}")), rx))
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))).into_response())
}

async fn put_git_login(State(apps): S, Path(id): Path<String>, ext: Extensions, b: Bytes) -> R {
    let audit = Audit::service("git_login.set", &id, "", actor(&ext), json!({}));
    let s = apps.put_git_login(&id, body(&b)?, Some(asker(&ext)), Some(audit)).await?;
    ok(s)
}

async fn delete_git_login(State(apps): S, Path(id): Path<String>, ext: Extensions) -> R {
    let s = apps.delete_git_login(&id, actor(&ext)).await?;
    ok(s)
}

async fn put_github(State(apps): S, Path(id): Path<String>, ext: Extensions) -> R {
    let s = apps.put_github(&id, actor(&ext)).await?;
    ok(s)
}

async fn delete_github(State(apps): S, Path(id): Path<String>, ext: Extensions) -> R {
    let s = apps.delete_github(&id, actor(&ext)).await?;
    ok(s)
}

async fn put_registry(State(apps): S, Path(id): Path<String>, ext: Extensions, b: Bytes) -> R {
    let s = apps.put_registry(&id, body(&b)?, Some(Audit::service("registry.set", &id, "", actor(&ext), json!({})))).await?;
    ok(s)
}

async fn delete_registry(State(apps): S, Path(id): Path<String>, ext: Extensions) -> R {
    let s = apps.delete_registry(&id, actor(&ext)).await?;
    ok(s)
}

async fn environments(State(apps): S, Path(id): Path<String>) -> R {
    ok(apps.environments(&id).await?)
}

async fn get_env(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    ok(apps.environment(&id, &env).await?)
}

/// Its `run.push` rules as they stand: lag, deliveries, why one is off.
async fn push_states(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    ok(apps.push_states(&id, &env).await?)
}

/// A new `ROLL_CONFIG_URL` token; the old one reads until a deploy made after it is live.
async fn rotate_config(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions) -> R {
    need_fresh_on(&ext, &env, "rotating production's runtime config address")?;
    apps.environment(&id, &env).await?;
    // One at a time: a second would drop the address running instances still read with.
    let (sid, e) = (id.clone(), env.clone());
    if apps.db(move |s| s.runtime_config_tokens(&sid, &e)).await?.is_some_and(|(_, before)| before.is_some()) {
        return Err(Error::Conflict("the last rotation isn't finished: redeploy, so nothing runs with the address before it, then rotate again".into()));
    }
    let (sid, e) = (id.clone(), env.clone());
    let entry = Audit::service("config.rotated", &id, &env, actor(&ext), json!({}));
    apps.audited([entry], move |s| s.rotate_runtime_config(&sid, &e)?.ok_or_else(|| Error::NotFound(format!("{e} has no runtime config")))).await?;
    ok(apps.environment(&id, &env).await?)
}

async fn put_env(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions, b: Bytes) -> R {
    let put = body(&b)?;
    let operator = roll_auth::Grant::on(&ext).is_none() && ext.get::<roll_auth::SignedIn>().is_none() && (roll_auth::Operator::on(&ext) || apps.cfg.open);
    // Naming another maker is the operator's (roll previews in process), never anyone else's.
    // No token names one, even the operator's own: it would make another's reach its code's.
    if put.get("closed_by").is_some() && !operator {
        return Err(Error::Forbidden("closed_by is the operator's to set (roll previews names its rules' maker)".into()));
    }
    // A preview's key and its trust are roll previews' (it holds the key, and knows whose code it
    // runs): anyone else's would open the preview to whoever holds a key of their own choosing,
    // or let a fork's code register a service worker.
    // CI's issuers too: roll previews resolves its project's `bypass_issuers` (set there by those
    // who may set its access) for each preview; anyone else's would open it to CI of their choosing.
    if (put.get("untrusted").is_some() || put.get("access").is_some_and(|a| a.get("key_sha256").is_some() || a.get("untrusted").is_some() || a.get("bypass_issuers").is_some())) && !operator {
        return Err(Error::Forbidden("untrusted, access.key_sha256, access.untrusted and access.bypass_issuers are the operator's to set (roll previews sets them on its pv- environments)".into()));
    }
    // An environment of a template turned ephemeral is a throwaway preview database (never
    // backed up, deleted with its preview): only the operator (roll previews) makes an existing
    // one so.
    if put.get("ephemeral") == Some(&Value::Bool(true)) && !operator {
        let (sid, e) = (id.clone(), env.clone());
        // A new environment (none yet) is anyone's; a store that can't say refuses.
        match apps.db(move |s| Ok((s.service(&sid)?, s.environment(&sid, &e)?))).await {
            Ok((svc, row)) if svc.template.is_some() && !row.ephemeral => {
                return Err(Error::Forbidden(format!("{env} of {} holds its own data: only roll previews makes an existing environment of a template ephemeral (a throwaway preview database, never backed up)", svc.name)));
            }
            Ok(_) | Err(Error::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
    }
    // Nor does anyone else's `access: null` drop them (a later write would find neither to keep).
    if put.get("access").is_some_and(Value::is_null) && !operator && apps.access(&id, &env).await?.is_some_and(|a| a.key_hash.is_some() || a.untrusted || !a.bypass_issuers.is_empty()) {
        return Err(Error::Forbidden("this preview's access holds its key and trust, which are roll previews' to drop: change its way in instead".into()));
    }
    // A `pv-<id>` environment is roll previews' preview `pv_<id>` (its share links, notes and
    // snapshots find it by that name): only roll previews (the operator, in process) makes one,
    // so no tenant can name an environment after another's preview. A token's or a person's
    // request is a tenant's (rolld's gate lets nothing else in but the operator).
    let tenant = roll_auth::Grant::on(&ext).is_some() || ext.get::<roll_auth::SignedIn>().is_some();
    if env.starts_with("pv-") && tenant {
        let (sid, e) = (id.clone(), env.clone());
        if apps.db(move |s| s.environment(&sid, &e)).await.is_err() {
            return Err(Error::Forbidden(format!("{env}: a pv- environment is roll previews' own (it makes one for each preview)")));
        }
    }
    let before = match apps.environment(&id, &env).await {
        Ok(e) => serde_json::to_value(e).unwrap_or_default(),
        Err(_) => Value::Null,
    };
    if let Some(what) = lowered_gate(&put, &before) {
        need_fresh_on(&ext, &env, what)?;
    }
    if env == crate::model::PRODUCTION
        && !before.is_null()
        && let Some(what) = chooses_production_code(&put, &before)
    {
        check_production_code(&apps, &ext, &id, what).await?;
    }
    if let Some(what) = shares_production_data(&apps, &id, &env, &put, &before).await? {
        check_production_code(&apps, &ext, &id, &what).await?;
    }
    // A new environment starting with another's values reveals them, as `copy_from` does.
    if let Some(from) = put.get("variables_from").and_then(Value::as_str).filter(|f| *f != env && before.is_null()) {
        need_fresh_on(&ext, from, "copying production's variables")?;
        apps.need_fresh_to_reveal(&id, from, asker(&ext)).await?;
    }
    // Its entry is kept with the change's first write and says what changed once it's done (its
    // writes are many), failed part way or not.
    let changed = put.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()).unwrap_or_default();
    let p = Arc::new(Pending::deferred(Audit::service("environment", &id, &env, actor(&ext), json!({ "changed": changed }))));
    let out = apps.audit_scope(p.clone(), apps.put_environment_by(&id, &env, put.clone(), maker(&ext))).await;
    let after = match &out {
        Ok(e) => serde_json::to_value(e).unwrap_or_default(),
        Err(_) => apps.environment(&id, &env).await.ok().and_then(|e| serde_json::to_value(e).ok()).unwrap_or_default(),
    };
    // Its access (a token, a password), runtime config and the like can hold a secret: the trail
    // names them, never what they are.
    let changes = crate::audit::changes(&put, &before, &after, crate::audit::plain_env_key);
    apps.finish_audit(&p, out.is_ok(), Some(vec![("changes", json!(changes))])).await;
    let e = out?;
    apps.settings_changed();
    ok(e)
}

async fn delete_env(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions) -> R {
    need_fresh_on(&ext, &env, "deleting production")?;
    apps.delete_environment(&id, &env, Some(Audit::service("environment.removed", &id, &env, actor(&ext), json!({})))).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(serde::Deserialize)]
struct DeploysQuery {
    /// Made before then (unix ms; the last one's `created_at`): the next page.
    before: Option<i64>,
    status: Option<String>,
    actor: Option<String>,
    /// In its message, or the start of its commit.
    q: Option<String>,
}

impl DeploysQuery {
    fn filter(&self) -> crate::store::DeployFilter {
        crate::store::DeployFilter { status: self.status.clone(), actor: self.actor.clone(), q: self.q.clone() }
    }
}

async fn deploys(State(apps): S, Path((id, env)): Path<(String, String)>, Query(q): Query<DeploysQuery>) -> R {
    ok(apps.deployments_where(&id, Some(&env), q.before, q.filter()).await?)
}

async fn service_deploys(State(apps): S, Path(id): Path<String>, Query(q): Query<DeploysQuery>) -> R {
    ok(apps.deployments_where(&id, None, q.before, q.filter()).await?)
}

/// A person's deploy past a freeze: `X-Roll-Override: 1`, which roll-access makes `admin`
/// (a deploy token can't go past a freeze the team set). The body's `override` is refused, so
/// no caller says it where the gate doesn't read.
fn with_override(mut b: Value, headers: &HeaderMap) -> crate::Result<Value> {
    if b.get("override").is_some() {
        return Err(Error::BadRequest("a freeze's override is the header X-Roll-Override: 1 (admin), not a body field".into()));
    }
    if headers.get("x-roll-override").is_some_and(|v| v == "1")
        && let Some(o) = b.as_object_mut()
    {
        o.insert("override".into(), Value::Bool(true));
    }
    Ok(b)
}

/// The most bytes of a deploy that brings no archive: a revision or an image by name, a message and some switches.
const DEPLOY_JSON: usize = 64 << 10;

/// JSON (`NewDeploy`), or a gzipped tar of the tree (`roll up`).
async fn create_deploy(State(apps): S, Path((id, env)): Path<(String, String)>, mut ext: Extensions, headers: HeaderMap, req: Request) -> R {
    let actor = actor(&ext);
    let ct = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    // Code from outside the service's own source (a tree or an image uploaded, an image the caller
    // names) runs with the environment's values, as an exec's command does: asked the same. The
    // service's own image, and the head of the branch the environment follows, are a plain deploy.
    let archive = ct.starts_with("application/gzip") || ct.starts_with("application/x-gzip") || ct.starts_with("application/x-docker-image");
    // An archive is read only once it's known that it may be deployed.
    let (b, upload) = match archive {
        true => (Bytes::new(), Some(Sent::new(req.into_body()))),
        false => (axum::body::to_bytes(req.into_body(), DEPLOY_JSON).await.map_err(|_| Error::TooLarge(format!("a deploy's body is at most {} KiB, and it has to arrive whole", DEPLOY_JSON >> 10)))?, None),
    };
    let json = if archive { None } else { serde_json::from_slice::<Value>(&b).ok() };
    let outside = archive
        || match json.as_ref().and_then(|v| v.get("image")).and_then(Value::as_str) {
            Some(img) => !matches!(apps.service(&id).await?.source, crate::model::Source::Image { image } if image == img),
            None => false,
        };
    if outside {
        may_bring_code(&apps, &ext, &id, &env).await?;
    }
    // On production, another revision than the head of its branch (any other branch, tag or
    // commit) never went through what lands there: changing the code production runs (review 30,
    // finding 1).
    if env == crate::model::PRODUCTION
        && let Some(rev) = json.as_ref().and_then(|v| v.get("revision")).and_then(Value::as_str).filter(|r| !r.is_empty())
        && !apps.is_branch_head(&id, &env, rev).await
    {
        check_production_code(&apps, &ext, &id, "deploying another revision than its branch's head into production").await?;
    }
    let key = callers_key(&headers)?;
    let upload = match upload {
        Some(sent) => {
            let stored = apps.store_upload(&id, sent, ct.starts_with("application/x-docker-image")).await?;
            // That may have taken minutes: whether they still may is asked anew, and nothing is
            // written before.
            stay::still(&mut ext).await?;
            may_bring_code(&apps, &ext, &id, &env).await?;
            Some(stored)
        }
        None => None,
    };
    let moved = apps.move_variables(&id, &env, asker(&ext), actor.clone(), true).await?;
    // A freeze's override is always the header (roll-access makes it admin); never the body.
    let over = headers.get("x-roll-override").is_some_and(|v| v == "1");
    let d = if ct.starts_with("application/gzip") || ct.starts_with("application/x-gzip") {
        // Percent-encoded UTF-8 (a commit subject isn't ASCII): `roll up` sends it so.
        let message = headers.get("x-roll-message").and_then(|v| v.to_str().ok()).map(|m| percent_encoding::percent_decode_str(m).decode_utf8_lossy().into_owned()).unwrap_or_default();
        let revision = headers.get("x-roll-revision").and_then(|v| v.to_str().ok()).filter(|r| (7..=64).contains(&r.len()) && r.bytes().all(|b| b.is_ascii_hexdigit()));
        let no_cache = headers.get("x-roll-no-cache").is_some_and(|v| v == "1");
        // Built and checked at its own URL, not put live (`roll up --no-traffic`).
        let no_traffic = headers.get("x-roll-no-traffic").is_some_and(|v| v == "1");
        // The checkout's branch (percent-encoded, as the message) and whether its tree had local changes.
        let branch = headers.get("x-roll-branch").and_then(|v| v.to_str().ok()).map(|b| percent_encoding::percent_decode_str(b).decode_utf8_lossy().into_owned()).filter(|b| (1..=255).contains(&b.len()) && !b.chars().any(char::is_control));
        let dirty = headers.get("x-roll-dirty").is_some_and(|v| v == "1");
        apps.deploy(&id, &env, json!({ "message": message, "revision": revision, "branch": branch, "dirty": dirty, "no_cache": no_cache, "no_traffic": no_traffic, "override": over }), By { trigger: Trigger::Upload, actor }, upload, key).await?
    } else if ct.starts_with("application/x-docker-image") {
        // An image built elsewhere (`docker save`'s archive, `roll apps deploy --image-file`).
        let message = headers.get("x-roll-message").and_then(|v| v.to_str().ok()).map(|m| percent_encoding::percent_decode_str(m).decode_utf8_lossy().into_owned()).unwrap_or_default();
        apps.deploy(&id, &env, json!({ "message": message, "image_upload": true, "override": over }), By { trigger: Trigger::Upload, actor }, upload, key).await?
    } else {
        // Boxed: what it checks is a deep future, and a deploy's handler is deep already.
        let body = Box::pin(own_deploy_pinned(&apps, &id, &env, &headers, body(&b)?, true)).await?;
        apps.deploy(&id, &env, with_override(body, &headers)?, By { trigger: Trigger::Manual, actor }, None, key).await?
    };
    apps.note_deploy_person(&id, &env, &d.id, person(&ext)).await;
    apps.lift_hold(&id, &env).await;
    Ok((StatusCode::ACCEPTED, Json(with_move(&d, moved)?)).into_response())
}

/// A push login for the service's image in roll's registry (`roll deploy --local-image`).
async fn registry_login(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions) -> R {
    need_fresh_on(&ext, &env, "getting production's registry login")?;
    // Who pushed it, as the registry shows it: a token by its id (its name is anyone's to
    // choose), and the person it acts for (review 28).
    let pusher = match token(&ext) {
        Some(g) => Some(g.user.as_deref().map_or_else(|| format!("token:{}", g.id), |u| format!("token:{} for {u}", g.id))),
        None => actor(&ext),
    };
    Ok(Json(apps.registry_login(&id, &env, pusher).await?).into_response())
}

/// A deploy's answer, with what moving the environment's variables into roll secrets did on the
/// way (`variables_move`), when there's something to say.
fn with_move<T: serde::Serialize>(d: &T, moved: Option<Value>) -> crate::Result<Value> {
    let mut v = serde_json::to_value(d).map_err(|e| Error::Internal(e.to_string()))?;
    if let (Some(m), Some(o)) = (moved, v.as_object_mut()) {
        o.insert("variables_move".into(), m);
    }
    Ok(v)
}

/// `POST …/variables/move`: the environment's plain variables into the service's own roll secrets
/// folder, as the caller (`Apps::move_variables`).
async fn move_variables(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions) -> R {
    let v = apps.move_variables(&id, &env, asker(&ext), actor(&ext), false).await?;
    ok(v.unwrap_or_else(|| json!({})))
}

/// `GET …/deploys/{dep}/image`: its image as a tar for `docker load`. Layers can hold what the
/// build had (a value baked in): roll secrets' reveal rule, as reading an instance's files.
async fn deploy_image(State(apps): S, Path((id, env, dep)): Path<(String, String, String)>, ext: Extensions) -> R {
    need_fresh_on(&ext, &env, "exporting production's image")?;
    apps.check_secret_reveal(&id, &env, asker(&ext)).await?;
    let (image, tar) = apps.export_deployment_image(&id, &env, &dep).await?;
    apps.audit("image.exported", &id, &env, actor(&ext), json!({ "deployment": dep, "image": image })).await;
    let body = axum::body::Body::from_stream(tokio_util::io::ReaderStream::new(tar));
    let file = format!("attachment; filename=\"{dep}.tar\"");
    Ok(([(header::CONTENT_TYPE, "application/x-tar".to_string()), (header::CONTENT_DISPOSITION, file)], body).into_response())
}

async fn deploy_commits(State(apps): S, Path((id, env, dep)): Path<(String, String, String)>) -> R {
    ok(apps.deploy_commits(&id, &env, &dep).await?)
}

#[derive(Deserialize)]
struct VulnQuery {
    severity: Option<String>,
}

#[derive(Deserialize)]
struct ExplainQuery {
    again: Option<String>,
}

#[derive(Deserialize)]
struct SourceQuery {
    path: Option<String>,
}

async fn deploy_source(State(apps): S, Path((id, env, dep)): Path<(String, String, String)>, Query(q): Query<SourceQuery>) -> R {
    ok(apps.deployment_source(&id, &env, &dep, q.path.as_deref()).await?)
}

/// `GET …/function`: a function's files as its newest upload has them, for the dashboard's editor.
async fn function_files(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    ok(apps.function_files(&id, &env).await?)
}

async fn deploy_output(State(apps): S, Path((id, env, dep)): Path<(String, String, String)>, Query(q): Query<SourceQuery>) -> R {
    ok(apps.deployment_output(&id, &env, &dep, q.path.as_deref()).await?)
}

async fn pin_deploy(State(apps): S, Path((id, env, dep)): Path<(String, String, String)>, ext: Extensions) -> R {
    let d = apps.audit_change(Audit::service("deployment.pinned", &id, &env, actor(&ext), json!({ "deployment": dep })), apps.pin_deployment(&id, &env, &dep, true)).await?;
    ok(d)
}

async fn unpin_deploy(State(apps): S, Path((id, env, dep)): Path<(String, String, String)>, ext: Extensions) -> R {
    let d = apps.audit_change(Audit::service("deployment.unpinned", &id, &env, actor(&ext), json!({ "deployment": dep })), apps.pin_deployment(&id, &env, &dep, false)).await?;
    ok(d)
}

/// A deployment waiting at ready approved by a person (never a token: an agent's or a CI's
/// approval would defeat it); the last approval needed puts it live.
async fn approve_deploy(State(apps): S, Path((id, env, dep)): Path<(String, String, String)>, ext: Extensions) -> R {
    let person = token(&ext).is_none().then(|| person(&ext)).flatten();
    ok(apps.approve(&id, &env, &dep, person).await?)
}

/// A failed deployment explained by the repo owner's model (kept; `?again=1` asks anew).
async fn explain_deploy(State(apps): S, Path((id, env, dep)): Path<(String, String, String)>, Query(q): Query<ExplainQuery>) -> R {
    ok(apps.explain(&id, &env, &dep, truthy(&q.again)).await?)
}

async fn deploy_sbom(State(apps): S, Path((id, env, dep)): Path<(String, String, String)>) -> R {
    let body = apps.sbom(&id, &env, &dep).await?;
    let file = format!("attachment; filename=\"{dep}.cdx.json\"");
    Ok(([(axum::http::header::CONTENT_TYPE, "application/vnd.cyclonedx+json".to_string()), (axum::http::header::CONTENT_DISPOSITION, file)], body).into_response())
}

/// `POST /v1/apps/services/{id}/move {project}`: to another project of the same owner.
async fn move_service(State(apps): S, Path(id): Path<String>, ext: Extensions, Json(body): Json<Value>) -> R {
    Ok(Json(apps.move_service(&id, body, [roll_auth::Grant::on(&ext), roll_auth::SessionGrant::on(&ext)], asker(&ext), actor(&ext), recorded_maker(&ext), &roll_auth::Fixed::on(&ext)).await?).into_response())
}

/// `GET …/deploys/{dep}/provenance`: its image's signed SLSA provenance (a DSSE envelope).
async fn deploy_provenance(State(apps): S, Path((id, env, dep)): Path<(String, String, String)>) -> R {
    Ok(Json(apps.deploy_provenance(&id, &env, &dep).await?).into_response())
}

/// A preview environment's page may be a fork's code (roll previews deploys a pull request's
/// head there): a picture of it is marked as from outside, so roll MCP's lockdown withholds it
/// (`roll_auth::lockdown::OUTSIDE_HEADER`, as roll previews' own pictures are). An environment
/// that can't be read counts as one.
async fn outside(apps: &Arc<Apps>, id: &str, env: &str) -> bool {
    apps.service_env(id, env).await.map(|(_, row)| row.ephemeral).unwrap_or(true)
}

/// An answer that carries a preview's app's own words (its logs, errors, traces, routes, page
/// URLs) marked `outside: true` on it or, for a list, on each item: roll MCP's lockdown then
/// withholds their text, as roll previews' `mark_outside` does for an untrusted preview.
fn mark_outside(v: &mut Value) {
    match v {
        Value::Object(o) => {
            o.insert("outside".into(), Value::Bool(true));
        }
        Value::Array(a) => {
            for item in a.iter_mut() {
                if let Value::Object(o) = item {
                    o.insert("outside".into(), Value::Bool(true));
                }
            }
        }
        _ => {}
    }
}

/// [`ok`], marked from outside for a preview environment ([`outside`]).
async fn ok_marked<T: serde::Serialize>(apps: &Arc<Apps>, id: &str, env: &str, v: T) -> R {
    let mut v = serde_json::to_value(v).map_err(|e| Error::Internal(e.to_string()))?;
    if outside(apps, id, env).await {
        mark_outside(&mut v);
    }
    ok(v)
}

/// `GET …/checks/{check}/screenshot`: a browser check's last failure, as the page looked.
async fn check_screenshot(State(apps): S, Path((id, env, check)): Path<(String, String, String)>) -> R {
    let body = apps.check_failure_file(&id, &env, &check, crate::browser::SCREENSHOT).await?;
    let mut r = ([(axum::http::header::CONTENT_TYPE, "image/png".to_string()), (axum::http::header::CACHE_CONTROL, "no-store".to_string())], body).into_response();
    if outside(&apps, &id, &env).await {
        r.headers_mut().insert(roll_auth::lockdown::OUTSIDE_HEADER, axum::http::HeaderValue::from_static("true"));
    }
    Ok(r)
}

/// `GET …/checks/{check}/trace`: a browser check's last failure's Playwright trace (open it in
/// `npx playwright show-trace` or trace.playwright.dev).
async fn check_trace(State(apps): S, Path((id, env, check)): Path<(String, String, String)>) -> R {
    let body = apps.check_failure_file(&id, &env, &check, crate::browser::TRACE).await?;
    let file = format!("attachment; filename=\"{check}-trace.zip\"");
    let mut r = ([(axum::http::header::CONTENT_TYPE, "application/zip".to_string()), (axum::http::header::CONTENT_DISPOSITION, file)], body).into_response();
    // Its snapshots are the same page's.
    if outside(&apps, &id, &env).await {
        r.headers_mut().insert(roll_auth::lockdown::OUTSIDE_HEADER, axum::http::HeaderValue::from_static("true"));
    }
    Ok(r)
}

async fn deploy_vulnerabilities(State(apps): S, Path((id, env, dep)): Path<(String, String, String)>, Query(q): Query<VulnQuery>) -> R {
    ok(apps.vulnerabilities(&id, &env, &dep, q.severity.as_deref()).await?)
}

async fn get_deploy(State(apps): S, Path((id, env, dep)): Path<(String, String, String)>) -> R {
    ok(apps.deployment(&id, &env, &dep).await?)
}

#[derive(Deserialize)]
struct LogQuery {
    follow: Option<String>,
    tail: Option<usize>,
    since: Option<i64>,
    /// Lines that contain this (any case), from memory and the stored chunks.
    q: Option<String>,
    /// The proxy's access log instead of the runtime's (`http=1`).
    http: Option<String>,
    /// Access lines with this status: `500`, `5xx` or `400-499`.
    status: Option<String>,
    /// Access lines that took at least this long.
    min_ms: Option<u64>,
    /// Access lines of answers roll gave itself, and why (`firewall`, `rate_limit`, `wake`…; `any`:
    /// every one of them).
    by: Option<String>,
    /// Lines made before then (unix ms): reading back through the stored chunks.
    before: Option<i64>,
    /// One instance's lines, or one deployment's, or one stream's (`stdout`, `stderr`, `system`).
    instance: Option<String>,
    deployment: Option<String>,
    stream: Option<String>,
    /// Lines whose app says this level or a worse one (`warn`: warnings, errors, fatal).
    level: Option<String>,
    /// Lines whose fields say so (`level:error user_id:42`; `crate::log_where`).
    #[serde(rename = "where")]
    fields: Option<String>,
}

/// Which access lines `status` and `min_ms` keep (`None`: all of them).
fn http_filter(q: &LogQuery) -> crate::Result<Option<impl Fn(&crate::logs::LogLine) -> bool + Send + Sync + 'static>> {
    if q.status.is_none() && q.min_ms.is_none() && q.by.is_none() {
        return Ok(None);
    }
    let want_by = q.by.clone().filter(|b| !b.trim().is_empty());
    let range = match q.status.as_deref().map(str::trim) {
        None | Some("") => (0, 999),
        Some(s) if s.len() == 3 && s.ends_with("xx") => {
            let d: u16 = s[..1].parse().map_err(|_| Error::BadRequest("status is 500, 5xx or 400-499".into()))?;
            (d * 100, d * 100 + 99)
        }
        Some(s) => match s.split_once('-') {
            Some((a, b)) => (a.trim().parse().map_err(|_| Error::BadRequest("status is 500, 5xx or 400-499".into()))?, b.trim().parse().map_err(|_| Error::BadRequest("status is 500, 5xx or 400-499".into()))?),
            None => {
                let n: u16 = s.parse().map_err(|_| Error::BadRequest("status is 500, 5xx or 400-499".into()))?;
                (n, n)
            }
        },
    };
    let min = q.min_ms.unwrap_or(0);
    Ok(Some(move |l: &crate::logs::LogLine| {
        let v: Value = serde_json::from_str(&l.text).unwrap_or(Value::Null);
        let status = v["status"].as_u64().unwrap_or(0) as u16;
        (range.0..=range.1).contains(&status)
            && v["ms"].as_u64().unwrap_or(0) >= min
            && want_by.as_deref().is_none_or(|b| v["by"].as_str().is_some_and(|got| b == "any" || got == b))
    }))
}

fn truthy(v: &Option<String>) -> bool {
    v.as_deref().is_some_and(|v| matches!(v, "1" | "true" | "yes"))
}

/// Lines as JSON, or (`follow`) as server-sent events: what's there, then what comes.
/// The lines `keep` lets through (none: all), as read and as they come.
type Keep = Option<Box<dyn Fn(&LogLine) -> bool + Send + Sync>>;

/// A follow is a stream of `service`'s ([`Apps::open_stream`]): it ends when the service goes to
/// another owner, so nobody who could read it before reads what it prints (or who visits it) at
/// its new owner's.
async fn stream_log(apps: &Arc<Apps>, service: &str, key: String, q: LogQuery, done: Option<tokio::sync::watch::Receiver<bool>>, keep: Keep) -> R {
    let tail = q.tail.unwrap_or(500).min(crate::logs::RING);
    let raw = q.q.as_deref().map(str::trim).filter(|t| !t.is_empty());
    if raw.is_some_and(|t| t.len() > 200) {
        return Err(Error::BadRequest("q is at most 200 characters".into()));
    }
    // Words, "phrases", -exclusions and OR ([`crate::logs::Search`]).
    let text = raw.and_then(crate::logs::Search::parse);
    let stream = match q.stream.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => None,
        Some(s) => Some(serde_json::from_value::<crate::logs::Stream>(json!(s)).map_err(|_| Error::BadRequest("stream is stdout, stderr, system, http or build".into()))?),
    };
    let level = match q.level.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => None,
        Some(l) => Some(crate::logs::Level::parse(l).ok_or_else(|| Error::BadRequest("level is trace, debug, info, warn, error or fatal".into()))?),
    };
    let fields = match q.fields.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => None,
        Some(w) if w.len() > 1000 => return Err(Error::BadRequest("where is at most 1000 characters".into())),
        Some(w) => Some(crate::log_where::Where::parse(w).map_err(|e| Error::BadRequest(format!("where: {e}")))?),
    };
    // Every filter in one: the route's own (`keep`), then the asker's.
    let (instance, deployment) = (q.instance.clone().filter(|s| !s.is_empty()), q.deployment.clone().filter(|s| !s.is_empty()));
    let narrowed = keep.is_some() || instance.is_some() || deployment.is_some() || stream.is_some() || level.is_some() || fields.is_some();
    let keep: Keep = narrowed.then(|| {
        let k = keep;
        Box::new(move |l: &LogLine| {
            k.as_ref().is_none_or(|k| k(l))
                && instance.as_deref().is_none_or(|i| l.instance.as_deref() == Some(i))
                && deployment.as_deref().is_none_or(|d| l.deployment.as_deref() == Some(d))
                && stream.is_none_or(|s| l.stream == s)
                && level.is_none_or(|min| l.level.is_some_and(|x| x >= min))
                && fields.as_ref().is_none_or(|w| w.matches(&l.text))
        }) as Box<dyn Fn(&LogLine) -> bool + Send + Sync>
    });
    // Read back (a search, a time window, or filtered): memory, then the stored chunks.
    if text.is_some() || q.before.is_some() || (keep.is_some() && !truthy(&q.follow)) {
        let (lines, cut) = apps.logs.read(&key, |l| keep.as_ref().is_none_or(|k| k(l)) && text.as_ref().is_none_or(|t| t.matches(&l.text)), q.since, q.before, tail).await;
        let mut r = Json(lines).into_response();
        if cut {
            r.headers_mut().insert("x-roll-search-truncated", axum::http::HeaderValue::from_static("1"));
        }
        return Ok(r);
    }
    if !truthy(&q.follow) {
        return ok(apps.logs.tail(&key, tail, q.since).await);
    }
    let gone = apps.open_stream(service).await?;
    // A finished build's log is read, not followed: nothing more comes, and following would
    // bring a retired log back into memory.
    let (mut first, mut rx) = match &done {
        Some(d) if *d.borrow() => (Vec::new(), tokio::sync::broadcast::channel(1).1),
        _ => apps.logs.follow(&key, tail),
    };
    if first.is_empty() {
        first = apps.logs.tail(&key, tail, q.since).await;
    }
    if let Some(s) = q.since {
        first.retain(|l| l.t >= s);
    }
    if let Some(k) = &keep {
        first.retain(|l| k(l));
    }
    // It went to another owner as this was asked: what's in the log now may be theirs.
    if gone.is_cancelled() {
        return Err(Error::Conflict("the service moved to another owner".into()));
    }
    // A log that ends (a build, a job, a cron run) says so last, so a follower stops instead of
    // taking the close for a drop and reading it all again.
    let ends = done.is_some();
    let stream = async_stream(first, ends, move |tx| async move {
        let mut done = done;
        loop {
            let next = async {
                match &mut done {
                    Some(d) => {
                        tokio::select! {
                            l = rx.recv() => Some(l),
                            _ = d.wait_for(|v| *v) => None,
                        }
                    }
                    None => Some(rx.recv().await),
                }
            };
            let next = tokio::select! {
                n = next => n,
                _ = gone.cancelled() => None,
            };
            match next {
                Some(Ok(l)) => {
                    if keep.as_ref().is_some_and(|k| !k(&l)) {
                        continue;
                    }
                    if tx.send(l).await.is_err() {
                        return;
                    }
                }
                Some(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                Some(Err(_)) | None => return,
            }
        }
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))).into_response())
}

/// An SSE stream of `first`, then whatever `more` sends, then (`end`) an `end` event.
fn async_stream<F, Fut>(first: Vec<LogLine>, end: bool, more: F) -> impl futures::Stream<Item = Result<Event, Infallible>>
where
    F: FnOnce(tokio::sync::mpsc::Sender<LogLine>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let (tx, rx) = tokio::sync::mpsc::channel(256);
    tokio::spawn(async move {
        for l in first {
            if tx.send(l).await.is_err() {
                return;
            }
        }
        more(tx).await;
    });
    futures::stream::unfold((rx, end), |(mut rx, end)| async move {
        match rx.recv().await {
            Some(l) => Some((Ok(Event::default().data(serde_json::to_string(&l).expect("JSON"))), (rx, end))),
            None if end => Some((Ok(Event::default().event("end").data("end")), (rx, false))),
            None => None,
        }
    })
}

async fn deploy_logs(State(apps): S, Path((id, env, dep)): Path<(String, String, String)>, Query(q): Query<LogQuery>) -> R {
    let d = apps.deployment(&id, &env, &dep).await?;
    // A follower of a build stops when the deploy is done.
    let done = if d.status.pending() {
        let (tx, rx) = tokio::sync::watch::channel(false);
        let (apps2, depid) = (apps.clone(), dep.clone());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let id = depid.clone();
                match apps2.db(move |s| s.deployment(&id)).await {
                    Ok(d) if d.status.pending() => {}
                    _ => break,
                }
                if tx.is_closed() {
                    return;
                }
            }
            // Let the last lines through.
            tokio::time::sleep(Duration::from_millis(200)).await;
            let _ = tx.send(true);
        });
        Some(rx)
    } else {
        let (_tx, rx) = tokio::sync::watch::channel(true);
        Some(rx)
    };
    stream_log(&apps, &id, format!("build:{dep}"), q, done, None).await
}

async fn env_logs(State(apps): S, Path((id, env)): Path<(String, String)>, Query(q): Query<LogQuery>) -> R {
    apps.environment(&id, &env).await?;
    let r = if truthy(&q.http) {
        // The access log, filtered by status and duration when asked (read and followed).
        let keep: Keep = http_filter(&q)?.map(|f| Box::new(f) as Box<dyn Fn(&LogLine) -> bool + Send + Sync>);
        stream_log(&apps, &id, format!("http:{id}/{env}"), q, None, keep).await?
    } else {
        stream_log(&apps, &id, format!("env:{id}/{env}"), q, None, None).await?
    };
    if !outside(&apps, &id, &env).await {
        return Ok(r);
    }
    // A preview's lines are its app's own words: the header on every answer (a followed one
    // too), and each line of a read marked.
    let (mut parts, body) = r.into_parts();
    parts.headers.insert(roll_auth::lockdown::OUTSIDE_HEADER, axum::http::HeaderValue::from_static("true"));
    if !parts.headers.get(axum::http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|t| t.starts_with("application/json")) {
        return Ok(axum::response::Response::from_parts(parts, body));
    }
    let bytes = axum::body::to_bytes(body, 256 << 20).await.map_err(|e| Error::Internal(e.to_string()))?;
    let mut v: Value = serde_json::from_slice(&bytes).map_err(|e| Error::Internal(e.to_string()))?;
    mark_outside(&mut v);
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    Ok(axum::response::Response::from_parts(parts, axum::body::Body::from(serde_json::to_vec(&v).map_err(|e| Error::Internal(e.to_string()))?)))
}

/// Who made a request, for the deployments it makes: what rolld's gate put in its extensions
/// (the operator's token today; on roll-mcp a scoped token's or connection's name,
/// `roll_auth::Grant`). Nothing a client sends is believed.
/// Who acted, for the activity log: a scoped token by its name, a signed-in admin by their user
/// id, else the operator.
/// Who asks, for another product's rule (roll secrets' reveal): what rolld's gate put on it.
fn asker(ext: &Extensions) -> crate::integrations::Asker<'_> {
    crate::integrations::Asker { operator: roll_auth::Operator::on(ext), user: ext.get::<roll_auth::SignedIn>(), grant: roll_auth::Grant::on(ext), mcp: roll_auth::mcp::through_mcp_server(ext) }
}

/// Whether the request may `action` on `on` as well, as rolld's gate decides it: no grant is the
/// operator (an admin, an open daemon); a grant by its rules, and a person's own token within their
/// session too.
fn may(ext: &Extensions, on: &roll_auth::scope::Resource, action: roll_auth::scope::Action) -> bool {
    let allows = |g: &roll_auth::Grant| g.allows(on, action) == roll_auth::scope::Outcome::Allow;
    roll_auth::Grant::on(ext).is_none_or(allows) && roll_auth::SessionGrant::on(ext).is_none_or(allows)
}

/// The token a request was made with, if one was. A signed-in person's request carries a grant
/// too (their memberships' rules, `GrantKind::Session`): that's the person, never a token, so
/// what's a person's call (an approval, binding a chat install) and who an audit entry names go by
/// this, not by a grant being there.
fn token(ext: &Extensions) -> Option<&roll_auth::Grant> {
    roll_auth::Grant::on(ext).filter(|g| g.kind != roll_auth::GrantKind::Session)
}

/// Step-up, roll secrets' rule (docs/secrets.md, "Step-up"; docs/apps/README.md, "Who can do
/// what"): a signed-in person's session must have signed in or confirmed it's them in the last
/// two hours (sudo mode, `roll_auth::SignedIn::fresh_until`, resolved by rolld's gate on every
/// request) for what reads production's values or opens a way into it, lowers its gates or deletes
/// it ([`need_fresh_on`]), and to make a saved query's link, change a linked query's text, rotate
/// a link's credential, or delete or transfer a service. Otherwise 403 `step_up_required`, the body
/// roll secrets answers, so the dashboard's "Confirm it's you" asks and runs the call again.
/// Anything that isn't a session passes: the operator, an open daemon, a token (`rlt_…`,
/// `rlo_…`, whose `SignedIn` the gate adds beside a grant), an agent, a person acted for without a
/// session (an SSH key's login, a chat button).
fn need_fresh(ext: &Extensions, what: &str) -> Result<(), Error> {
    // A person roll acts for without a browser session (`ActAsPerson`: their SSH key, added only
    // from a fresh session as a token is, or a chat button) has no sign-in to be stale.
    let session = ext.get::<roll_auth::SignedIn>().filter(|u| token(ext).is_none() && !u.session.is_empty());
    match session {
        Some(u) if !u.fresh_at(code_sql::now_ms()) => Err(Error::StepUpRequired(format!(
            "confirm it's you first: {what} needs you to have signed in or confirmed it's you in the last two hours (the dashboard asks; GET /v1/accounts/me/reauth says how), then try again"
        ))),
        _ => Ok(()),
    }
}

/// Whether a `PUT` of environment `env` (`before`: as answered, null while it's new) chooses
/// production's data for it, which hands its code production's databases (review 34, product
/// gap 1), so it asks [`Apps::check_production_code`]. Production's is the databases themselves,
/// a preview's roll previews' branch: neither is asked. What it does, for the refusal. Of a
/// service that links data:
/// - `data: "none"` (or null) on a new environment, or on one with data of its own;
/// - a new preview (`pv-`, or `ephemeral`) made with no `data`: it shares unless roll previews
///   branches it, and roll previews asks as the operator, whom the check never stops;
///   `ephemeral` is the caller's to choose, so it isn't let past the check (review of #3046);
/// - a new environment made with no `data` when nothing it links can be branched (a roll tasks
///   tenant only): it keeps sharing production's (review 36, finding 3);
/// - `ephemeral: false` on an ephemeral environment with no data of its own, unless the same
///   `PUT` gives it its own (`data: "branch"`): it becomes a lasting one sharing production's,
///   whose links a preview never got (review 36, finding 2).
async fn shares_production_data(apps: &Arc<Apps>, id: &str, env: &str, put: &Value, before: &Value) -> Result<Option<String>, Error> {
    use crate::model::LinkKind;
    if env == crate::model::PRODUCTION {
        return Ok(None);
    }
    let sid = id.to_string();
    let links = apps.db(move |s| s.links(&sid)).await?;
    let data: std::collections::BTreeSet<LinkKind> = links.into_iter().map(|(k, _, _)| k).filter(|k| *k != LinkKind::Service).collect();
    if data.is_empty() {
        return Ok(None);
    }
    let asked = put.get("data");
    let none = matches!(asked, Some(Value::Null)) || asked.and_then(Value::as_str) == Some("none");
    let own = asked.and_then(Value::as_str) == Some("branch");
    let preview = env.starts_with("pv-") || put.get("ephemeral") == Some(&Value::Bool(true)) || before.get("ephemeral") == Some(&Value::Bool(true));
    let kept = before.get("ephemeral") == Some(&Value::Bool(true)) && put.get("ephemeral") == Some(&Value::Bool(false));
    let branches = data.iter().any(|k| k.branches());
    let shares = match before.is_null() {
        true => none || (asked.is_none() && (preview || !branches)),
        false => (none && before.get("data").is_some()) || (kept && !own && before.get("data").is_none()),
    };
    if !shares {
        return Ok(None);
    }
    Ok(Some(match branches {
        true => format!("sharing production's database with {env} (its code writes production's data, a migration too)"),
        false => format!("sharing production's {} with {env} (it can't be branched: its code reads and changes production's own, its tasks too)", data.iter().map(|k| if *k == LinkKind::Tasks { "tasks tenant" } else { k.as_str() }).collect::<Vec<_>>().join(" and ")),
    }))
}

/// Whether they may deploy code from outside the service's own source into `env`. On production that's choosing the code it runs
/// (review 32, finding 1).
async fn may_bring_code(apps: &Arc<Apps>, ext: &Extensions, id: &str, env: &str) -> Result<(), Error> {
    match env == crate::model::PRODUCTION {
        true => check_production_code(apps, ext, id, "deploying code from outside the service's source into production").await,
        false => apps.check_secret_reveal_if_there(id, env, asker(ext)).await,
    }
}

/// [`Apps::check_production_code`] for this request: a fresh session, `reveal` on production too
/// (`Grant::allows`), and roll secrets' reveal rule there.
async fn check_production_code(apps: &Arc<Apps>, ext: &Extensions, id: &str, what: &str) -> Result<(), Error> {
    let project = apps.service(id).await?.project;
    let reveals = |on: &roll_auth::scope::Resource| may(ext, on, roll_auth::scope::Action::Reveal);
    apps.check_production_code(&project, id, crate::ProductionCode { what, fresh: need_fresh(ext, what), reveals: &reveals, who: asker(ext) }).await
}

/// [`need_fresh`] where `env` is production: whatever reads its values or opens a way into it (a
/// shell, an exec, its files, a tunnel, a sandbox, a job's output, its image, its registry login,
/// a restore of its backup), mints a credential for it (a deploy hook, a rotation), deletes it or
/// lowers one of its gates ([`lowered_gate`]). Streams ask before the upgrade.
fn need_fresh_on(ext: &Extensions, env: &str, what: &str) -> Result<(), Error> {
    if env == roll_auth::scope::PRODUCTION { need_fresh(ext, what) } else { Ok(()) }
}

/// Which of an environment's gates a `PUT` lowers, from what it was (`before`, the environment as
/// answered): fewer approvals, a freeze lifted or changed, its visitors' access changed at all (a
/// new token, password, sign-in or bypass secret is a new way in; `null` none), its address
/// allowlist widened or its firewall changed but for deny rules added, deploys no longer waiting
/// for CI, egress opened, or its visitors mirrored to another environment (set, moved, or a larger
/// share; a split is [`chooses_production_code`]'s). A stale session does none of these on production. (`untrusted` is a
/// `pv-` environment's and the operator's only, so never production's.)
fn lowered_gate(put: &Value, before: &Value) -> Option<&'static str> {
    let n = |v: Option<&Value>| v.and_then(Value::as_u64).unwrap_or(0);
    if put.get("approvals").is_some_and(|a| n(Some(a)) < n(before.get("approvals"))) {
        return Some("lowering production's approvals");
    }
    if put.get("freeze").is_some() && before.get("freeze").is_some_and(|f| !f.is_null()) {
        return Some("changing production's deploy freeze");
    }
    if put.get("access").is_some() {
        return Some("changing who gets into production");
    }
    // Its address allowlist and firewall are who gets in too: whatever may let more in. Keeping
    // more out (an allowlist narrowed to networks it had, a deny rule added) isn't asked, so
    // blocking an address from the logs never waits on a sign-in.
    let list = |v: Option<&Value>| v.and_then(Value::as_array).cloned().unwrap_or_default();
    if let Some(p) = put.get("allow_ips") {
        let (new, old) = (list(Some(p)), list(before.get("allow_ips")));
        // None is everyone: emptied lets everyone in, and from none any list keeps people out.
        let widened = !old.is_empty() && (new.is_empty() || !new.iter().all(|r| old.iter().any(|o| o["cidr"] == r["cidr"])));
        if widened {
            return Some("widening production's address allowlist");
        }
    }
    if let Some(p) = put.get("firewall") {
        let (new, old) = (list(Some(p)), list(before.get("firewall")));
        // Its rules as they were, in order, with deny rules added among them.
        let mut kept = old.iter().peekable();
        let tighter = new.iter().all(|r| if kept.peek() == Some(&r) { kept.next().is_some() } else { r["action"] == "deny" }) && kept.peek().is_none();
        if !tighter {
            return Some("changing production's firewall");
        }
    }
    if put.get("wait_for_ci") == Some(&Value::Bool(false)) && before.get("wait_for_ci") == Some(&Value::Bool(true)) {
        return Some("letting production deploy without waiting for CI");
    }
    // Its visitors' requests sent to another environment (review 30, finding 5): set, moved to
    // another target, or a larger share. Fewer or none isn't asked.
    let widened = |k: &str| {
        put.get(k).filter(|p| !p.is_null()).is_some_and(|p| {
            let old = before.get(k).filter(|o| !o.is_null());
            old.is_none_or(|o| o["environment"] != p["environment"] || n(p.get("percent")) > n(o.get("percent")))
        })
    };
    if widened("mirror") {
        return Some("mirroring production's visitors to another environment");
    }
    let closed = |v: Option<&Value>| v.and_then(|e| e.get("mode")).and_then(Value::as_str) == Some("roll");
    if put.get("egress").is_some() && closed(before.get("egress")) && !closed(put.get("egress")) {
        return Some("opening production's egress");
    }
    None
}

/// What in a `PUT` of production chooses the code it runs, or the code that answers its visitors
/// (reviews 31 and 32), from what it was (`before`, as answered): the branch it follows changed
/// (its head is what a plain deploy builds), or the tags it deploys; a snippet or a route added or
/// changed (HTML in every page it answers; another service answering its paths, cookies and all);
/// its own error or maintenance page set or changed; a runtime config key set or changed; or its
/// visitors split to another environment (set, moved, or a larger share). Removing one isn't
/// asked. Each asks what changing its code asks.
fn chooses_production_code(put: &Value, before: &Value) -> Option<&'static str> {
    let changed = |k: &str| put.get(k).is_some_and(|p| p != before.get(k).unwrap_or(&Value::Null));
    if changed("branch") {
        return Some("changing the branch production follows");
    }
    if changed("deploy_tags") && put.get("deploy_tags").is_some_and(|t| !t.is_null()) {
        return Some("changing the tags production deploys");
    }
    // A list's entries that weren't there.
    let added = |k: &str| {
        let old = before.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
        put.get(k).and_then(Value::as_array).is_some_and(|new| new.iter().any(|n| !old.contains(n)))
    };
    if added("snippets") {
        return Some("changing production's snippets");
    }
    if added("routes") {
        return Some("sending production's paths to another service");
    }
    if let Some(p) = put.get("pages") {
        let page = |v: Option<&Value>, k: &str| v.and_then(|v| v.get(k)).filter(|h| !h.is_null()).cloned();
        if ["error", "maintenance"].iter().any(|k| page(Some(p), k).is_some_and(|h| page(before.get("pages"), k) != Some(h))) {
            return Some("changing production's own pages");
        }
    }
    // Its runtime config is what it reads without a deploy (review 33, finding 4): a key added or
    // changed steers it as a variable does. Removing one isn't asked.
    if let Some(Value::Object(new)) = put.get("config") {
        let old = before.get("config").and_then(Value::as_object);
        if new.iter().any(|(k, v)| old.and_then(|o| o.get(k)) != Some(v)) {
            return Some("changing production's runtime config");
        }
    }
    let n = |v: Option<&Value>| v.and_then(Value::as_u64).unwrap_or(0);
    if let Some(p) = put.get("split").filter(|p| !p.is_null()) {
        let old = before.get("split").filter(|o| !o.is_null());
        if old.is_none_or(|o| o["environment"] != p["environment"] || n(p.get("percent")) > n(o.get("percent"))) {
            return Some("splitting production's visitors to another environment");
        }
    }
    None
}

/// The person who opens a stream (a shell, an exec, a tunnel): a signed-in user, or the person
/// whose own token it is. What they hold open ends when they're cut off ([`crate::cut_off`]).
fn opener(ext: &Extensions) -> Option<String> {
    match token(ext) {
        Some(g) => g.user.as_deref().filter(|u| u.starts_with("usr_")).map(str::to_string),
        None => ext.get::<roll_auth::SignedIn>().map(|u| u.user.clone()),
    }
}

/// The person behind a request: a signed-in user, a user's own token (it acts as them), or the
/// operator (its token or session). What an approval is checked against.
fn person(ext: &Extensions) -> Option<String> {
    if let Some(g) = token(ext) {
        return Some(g.user.as_deref().map(str::to_string).unwrap_or_else(|| "operator".into()));
    }
    if let Some(u) = ext.get::<roll_auth::SignedIn>() {
        return Some(u.user.clone());
    }
    roll_auth::Operator::on(ext).then(|| "operator".to_string())
}

/// Who makes what a request sets up on someone's behalf (a closed environment's placeholders):
/// the token itself when one asks (`token:<id>`: revoking or narrowing it stops what it made, as
/// roll secrets' `maker_reaches` checks), else the signed-in person or the operator.
fn maker(ext: &Extensions) -> Option<String> {
    if let Some(g) = token(ext) {
        return Some(format!("token:{}", g.id));
    }
    person(ext)
}

/// Who asks, recorded for what's done as them later (at their rights then): a deleted service's
/// purge deletes its roll secrets folders as them, and a move's or transfer's left link keys go as
/// whoever made or offered it. As roll secrets' `Caller::made_by` records a maker: the person behind a session
/// or their own token (`usr_…`), a token of nobody's by itself (`token:<grant id>`), or the
/// operator. Only from what rolld's gate put on the request, never from its body.
fn recorded_maker(ext: &Extensions) -> Option<String> {
    if let Some(g) = token(ext) {
        return Some(g.user.as_deref().map_or_else(|| format!("token:{}", g.id), str::to_string));
    }
    person(ext)
}

/// A service's own deploy that the gate let through on what it checked (roll_auth's
/// `OWN_DEPLOY_HEADER`, docs/mcp.md "A service's own deploy"): checked again here, and refused
/// (409 `stale`) when what's live moved or the environment no longer qualifies; then it deploys
/// exactly the commit checked (a deploy, `revision`) and must go live with the settings checked
/// (`expect_vars`), or it fails. Without the header, the body as it came.
async fn own_deploy_pinned(apps: &Arc<Apps>, id: &str, env: &str, headers: &HeaderMap, mut body: Value, deploy: bool) -> crate::Result<Value> {
    let Some(pin) = headers.get(roll_auth::OWN_DEPLOY_HEADER).and_then(|v| v.to_str().ok()) else { return Ok(body) };
    let (sha, active) = pin.split_once(' ').ok_or_else(|| Error::BadRequest("a malformed own-deploy pin".into()))?;
    let state = Box::pin(apps.own_deploy_state(id, env)).await.map_err(|why| Error::Refused(crate::Code::Stale, format!("what roll checked for this deploy moved: {why}; call it again")))?;
    if state.active != active {
        return Err(Error::Refused(crate::Code::Stale, format!("another deployment went live in {env} after roll checked this deploy; call it again")));
    }
    let o = body.as_object_mut().ok_or_else(|| Error::BadRequest("the body is a JSON object".into()))?;
    if deploy {
        o.insert("revision".into(), json!(sha));
    }
    o.insert("expect_vars".into(), json!(state.vars_hash));
    Ok(body)
}

fn actor(ext: &Extensions) -> Option<String> {
    if let Some(g) = token(ext) {
        return Some(format!("token:{}", g.name));
    }
    if let Some(u) = ext.get::<roll_auth::SignedIn>() {
        return Some(u.user.clone());
    }
    roll_auth::Operator::on(ext).then(|| "operator".to_string())
}

/// The `Idempotency-Key` a deploy or a redeploy was sent with. One like those of roll's own deploys
/// is refused: the push it names would be taken for deployed.
fn callers_key(headers: &HeaderMap) -> Result<Option<&str>, Error> {
    let Some(v) = headers.get("idempotency-key") else { return Ok(None) };
    let key = v.to_str().map_err(|_| Error::BadRequest("Idempotency-Key is printable ASCII".into()))?;
    if crate::deploy::own_key(key) {
        return Err(Error::BadRequest(format!("Idempotency-Key {key} can't be used: keys that start with landing:, git:, git-tag:, base: or secrets: are roll's own. Put something of yours in front, such as app:{key}")));
    }
    Ok(Some(key))
}

async fn redeploy(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions, headers: HeaderMap, b: Bytes) -> R {
    let key = callers_key(&headers)?;
    let moved = apps.move_variables(&id, &env, asker(&ext), actor(&ext), true).await?;
    let body = Box::pin(own_deploy_pinned(&apps, &id, &env, &headers, if b.is_empty() { json!({}) } else { body(&b)? }, false)).await?;
    let d = apps.redeploy(&id, &env, with_override(body, &headers)?, actor(&ext), key).await?;
    apps.note_deploy_person(&id, &env, &d.id, person(&ext)).await;
    apps.lift_hold(&id, &env).await;
    Ok((StatusCode::ACCEPTED, Json(with_move(&d, moved)?)).into_response())
}

async fn backups(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    ok(apps.backups(&id, &env).await?)
}

async fn backup_volume(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions) -> R {
    let b = apps.backup_volume(&id, &env).await?;
    apps.audit("volume.backed_up", &id, &env, actor(&ext), json!({ "backup": b.id })).await;
    Ok((StatusCode::CREATED, Json(b)).into_response())
}

async fn restore_volume(State(apps): S, Path((id, env, bid)): Path<(String, String, String)>, ext: Extensions, b: Bytes) -> R {
    // `from`: another environment's backup (seeding staging from production). It hands this
    // environment all of that one's data, so it needs reveal there: rolld's gate decides that
    // (the catalogue's `copies_from(Body("from"))`), with any approval a person gave, before the
    // request reaches the service's owner.
    let o = body(&b)?;
    if let Some(o) = o.as_object() {
        crate::only_fields(o, &["from"])?;
    }
    let from = match o.get("from") {
        None | Some(Value::Null) => None,
        Some(Value::String(f)) => Some(f.clone()),
        Some(_) => return Err(Error::BadRequest("from is another environment's name".into())),
    };
    // Production's data, wherever it goes (another environment, or back over production's own).
    need_fresh_on(&ext, from.as_deref().unwrap_or(&env), "restoring production's backup")?;
    // Another environment's data over production's is choosing what it runs, for an app that runs
    // files from its volume (review 32, finding 5): never a preview's or an untrusted one's.
    if env == crate::model::PRODUCTION
        && let Some(f) = from.as_deref().filter(|f| *f != env)
    {
        apps.check_promote_source(&id, f).await?;
        check_production_code(&apps, &ext, &id, "restoring another environment's volume into production").await?;
    }
    let b = apps.restore_volume(&id, &env, &bid, from.as_deref()).await?;
    apps.audit("volume.restored", &id, &env, actor(&ext), json!({ "backup": b.id, "from": from })).await;
    ok(b)
}

async fn put_hook(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions) -> R {
    need_fresh_on(&ext, &env, "making production's deploy hook")?;
    let v = apps.audit_change(Audit::service("hook.created", &id, &env, actor(&ext), json!({})), apps.put_hook(&id, &env)).await?;
    Ok((StatusCode::CREATED, Json(v)).into_response())
}

async fn delete_hook(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions) -> R {
    apps.audit_change(Audit::service("hook.removed", &id, &env, actor(&ext), json!({})), apps.delete_hook(&id, &env)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(serde::Deserialize)]
struct HookQuery {
    image: Option<String>,
}

/// Deploy hooks and saved queries' links: the URL is the secret, so rolld's gate lets them
/// through to this check (its `RULES`), on the service's owner. Access lines log the route
/// pattern, never the token.
fn hooks_router(apps: Arc<Apps>) -> Router {
    Router::new()
        .route("/v1/apps/hooks/{id}/{env}/{token}", post(run_hook))
        .route("/v1/apps/query-links/{id}/{token}", get(shared_query).head(shared_query_head))

        .route_layer(axum::middleware::from_fn_with_state(apps.clone(), hook_on_owner))
        .with_state(apps)
}

/// The caller is anonymous: only an id shaped like a service's, of a service that exists, is
/// routed to its owner (a made-up one would otherwise have this node take a lease for it).
async fn hook_on_owner(State(apps): S, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let raw = path.strip_prefix("/v1/apps/hooks/").or_else(|| path.strip_prefix("/v1/apps/query-links/")).and_then(|r| r.split('/').next()).unwrap_or("");
    let id = percent_encoding::percent_decode_str(raw).decode_utf8_lossy().into_owned();
    let shaped = id.strip_prefix("svc_").is_some_and(|r| r.len() == 12 && r.bytes().all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b)));
    let sid = id.clone();
    if !shaped || apps.db(move |s| s.service(&sid)).await.is_err() {
        let what = if req.uri().path().starts_with("/v1/apps/hooks/") { "no such hook" } else { "no such link" };
        return Error::NotFound(what.into()).into_response();
    }
    let cluster = apps.deps.cluster.clone();
    cluster.dispatch_waiting_with(&lease_key(&id), req, |req, guard| crate::public::answered(guard, next.run(req))).await
}

/// A link's only parameter: what the rows come as (JSON by default). Anything else is a 400 (a
/// `refresh` too: the Data tab's run is the admin's): the link runs its saved query as it was
/// saved, and nothing its holder sends changes it.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkQuery {
    format: Option<crate::template_data::Format>,
}

/// `GET /v1/apps/query-links/{id}/{token}[?format=csv|json]`: a saved query's rows for whoever
/// holds the link (`template_saved.rs`), kept or run now, how old they are in `Age` (seconds) and
/// `X-Roll-Result-At` (when they were read, in milliseconds). A kept result answered in place of a
/// 409 or a 429 says why in `X-Roll-Stale` (and JSON's `stale`), with `Warning: 110 - "stale"`.
/// Never cached on the way, never sent on as a referrer.
async fn shared_query(State(apps): S, Path((id, token)): Path<(String, String)>, q: Result<Query<LinkQuery>, axum::extract::rejection::QueryRejection>) -> Response {
    use crate::template_saved::LinkRows;
    let Ok(Query(q)) = q else { return Error::BadRequest("a link takes only format (csv or json)".into()).into_response() };
    let r = match apps.shared_query(&id, &token, q.format).await {
        Ok(read) => {
            let stale = read.stale.map(|s| s.as_str());
            let mut r = match read.rows {
                LinkRows::File(d, f) => download_stale(d, f, &read.name, stale),
                LinkRows::Rows(a) => Json(with_stale(&a, stale)).into_response(),
            };
            let age = (code_sql::now_ms() - read.at).max(0) / 1000;
            let h = r.headers_mut();
            h.insert(header::AGE, axum::http::HeaderValue::from(age));
            h.insert("x-roll-result-at", axum::http::HeaderValue::from(read.at));
            if let Some(why) = stale {
                h.insert(header::WARNING, axum::http::HeaderValue::from_static("110 - \"stale\""));
                h.insert("x-roll-stale", axum::http::HeaderValue::from_static(why));
            }
            r
        }
        Err(e) => e.into_response(),
    };
    link_headers(r)
}

/// `HEAD` on a link: whether it's live, without running its query (a link unfurler or a mail
/// scanner sends one for every paste).
async fn shared_query_head(State(apps): S, Path((id, token)): Path<(String, String)>) -> Response {
    link_headers(match apps.query_link_live(&id, &token).await {
        Ok(_) => StatusCode::OK.into_response(),
        Err(e) => e.into_response(),
    })
}

/// A link's answer is never cached on the way, sent on as a referrer, or indexed.
fn link_headers(mut r: Response) -> Response {
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, axum::http::HeaderValue::from_static("private, no-store"));
    h.insert(header::REFERRER_POLICY, axum::http::HeaderValue::from_static("no-referrer"));
    h.insert("x-robots-tag", axum::http::HeaderValue::from_static("noindex"));
    r
}

async fn run_hook(State(apps): S, Path((id, env, token)): Path<(String, String, String)>, Query(q): Query<HookQuery>, ext: Extensions, headers: HeaderMap, req: Request) -> R {
    // The hook first, then what was sent to it.
    apps.hook_live(&id, &env, &token).await?;
    let b = match <Bytes as axum::extract::FromRequest<()>>::from_request(req, &()).await {
        Ok(b) => b,
        Err(e) => return Ok(e.into_response()),
    };
    // A repository's webhook: JSON, or GitHub's default form encoding (`payload=<JSON>`), and
    // the event its platform names. Anything else is a plain deploy.
    let event = ["x-github-event", "x-gitlab-event", "x-event-key"].iter().find_map(|h| headers.get(*h)).and_then(|v| v.to_str().ok()).map(str::to_string);
    let form = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|c| c.starts_with("application/x-www-form-urlencoded"));
    let json = if form {
        url::form_urlencoded::parse(&b).find(|(k, _)| k == "payload").and_then(|(_, v)| serde_json::from_str::<Value>(&v).ok())
    } else {
        serde_json::from_slice::<Value>(&b).ok()
    };
    let payload = match (json.filter(Value::is_object), event) {
        (Some(body), event) => Some(crate::hooks::Webhook { body, event, sender: None }),
        (None, Some(event)) => Some(crate::hooks::Webhook { body: json!({ "event": event }), event: Some(event), sender: None }),
        (None, None) => None,
    };
    // The gate never saw it: who called is in the service's activity, written with the write
    // that makes (or answers) its deployment and naming it; an ignored call has none.
    let address = ext.get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map(|c| c.0.ip().to_string());
    let entry = Audit::service("hook.deployed", &id, &env, Some("deploy hook".into()), json!({ "address": address }));
    let made = Arc::new(Pending::on_made(entry, "deployment"));
    let d = match apps.audit_scope(made, apps.run_hook(&id, &env, &token, q.image, payload)).await? {
        crate::hooks::HookOutcome::Deployed(d) => *d,
        crate::hooks::HookOutcome::Ignored(why) => return ok(json!({ "ignored": why })),
        crate::hooks::HookOutcome::Plain => unreachable!("run_hook deploys a plain call"),
    };
    Ok((StatusCode::ACCEPTED, Json(d)).into_response())
}

async fn promote(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions, headers: HeaderMap, b: Bytes) -> R {
    let o = with_override(body(&b)?, &headers)?;
    // Production's image (what its build baked in) elsewhere, as exporting it is.
    let from = o.get("from").and_then(Value::as_str).unwrap_or("");
    need_fresh_on(&ext, from, "promoting production's image")?;
    // Its image is `from`'s to reveal (review 30, finding 2): the second environment inside the
    // request, as rolld's gate would decide it, and roll secrets' reveal rule there. Asked of
    // every promote, staging → production too: an image holds what its build baked in.
    if !from.is_empty() && from != env {
        if !apps.allowed_on(&id, from, |on| may(&ext, on, roll_auth::scope::Action::Reveal)).await? {
            return Err(Error::Forbidden(format!("promoting copies {from}'s image here, and what its build baked in: it needs reveal on {from}")));
        }
        apps.check_secret_reveal(&id, from, asker(&ext)).await?;
    }
    // Into production, another environment's image runs with production's values: never a
    // preview's or an untrusted one's, and otherwise what any change of production's code asks
    // (review 31, finding 1). Always, landed code too: a build's revision can be an upload's claim.
    if env == crate::model::PRODUCTION && !from.is_empty() && from != env {
        apps.check_promote_source(&id, from).await?;
        check_production_code(&apps, &ext, &id, "promoting another environment's image into production").await?;
    }
    let d = apps.promote(&id, &env, o, actor(&ext)).await?;
    apps.note_deploy_person(&id, &env, &d.id, person(&ext)).await;
    apps.lift_hold(&id, &env).await;
    Ok((StatusCode::ACCEPTED, Json(d)).into_response())
}

async fn rollback(State(apps): S, Path((id, env, dep)): Path<(String, String, String)>, ext: Extensions, headers: HeaderMap, b: Bytes) -> R {
    let o = with_override(body(&b)?, &headers)?;
    if o.get("data") == Some(&Value::Bool(true)) && (o.get("no_traffic").is_some() || o.get("variables").is_some()) {
        return Err(Error::BadRequest("data rolls back what's live with its databases; a view (no_traffic, variables) changes neither".into()));
    }
    // A view with values of its own (roll previews' earlier pushes): never live.
    if let Some(vars) = o.get("variables").filter(|v| !v.is_null()) {
        if o.get("no_traffic") != Some(&Value::Bool(true)) {
            return Err(Error::BadRequest("variables go with no_traffic: true (a view at its own URL; nothing live runs with them)".into()));
        }
        let vars: std::collections::BTreeMap<String, String> = serde_json::from_value(vars.clone()).map_err(|_| Error::BadRequest("variables is {NAME: value}".into()))?;
        let names: Vec<String> = vars.keys().cloned().collect();
        let entry = Audit::service("deploy.view", &id, &env, actor(&ext), json!({ "of": dep, "variables": names }));
        let d = apps.audit_scope(Arc::new(Pending::on_made(entry, "deployment")), apps.rollback_view(&id, &env, &dep, actor(&ext), vars)).await?;
        return Ok((StatusCode::ACCEPTED, Json(d)).into_response());
    }
    if o.get("no_traffic").is_some() {
        return Err(Error::BadRequest("no_traffic on a rollback makes a view, with variables of its own".into()));
    }
    let (keep, over) = (o.get("keep_variables").and_then(Value::as_bool).unwrap_or(false), o.get("override").and_then(Value::as_bool).unwrap_or(false));
    if let Some(dry) = with_data(&o)? {
        return rollback_with_data(&apps, &id, &env, Some(&dep), None, &ext, keep, dry).await;
    }
    let d = apps.rollback(&id, &env, &dep, actor(&ext), keep, over, Some(asker(&ext))).await?;
    Ok((StatusCode::ACCEPTED, Json(d)).into_response())
}

/// Views are roll previews' plumbing for its flows runs (in process, as the operator): no grant
/// or token makes one, and of people only an admin, who acts as the operator.
fn only_operator(apps: &Apps, ext: &Extensions) -> Result<(), Error> {
    let person_ok = ext.get::<roll_auth::SignedIn>().is_none_or(|s| s.admin);
    let operator = roll_auth::Grant::on(ext).is_none() && person_ok && (roll_auth::Operator::on(ext) || apps.cfg.open);
    if !operator {
        return Err(Error::Forbidden("views are roll previews' (the operator's), for its flows runs".into()));
    }
    Ok(())
}

async fn put_view(State(apps): S, Path((id, env, name)): Path<(String, String, String)>, ext: Extensions, b: Bytes) -> R {
    only_operator(&apps, &ext)?;
    let (v, made) = apps.put_view(&id, &env, &name, body(&b)?, actor(&ext)).await?;
    Ok((if made { StatusCode::CREATED } else { StatusCode::OK }, Json(v)).into_response())
}

async fn get_view(State(apps): S, Path((id, env, name)): Path<(String, String, String)>, ext: Extensions) -> R {
    only_operator(&apps, &ext)?;
    ok(apps.get_view(&id, &env, &name).await?)
}

async fn delete_view(State(apps): S, Path((id, env, name)): Path<(String, String, String)>, ext: Extensions) -> R {
    only_operator(&apps, &ext)?;
    apps.delete_view(&id, &env, &name).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Deserialize)]
struct RolloutBody {
    action: crate::model::RolloutAction,
    /// The step the caller saw it held at: a 409 when it's at another by now.
    share: Option<u8>,
}

async fn rollout_action(State(apps): S, Path((id, env, dep)): Path<(String, String, String)>, ext: Extensions, Json(b): Json<RolloutBody>) -> R {
    apps.deployment(&id, &env, &dep).await?;
    apps.rollout_action(&dep, b.action, b.share)?;
    apps.audit("rollout.decided", &id, &env, actor(&ext), json!({ "deployment": dep, "action": format!("{:?}", b.action).to_ascii_lowercase() })).await;
    Ok((StatusCode::ACCEPTED, Json(json!({ "deployment": dep }))).into_response())
}

async fn rollback_previous(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions, b: Bytes) -> R {
    let o = body(&b)?;
    let keep = o.get("keep_variables").and_then(Value::as_bool).unwrap_or(false);
    let from = match o.get("from").filter(|f| !f.is_null()) {
        Some(f) => Some(f.as_str().filter(|f| !f.is_empty() && f.len() <= 80).ok_or_else(|| Error::BadRequest("from is the deployment you saw live (dep_…)".into()))?),
        None => None,
    };
    if let Some(dry) = with_data(&o)? {
        return rollback_with_data(&apps, &id, &env, None, from, &ext, keep, dry).await;
    }
    let d = apps.rollback_previous(&id, &env, actor(&ext), keep, from, Some(asker(&ext))).await?;
    Ok((StatusCode::ACCEPTED, Json(d)).into_response())
}

/// `data: true` on a rollback (and `dry_run`): `Some(dry_run)`; `None` without data.
fn with_data(o: &Value) -> Result<Option<bool>, Error> {
    let flag = |k: &str| match o.get(k) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(Error::BadRequest(format!("{k} is a boolean"))),
    };
    match (flag("data")?, flag("dry_run")?) {
        (true, dry) => Ok(Some(dry)),
        (false, true) => Err(Error::BadRequest("dry_run goes with data: true (it lists what a rollback with its data would rewind)".into())),
        (false, false) => Ok(None),
    }
}

/// Who a request is, for another product's route roll apps calls for them: their own token, a
/// signed-in person (as their session), or the operator (its token, an open daemon). Anyone else
/// is refused: roll apps never calls another product with rights nobody showed. A token's call the
/// gate decided as an agent's stays an agent's.
fn acting(apps: &Apps, ext: &Extensions) -> Result<crate::integrations::Acting, Error> {
    use crate::integrations::Acting;
    if let Some(g) = token(ext) {
        return Ok(match ext.get::<roll_auth::AgentCall>() {
            Some(_) => Acting::Agent(g.id.to_string()),
            None => Acting::Grant(g.id.to_string()),
        });
    }
    if let Some(u) = ext.get::<roll_auth::SignedIn>() {
        return Ok(Acting::Person(u.user.clone()));
    }
    match roll_auth::Operator::on(ext) || apps.cfg.open {
        true => Ok(Acting::Operator),
        false => Err(Error::Forbidden("a rollback with its data calls each database's restore route as you: sign in, or use a token".into())),
    }
}

/// A rollback with its data (`crate::data_rollback`): what it would rewind (`dry_run`), or 202
/// with its record as it began.
#[allow(clippy::too_many_arguments)]
async fn rollback_with_data(apps: &Arc<Apps>, id: &str, env: &str, to: Option<&str>, from: Option<&str>, ext: &Extensions, keep: bool, dry_run: bool) -> R {
    if dry_run {
        return ok(apps.data_rollback_plan(id, env, to, from, &acting(apps, ext)?).await?);
    }
    let d = apps.start_data_rollback(id, env, to, from, acting(apps, ext)?, actor(ext), keep).await?;
    Ok((StatusCode::ACCEPTED, Json(d)).into_response())
}

async fn data_rollback(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    ok(apps.latest_data_rollback(&id, &env).await?)
}

async fn cancel(State(apps): S, Path((id, env, dep)): Path<(String, String, String)>) -> R {
    ok(apps.cancel(&id, &env, &dep).await?)
}

async fn purge_cache(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions, b: Bytes) -> R {
    let v = apps.purge_cache(&id, &env, if b.is_empty() { json!({}) } else { body(&b)? }).await?;
    apps.audit("cache.purged", &id, &env, actor(&ext), v.clone()).await;
    ok(v)
}

async fn restart(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    let e = apps.restart(&id, &env).await?;
    Ok((StatusCode::ACCEPTED, Json(e)).into_response())
}

async fn restart_instance(State(apps): S, Path((id, env, name)): Path<(String, String, String)>, ext: Extensions) -> R {
    let e = apps.restart_instance(&id, &env, &name).await?;
    apps.audit("instance.restarted", &id, &env, actor(&ext), json!({ "instance": name })).await;
    ok(e)
}

async fn sleep(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    ok(apps.sleep(&id, &env).await?)
}

/// `POST …/data/reset`: a preview's template previews emptied and its seed due again (roll
/// previews' reset; [`Apps::reset_preview_data`]).
async fn reset_data(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    ok(apps.reset_preview_data(&id, &env).await?)
}

/// `POST …/preview-seed`: a preview's failed or cancelled seed run again ([`Apps::seed_again`]).
async fn seed_again(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    ok(apps.seed_again(&id, &env).await?)
}

async fn wake(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    ok(apps.wake(&id, &env).await?)
}

/// `GET …/pending`: what the next deploy changes (names, never values).
async fn pending(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    ok(apps.pending(&id, &env).await?)
}

async fn variables(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    ok(apps.variables(&id, &env, None).await?)
}

async fn reveal(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions) -> R {
    need_fresh_on(&ext, &env, "revealing production's variables")?;
    let who = asker(&ext);
    let v = apps.variables(&id, &env, Some(who)).await?;
    apps.audit("variables.revealed", &id, &env, actor(&ext), json!({})).await;
    ok(v)
}

#[derive(Deserialize)]
struct DiffQuery {
    from: String,
}

async fn env_diff(State(apps): S, Path((id, env)): Path<(String, String)>, Query(q): Query<DiffQuery>, ext: Extensions) -> R {
    ok(apps.environment_diff(&id, &env, &q.from, |r, a| may(&ext, r, a)).await?)
}

async fn change_variables(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions, b: Bytes) -> R {
    let mut change = body(&b)?;
    // Another environment's values copied (`copy_from`, `copy`: names): set here as given there.
    if let Some(from) = change.get("copy_from").cloned() {
        let Value::String(from) = from else { return Err(Error::BadRequest("copy_from is another environment's name".into())) };
        if from == env {
            return Err(Error::BadRequest("copy_from is another environment".into()));
        }
        // Copying values is revealing them there: every grant the request carries must reveal in
        // `from`, as apps judges its protection (the gate decided the target only).
        if !apps.allowed_on(&id, &from, |r| may(&ext, r, roll_auth::scope::Action::Reveal)).await? {
            return Err(Error::Forbidden(format!("copying {from}'s variables needs reveal on {from}")));
        }
        // Copying values is revealing them: production's, or a step-up environment's, ask a
        // fresh session as revealing them there does.
        need_fresh_on(&ext, &from, "copying production's variables")?;
        apps.need_fresh_to_reveal(&id, &from, asker(&ext)).await?;
        let names: Vec<String> = change["copy"].as_array().map(|a| a.iter().filter_map(|n| n.as_str().map(str::to_string)).collect()).filter(|n: &Vec<String>| !n.is_empty()).ok_or_else(|| Error::BadRequest("copy is a list of the names to copy".into()))?;
        let copied = apps.copied_variables(&id, &from, &names).await?;
        let o = change.as_object_mut().expect("an object");
        o.remove("copy_from");
        o.remove("copy");
        let set = o.entry("set").or_insert_with(|| json!({}));
        let Some(set) = set.as_object_mut() else { return Err(Error::BadRequest("set is an object of names to values".into())) };
        for (k, v) in copied {
            if set.contains_key(&k) {
                return Err(Error::BadRequest(format!("{k} is both set and copied")));
            }
            set.insert(k, Value::String(v));
        }
    } else if change.get("copy").is_some() {
        return Err(Error::BadRequest("copy needs copy_from, the environment to copy from".into()));
    }
    let values: Vec<&str> = change["set"].as_object().into_iter().flatten().filter_map(|(_, v)| v.as_str()).collect();
    if values.iter().any(|v| v.contains("${{")) {
        let svc = apps.service(&id).await?;
        apps.check_references(&svc.project, &svc.name, &env, &values, asker(&ext)).await?;
    }
    // Names only: a value never reaches the trail.
    let set: Vec<String> = change["set"].as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
    let entry = Audit::service("variables", &id, &env, actor(&ext), json!({ "set": set, "unset": change["unset"], "seal": change["seal"] }));
    // Any write of production's variables chooses what its code runs as (`NODE_OPTIONS`,
    // `LD_PRELOAD`, `JAVA_TOOL_OPTIONS` steer the runtime itself): what changing production's code
    // asks, from a person or a token (review 31, finding 2; roll secrets asks step-up of a write
    // into a step-up environment too, #2806). Other environments' are as they were. Asked last, just
    // before the write: what's wrong with the change itself is said first.
    if env == crate::model::PRODUCTION {
        check_production_code(&apps, &ext, &id, "changing production's variables").await?;
    }
    let deploys = apps.allowed_on(&id, &env, |on| may(&ext, on, roll_auth::scope::Action::Deploy)).await?;
    let v = apps.audit_change(entry, apps.change_variables(&id, &env, change.clone(), Some(asker(&ext)), deploys)).await?;
    apps.settings_changed();
    ok(v)
}

#[derive(Deserialize)]
struct Window {
    minutes: Option<i64>,
    days: Option<i64>,
    /// `prometheus`: the metrics as a scraper reads them.
    format: Option<String>,
}

async fn slo(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    ok(apps.slo_report(&id, &env).await?)
}

async fn metrics(State(apps): S, Path((id, env)): Path<(String, String)>, Query(w): Query<Window>) -> R {
    // For a scraper (Prometheus, Grafana Agent): the last finished minute as gauges.
    if w.format.as_deref() == Some("prometheus") {
        let text = apps.metrics_prometheus(&id, &env).await?;
        return Ok(([(axum::http::header::CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")], text).into_response());
    }
    ok(apps.metrics(&id, &env, w.minutes.unwrap_or(60)).await?)
}

/// `GET …/routes?minutes=`: errors and latency by route, from the access log (`crate::traffic`).
#[derive(serde::Deserialize)]
struct TraceQuery {
    minutes: Option<i64>,
    min_ms: Option<u64>,
}

async fn traces(State(apps): S, Path((id, env)): Path<(String, String)>, Query(q): Query<TraceQuery>) -> R {
    ok_marked(&apps, &id, &env, apps.traces(&id, &env, q.minutes.unwrap_or(60), q.min_ms.unwrap_or(0)).await?).await
}

#[derive(Deserialize)]
struct VitalsQuery {
    minutes: Option<i64>,
}

#[derive(Deserialize)]
struct ProfilesQuery {
    #[serde(rename = "type")]
    kind: Option<String>,
    minutes: Option<i64>,
    deployment: Option<String>,
    format: Option<String>,
}

/// `GET …/profiles?type=cpu|heap&minutes=&deployment=&format=`: the environment's merged
/// profile ([`crate::profiles`]): a flamegraph, or with `format=pprof` the pprof itself.
async fn profiles(State(apps): S, Path((id, env)): Path<(String, String)>, Query(q): Query<ProfilesQuery>) -> R {
    let kind = match q.kind.as_deref() {
        None => crate::pprof::Kind::Cpu,
        Some(k) => crate::pprof::Kind::parse(k).ok_or_else(|| Error::BadRequest("type is cpu or heap".into()))?,
    };
    let (minutes, deployment) = (q.minutes.unwrap_or(60), q.deployment.as_deref().filter(|d| !d.is_empty()));
    match q.format.as_deref() {
        None | Some("json") => ok_marked(&apps, &id, &env, apps.profiles(&id, &env, kind, minutes, deployment).await?).await,
        Some("pprof") => {
            let body = apps.profiles_pprof(&id, &env, kind, minutes, deployment).await?;
            let file = format!("attachment; filename=\"{}-{}.pb.gz\"", env, kind.as_str());
            let mut r = ([(axum::http::header::CONTENT_TYPE, "application/octet-stream".to_string()), (axum::http::header::CONTENT_DISPOSITION, file), (axum::http::header::CACHE_CONTROL, "no-store".to_string())], body).into_response();
            // Its frames' names are the app's own words, as the JSON answer's are.
            if outside(&apps, &id, &env).await {
                r.headers_mut().insert(roll_auth::lockdown::OUTSIDE_HEADER, axum::http::HeaderValue::from_static("true"));
            }
            Ok(r)
        }
        Some(_) => Err(Error::BadRequest("format is json or pprof".into())),
    }
}

async fn error_state(State(apps): S, Path((id, env, fp)): Path<(String, String, String)>, ext: Extensions, b: Bytes) -> R {
    let entry = Audit::service("error.state", &id, &env, actor(&ext), json!({ "fingerprint": fp }));
    let out = apps.audit_deferred(entry, apps.set_error_state(&id, &env, &fp, body(&b)?), |o| Some(vec![("state", o.as_ref().map_or(Value::Null, |o| o["state"].clone()))])).await?;
    ok(out)
}

async fn errors(State(apps): S, Path((id, env)): Path<(String, String)>, Query(q): Query<VitalsQuery>) -> R {
    ok_marked(&apps, &id, &env, apps.errors(&id, &env, q.minutes.unwrap_or(1440)).await?).await
}

async fn forms(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    ok(apps.forms(&id, &env).await?)
}

#[derive(Deserialize)]
struct SubmissionsQuery {
    limit: Option<usize>,
    before: Option<String>,
}

/// A form's submissions in the clear: what people sent (a reveal, as variables' values are).
async fn form_submissions(State(apps): S, Path((id, env, form)): Path<(String, String, String)>, Query(q): Query<SubmissionsQuery>, ext: Extensions) -> R {
    let v = apps.form_submissions(&id, &env, &form, q.limit.unwrap_or(50), q.before).await?;
    apps.audit("forms.read", &id, &env, actor(&ext), json!({ "form": form })).await;
    ok(v)
}

async fn delete_form_submission(State(apps): S, Path((id, env, form, sub)): Path<(String, String, String, String)>, ext: Extensions) -> R {
    let entry = Audit::service("forms.deleted", &id, &env, actor(&ext), json!({ "form": form, "submission": sub }));
    apps.audit_change(entry, apps.delete_form_submission(&id, &env, &form, &sub)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn app_metrics(State(apps): S, Path((id, env)): Path<(String, String)>, Query(q): Query<VitalsQuery>) -> R {
    ok(apps.app_metrics(&id, &env, q.minutes.unwrap_or(60)).await?)
}

async fn vitals(State(apps): S, Path((id, env)): Path<(String, String)>, Query(q): Query<VitalsQuery>) -> R {
    ok_marked(&apps, &id, &env, apps.vitals(&id, &env, q.minutes.unwrap_or(1440)).await?).await
}

async fn csp_reports(State(apps): S, Path((id, env)): Path<(String, String)>, Query(q): Query<VitalsQuery>) -> R {
    ok_marked(&apps, &id, &env, apps.csp_reports(&id, &env, q.minutes.unwrap_or(1440)).await?).await
}

#[derive(Deserialize)]
struct VisitBody {
    to: String,
    /// The SHA-256 the environment's host gave the browser it sent here (`state`): the ticket
    /// opens only in that browser.
    #[serde(default)]
    state: Option<String>,
}

/// A signed-in person's one-use way into a sign-in-gated environment (roll's dashboard asks
/// for it as them, then sends the browser there). A token isn't a person: only a session gets one.
async fn visitors(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    ok(apps.visitors(&id, &env).await?)
}

async fn sign_out_visitor(State(apps): S, Path((id, env, visitor)): Path<(String, String, String)>, ext: Extensions) -> R {
    apps.audit_change(Audit::service("visitor.signed_out", &id, &env, actor(&ext), json!({ "session": visitor })), apps.sign_out_visitor(&id, &env, &visitor)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn visit(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions, Json(b): Json<VisitBody>) -> R {
    let Some(user) = ext.get::<roll_auth::SignedIn>() else {
        return Err(Error::Forbidden("signing in to an environment is for a person signed in to roll, not a token".into()));
    };
    ok(json!({ "url": apps.visit_ticket(&id, &env, &user.user, &user.session, &b.to, b.state.as_deref().unwrap_or("")).await? }))
}

#[derive(Deserialize)]
struct FetchQuery {
    path: Option<String>,
    head: Option<bool>,
    deployment: Option<String>,
}

/// One of an environment's pages as roll reads it, past its gates (an agent checking what it
/// deployed): `{status, url, headers, body, truncated}`.
async fn fetch_page(State(apps): S, Path((id, env)): Path<(String, String)>, Query(q): Query<FetchQuery>) -> R {
    ok(apps.fetch_page(&id, &env, q.path.as_deref().unwrap_or("/"), q.head.unwrap_or(false), q.deployment.as_deref()).await?)
}

/// A request of the caller's own to the environment (a function's "Send a request"), sent as
/// `GET …/fetch` reads a page: `{status, url, headers, body, truncated, took_ms}`.
/// Every send is audited as `fetch.sent` (its method, its path without the query string, and the
/// status it got), never its headers or body.
async fn send_request(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions, b: Bytes) -> R {
    let ask: crate::visit::SendAsk = serde_json::from_slice(&b).map_err(|e| Error::BadRequest(format!("invalid body: {e}")))?;
    let method = ask.method.as_deref().unwrap_or("GET").to_ascii_uppercase();
    let path = ask.path.as_deref().unwrap_or("/").split(['?', '#']).next().unwrap_or("/").to_string();
    let answer = apps.send_request(&id, &env, ask).await?;
    apps.audit("fetch.sent", &id, &env, actor(&ext), json!({ "method": method, "path": path, "status": answer["status"] })).await;
    ok(answer)
}

/// What its last week says about its settings (`advice.rs`).
async fn advice(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    ok(apps.advice(&id, &env).await?)
}

async fn trace(State(apps): S, Path((id, env, trace)): Path<(String, String, String)>) -> R {
    ok_marked(&apps, &id, &env, apps.trace(&id, &env, &trace).await?).await
}

async fn analytics(State(apps): S, Path((id, env)): Path<(String, String)>, Query(w): Query<Window>) -> R {
    ok(apps.analytics(&id, &env, w.minutes.unwrap_or(1_440)).await?)
}

async fn routes(State(apps): S, Path((id, env)): Path<(String, String)>, Query(w): Query<Window>) -> R {
    ok_marked(&apps, &id, &env, apps.routes(&id, &env, w.minutes.unwrap_or(60)).await?).await
}

async fn usage(State(apps): S, Path((id, env)): Path<(String, String)>, Query(w): Query<Window>) -> R {
    apps.environment(&id, &env).await?;
    ok(apps.usage(&id, Some(&env), w.days.unwrap_or(30)).await?)
}

#[derive(Deserialize)]
struct ShellQuery {
    instance: Option<String>,
    cols: Option<u16>,
    rows: Option<u16>,
    /// A one-off console (a fresh container) instead of a running instance, with what to run in
    /// it and its own size.
    console: Option<bool>,
    command: Option<String>,
    cpu: Option<f64>,
    memory_mb: Option<u32>,
    /// With `console`: another kept deployment's image (one that won't come up).
    deployment: Option<String>,
}

/// `GET …/shell` (a WebSocket): a shell in a running instance; see `crate::shell`.
async fn shell(State(apps): S, Path((id, env)): Path<(String, String)>, Query(q): Query<ShellQuery>, ext: Extensions, ws: axum::extract::ws::WebSocketUpgrade) -> R {
    // Before the upgrade, as every stream into production is.
    need_fresh_on(&ext, &env, "a shell into production")?;
    let gone = apps.open_stream(&id).await?;
    // A shell reads every variable: roll secrets' reveal rule, as for their values.
    let asked = crate::cut_off::asked_at();
    apps.check_secret_reveal(&id, &env, asker(&ext)).await?;
    let slot = apps.shell_slot(&id, &env)?;
    let target = if q.console == Some(true) {
        let t = apps.console_target(&id, &env, crate::shell::ConsoleAsk { command: q.command.clone(), cpu: q.cpu, memory_mb: q.memory_mb, deployment: q.deployment.clone() }).await?;
        // What it runs stays out of the trail (a command line can hold a credential).
        apps.audit("console.opened", &id, &env, actor(&ext), json!({ "command": q.command.is_some(), "cpu": q.cpu, "memory_mb": q.memory_mb, "deployment": q.deployment })).await;
        t
    } else {
        if q.command.is_some() || q.cpu.is_some() || q.memory_mb.is_some() {
            return Err(Error::BadRequest("command, cpu and memory_mb are a console's (console=true)".into()));
        }
        apps.shell_target(&id, &env, q.instance.as_deref()).await?
    };
    let (cols, rows) = (q.cols.unwrap_or(80).clamp(10, 1000), q.rows.unwrap_or(24).clamp(2, 500));
    // Keys and resizes are small: nothing near axum's 64 MiB default is held for a peer.
    let ws = ws.max_message_size(1 << 20).max_frame_size(1 << 20);
    let (end, hold) = apps.person_end(opener(&ext).as_deref(), gone, asked);
    Ok(ws
        .on_upgrade(move |socket| async move {
            apps.bridge_shell(socket, target, slot, (cols, rows), end).await;
            drop(hold);
        })
        .into_response())
}

/// `GET /v1/apps/health`: the reseal under the current deployment key (docs/secrets.md, "Key
/// rotation"): `resealed` is `"all"` once nothing roll apps keeps needs the previous key, else how
/// many values were moved onto the current one so far. `views: true`: what this roll apps can do,
/// for a client that checks before it asks (roll previews' flows). `template_previews`: how many
/// preview databases are open and this node's cap on them (`ROLL_APPS_TEMPLATE_PREVIEWS_NODE`).
async fn health(State(apps): S) -> R {
    let r = apps.db(|s| s.resealed()).await?;
    let resealed = if r.all { json!("all") } else { json!(r.resealed) };
    let template_previews = apps.template_previews_health().await?;
    ok(json!({ "key": r.key, "resealed": resealed, "unopened": r.unopened, "finished_at": r.finished_at, "views": true, "template_previews": template_previews }))
}

/// `GET /v1/apps/ssh`: where the SSH listener is and its host key, for a person's
/// `known_hosts` (`roll apps ssh-keyscan`).
async fn ssh_info(State(apps): S) -> R {
    let key = apps.ssh_host_key().await?;
    ok(crate::ssh::info(&apps, &key))
}

/// `GET /v1/apps/regions`: where services may run ([`crate::region`]).
async fn regions(State(apps): S) -> R {
    ok(apps.cfg.regions.list())
}

/// `GET /v1/apps/egress-ips`: the addresses services' outbound connections leave from
/// ([`crate::egress_ips`]).
async fn egress_ips(State(apps): S) -> R {
    ok(apps.egress_ips())
}

#[derive(Deserialize)]
struct ExecQuery {
    instance: Option<String>,
}

/// `GET …/exec` (a WebSocket): a command or a shell streamed in a running instance, with its exit
/// code (roll apps' SSH listener runs `ssh`, `scp`, `sftp` and `rsync` through it); see
/// `Apps::bridge_exec`. Admin, behind roll secrets' reveal rule, as a shell is; each one is
/// `audit.exec.opened` when it starts and `audit.exec.session` once it ends (never its command,
/// which can hold a credential).
async fn exec(State(apps): S, Path((id, env)): Path<(String, String)>, Query(q): Query<ExecQuery>, ext: Extensions, ws: axum::extract::ws::WebSocketUpgrade) -> R {
    need_fresh_on(&ext, &env, "running a command in production")?;
    let asked = crate::cut_off::asked_at();
    let gone = apps.open_stream(&id).await?;
    apps.check_secret_reveal(&id, &env, asker(&ext)).await?;
    let slot = apps.shell_slot(&id, &env)?;
    // A person's own share of them: one person's SSH sessions can't take every place.
    let mine = ext.get::<roll_auth::SignedIn>().map(|u| apps.person_exec_slot(&id, &env, &u.user)).transpose()?;
    let target = apps.shell_target(&id, &env, q.instance.as_deref()).await?;
    let (who, ip, started) = (actor(&ext), ext.get::<roll_auth::ClientIp>().map(|c| c.0.to_string()), code_sql::now_ms());
    // Its stdin comes in pieces: nothing near axum's 64 MiB default is held for a peer.
    let ws = ws.max_message_size(1 << 20).max_frame_size(1 << 20);
    let (gone, hold) = apps.person_end(opener(&ext).as_deref(), gone, asked);
    Ok(ws
        .on_upgrade(move |socket| async move {
            let instance = target.instance.clone();
            // Opened now, ended below: a session cut short (the node going) still left a trail.
            apps.audit("exec.opened", &id, &env, who.clone(), json!({ "instance": instance, "ip": ip, "started_at": started })).await;
            let end = apps.clone().bridge_exec(socket, target, gone).await;
            drop((slot, mine, hold));
            let detail = json!({ "instance": instance, "tty": end.tty, "command": end.command, "ip": ip, "started_at": started, "ended_at": code_sql::now_ms(), "bytes_in": end.bytes_in, "bytes_out": end.bytes_out, "exit": end.exit });
            apps.audit("exec.session", &id, &env, who, detail).await;
        })
        .into_response())
}

#[derive(Deserialize)]
struct FilesQuery {
    path: String,
    instance: Option<String>,
}

/// `GET …/files?path=`: what's at a path in an instance, as a tar. Files can hold anything the
/// app has (its secrets too): roll secrets' reveal rule, as a shell's.
async fn read_files(State(apps): S, Path((id, env)): Path<(String, String)>, Query(q): Query<FilesQuery>, ext: Extensions) -> R {
    need_fresh_on(&ext, &env, "reading production's files")?;
    apps.check_secret_reveal(&id, &env, asker(&ext)).await?;
    let (name, tar) = apps.read_files(&id, &env, q.instance.as_deref().filter(|s| !s.is_empty()), &q.path).await?;
    apps.audit("files.read", &id, &env, actor(&ext), json!({ "instance": name, "path": q.path })).await;
    let body = axum::body::Body::from_stream(tokio_util::io::ReaderStream::new(tar));
    Ok(([(header::CONTENT_TYPE, "application/x-tar"), (header::HeaderName::from_static("x-roll-instance"), name.as_str())], body).into_response())
}

/// `PUT …/files?path=` (a tar): its files written under the path in an instance.
async fn write_files(State(apps): S, Path((id, env)): Path<(String, String)>, Query(q): Query<FilesQuery>, mut ext: Extensions, req: Request) -> R {
    let sent = Sent::new(req.into_body());
    need_fresh_on(&ext, &env, "writing production's files")?;
    apps.check_secret_reveal(&id, &env, asker(&ext)).await?;
    let tar = apps.upload_file(&id, sent, crate::shell::FILES_MAX).await?;
    // That may have taken minutes.
    stay::still(&mut ext).await?;
    need_fresh_on(&ext, &env, "writing production's files")?;
    apps.check_secret_reveal(&id, &env, asker(&ext)).await?;
    let name = apps.write_files(&id, &env, q.instance.as_deref().filter(|s| !s.is_empty()), &q.path, tar).await?;
    apps.audit("files.written", &id, &env, actor(&ext), json!({ "instance": name, "path": q.path })).await;
    ok(json!({ "instance": name, "path": q.path }))
}

/// `GET …/tunnel` (a WebSocket): one TCP connection to the service's port; see `crate::tunnel`.
#[derive(Deserialize)]
struct TunnelQuery {
    /// Another port of the app than its own (a debugger's 9229, JMX, pprof).
    port: Option<u16>,
}

async fn tunnel(State(apps): S, Path((id, env)): Path<(String, String)>, Query(q): Query<TunnelQuery>, ext: Extensions, ws: axum::extract::ws::WebSocketUpgrade) -> R {
    need_fresh_on(&ext, &env, "a tunnel into production")?;
    if q.port == Some(0) {
        return Err(Error::BadRequest("port is 1–65535".into()));
    }
    let asked = crate::cut_off::asked_at();
    let gone = apps.open_stream(&id).await?;
    let slot = apps.tunnel_slot(&id, &env)?;
    let lease = apps.tunnel_target(&id, &env).await?;
    apps.audit("tunnel.opened", &id, &env, actor(&ext), json!({ "port": q.port })).await;
    let ws = ws.max_message_size(1 << 20).max_frame_size(1 << 20);
    let (end, hold) = apps.person_end(opener(&ext).as_deref(), gone, asked);
    Ok(ws
        .on_upgrade(move |socket| async move {
            apps.bridge_tunnel(socket, lease, slot, q.port, end).await;
            drop(hold);
        })
        .into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenSession {
    instance: Option<String>,
    cols: Option<u16>,
    rows: Option<u16>,
    #[serde(default)]
    console: bool,
    command: Option<String>,
    cpu: Option<f64>,
    memory_mb: Option<u32>,
    deployment: Option<String>,
}

/// `POST …/shell/sessions`: a shell over HTTP (the dashboard's terminal); see `crate::shell`.
async fn open_session(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions, b: Bytes) -> R {
    need_fresh_on(&ext, &env, "a shell into production")?;
    let asked = crate::cut_off::asked_at();
    // Closed with the service's other streams when it goes to another owner (`end_streams_of`).
    apps.open_stream(&id).await?;
    apps.check_secret_reveal(&id, &env, asker(&ext)).await?;
    let o: OpenSession = if b.is_empty() { OpenSession { instance: None, cols: None, rows: None, console: false, command: None, cpu: None, memory_mb: None, deployment: None } } else { serde_json::from_slice(&b).map_err(|e| Error::BadRequest(e.to_string()))? };
    let console = o.console.then(|| crate::shell::ConsoleAsk { command: o.command.clone(), cpu: o.cpu, memory_mb: o.memory_mb, deployment: o.deployment.clone() });
    if console.is_none() && (o.command.is_some() || o.cpu.is_some() || o.memory_mb.is_some()) {
        return Err(Error::BadRequest("command, cpu and memory_mb are a console's (console: true)".into()));
    }
    if console.is_some() {
        apps.audit("console.opened", &id, &env, actor(&ext), json!({ "command": o.command.is_some(), "cpu": o.cpu, "memory_mb": o.memory_mb })).await;
    }
    let sh = apps.open_session(&id, &env, o.instance.as_deref(), console, (o.cols.unwrap_or(80).clamp(10, 1000), o.rows.unwrap_or(24).clamp(2, 500)), opener(&ext).as_deref().map(|p| (p, asked))).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": sh }))).into_response())
}

/// The screen over SSE: each event a base64 chunk, the scrollback first; it ends with the shell.
async fn session_screen(State(apps): S, Path((id, env, sh)): Path<(String, String, String)>) -> R {
    use base64::Engine as _;
    let (first, rx, closed) = apps.session_screen(&id, &env, &sh)?;
    let b64 = |b: &[u8]| Event::default().data(base64::engine::general_purpose::STANDARD.encode(b));
    let head = futures::stream::iter((!first.is_empty()).then(|| Ok::<_, Infallible>(b64(&first))));
    let rest = futures::stream::unfold((rx, closed), move |(mut rx, closed)| async move {
        loop {
            tokio::select! {
                m = rx.recv() => match m {
                    Ok(chunk) => return Some((Ok::<_, Infallible>(b64(&chunk)), (rx, closed))),
                    // A slow viewer missed some: carry on from what's next.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return None,
                },
                _ = closed.cancelled() => return None,
            }
        }
    });
    use futures::StreamExt as _;
    // The shell ended: say so, so the viewer stops instead of reconnecting.
    let end = futures::stream::once(async { Ok::<_, Infallible>(Event::default().event("closed").data("")) });
    Ok(Sse::new(head.chain(rest).chain(end)).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))).into_response())
}

async fn session_keys(State(apps): S, Path((id, env, sh)): Path<(String, String, String)>, b: Bytes) -> R {
    use base64::Engine as _;
    let v = body(&b)?;
    let data = v.get("data").and_then(Value::as_str).ok_or_else(|| Error::BadRequest("data is base64".into()))?;
    let keys = base64::engine::general_purpose::STANDARD.decode(data).map_err(|_| Error::BadRequest("data is base64".into()))?;
    if keys.len() > 64 << 10 {
        return Err(Error::BadRequest("at most 64 KiB of keys at once".into()));
    }
    apps.session_keys(&id, &env, &sh, keys).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn session_resize(State(apps): S, Path((id, env, sh)): Path<(String, String, String)>, b: Bytes) -> R {
    let v = body(&b)?;
    let n = |k: &str| v.get(k).and_then(Value::as_u64).map(|n| n.min(u16::MAX as u64) as u16).ok_or_else(|| Error::BadRequest(format!("{k} is a number")));
    apps.session_resize(&id, &env, &sh, n("cols")?, n("rows")?).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn close_session(State(apps): S, Path((id, env, sh)): Path<(String, String, String)>) -> R {
    apps.close_session(&id, &env, &sh)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn jobs(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    ok(apps.jobs(&id, &env).await?)
}

/// A job runs a command of the caller's choosing with every value of the environment: asked as
/// an exec is (roll secrets' reveal rule), and on production as changing its code is (review 32,
/// finding 1: a fresh session and `reveal` there too).
async fn start_job(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions, b: Bytes) -> R {
    if env == crate::model::PRODUCTION {
        check_production_code(&apps, &ext, &id, "running a job in production").await?;
    } else {
        apps.check_secret_reveal(&id, &env, asker(&ext)).await?;
    }
    let job = apps.start_job(&id, &env, body(&b)?).await?;
    Ok((StatusCode::ACCEPTED, Json(job)).into_response())
}

async fn get_job(State(apps): S, Path((id, env, job)): Path<(String, String, String)>) -> R {
    ok(apps.job(&id, &env, &job).await?)
}

async fn cancel_job(State(apps): S, Path((id, env, job)): Path<(String, String, String)>) -> R {
    ok(apps.cancel_job(&id, &env, &job).await?)
}

/// A job's output; `follow` streams it until the job ends.
async fn job_logs(State(apps): S, Path((id, env, job)): Path<(String, String, String)>, Query(q): Query<LogQuery>, ext: Extensions) -> R {
    need_fresh_on(&ext, &env, "reading a production job's output")?;
    let j = apps.job(&id, &env, &job).await?;
    let who = asker(&ext);
    apps.check_secret_reveal(&id, &env, who).await?;
    let (tx, rx) = tokio::sync::watch::channel(j.status != crate::model::RunStatus::Running);
    if j.status == crate::model::RunStatus::Running {
        let (apps2, id2, env2, job2) = (apps.clone(), id.clone(), env.clone(), job.clone());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(300)).await;
                match apps2.job(&id2, &env2, &job2).await {
                    Ok(j) if j.status == crate::model::RunStatus::Running => {}
                    _ => break,
                }
                if tx.is_closed() {
                    return;
                }
            }
            // Let the last lines through.
            tokio::time::sleep(Duration::from_millis(200)).await;
            let _ = tx.send(true);
        });
    }
    stream_log(&apps, &id, format!("job:{job}"), q, Some(rx), None).await
}

async fn runs(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    apps.environment(&id, &env).await?;
    let (s, e) = (id.clone(), env.clone());
    ok(apps.db(move |st| st.runs(&s, &e, 50)).await?)
}

async fn get_run(State(apps): S, Path((id, env, run)): Path<(String, String, String)>) -> R {
    ok(apps.cron_run(&id, &env, &run).await?)
}

async fn cancel_run(State(apps): S, Path((id, env, run)): Path<(String, String, String)>) -> R {
    ok(apps.cancel_run(&id, &env, &run).await?)
}

/// A cron run's output: its container's lines in the environment's log (read as that log is:
/// they're there for anyone who reads it); `follow` streams them until the run ends.
async fn run_logs(State(apps): S, Path((id, env, run)): Path<(String, String, String)>, Query(q): Query<LogQuery>) -> R {
    let r = apps.cron_run(&id, &env, &run).await?;
    let instance = crate::live::run_name(&id, &env, &r.deployment, &r.id);
    let (tx, rx) = tokio::sync::watch::channel(r.status != crate::model::RunStatus::Running);
    if r.status == crate::model::RunStatus::Running {
        let (apps2, id2, env2, run2) = (apps.clone(), id.clone(), env.clone(), run.clone());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(300)).await;
                match apps2.cron_run(&id2, &env2, &run2).await {
                    Ok(r) if r.status == crate::model::RunStatus::Running => {}
                    _ => break,
                }
                if tx.is_closed() {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            let _ = tx.send(true);
        });
    }
    stream_log(&apps, &id, format!("env:{id}/{env}"), q, Some(rx), Some(Box::new(move |l: &LogLine| l.instance.as_deref() == Some(instance.as_str())))).await
}

async fn run_now(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    let r = apps.run_cron(&id, &env).await?;
    Ok((StatusCode::ACCEPTED, Json(r)).into_response())
}

async fn private_network(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    apps.environment(&id, &env).await?;
    ok(apps.private_network(&id, &env).await?.ok_or_else(|| Error::NotFound(format!("{env} has no private network")))?)
}

/// Its WireGuard config's reference is bound to whoever sets it (read as them at each use).
async fn set_private_network(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions, b: Bytes) -> R {
    apps.environment(&id, &env).await?;
    let entry = Audit::service("private_network.set", &id, &env, actor(&ext), json!({}));
    let v = apps.audit_deferred(entry, apps.set_private_network(&id, &env, body(&b)?, asker(&ext)), |v| Some(v.as_ref().map_or_else(|_| Vec::new(), |v| vec![("secret", v["secret"].clone()), ("routes", v["routes"].clone())]))).await?;
    ok(v)
}

async fn delete_private_network(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions) -> R {
    apps.environment(&id, &env).await?;
    apps.audit_change(Audit::service("private_network.removed", &id, &env, actor(&ext), json!({})), apps.delete_private_network(&id, &env)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST …/data/copy`: a Postgres database copied into the linked one, as a job; see
/// `crate::data_copy`.
async fn data_copy(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions, b: Bytes) -> R {
    let mut body = body(&b)?;
    // The reference as the copy reads it (review 34, finding 4): trimmed once here, so the check
    // below and the copy see the same one.
    if let Some(Value::String(r)) = body.get_mut("from_secret_ref") {
        *r = r.trim().to_string();
    }
    // Into production's database (review 33, finding 2; review 34, finding 1: wherever the copy
    // starts, when its target is production's database): the source's dump runs as its owner, so
    // it asks what changing production's code asks, and never takes a preview's or an untrusted
    // environment's reference. Production's own source is as before.
    if apps.copy_targets_production(&id, &env).await? {
        check_production_code(&apps, &ext, &id, copy_into_production(&env)).await?;
        if let Some(Ok(Some(r))) = body.get("from_secret_ref").and_then(Value::as_str).map(roll_secrets_ref::Reference::parse)
            && r.env != crate::model::PRODUCTION
        {
            apps.check_copy_source(&id, &r.env).await?;
        }
    }
    // What it was asked for: names, never the URL they hold.
    let asked = json!({ "from_var": body.get("from_var"), "from_secret_ref": body.get("from_secret_ref"), "into_existing": body.get("into_existing").and_then(Value::as_bool).unwrap_or(false), "link": body.get("link"), "follow": body.get("follow").and_then(Value::as_bool).unwrap_or(false), "publication": body.get("publication") });
    let change = apps.start_data_copy(&id, &env, body, asker(&ext), [roll_auth::Grant::on(&ext), roll_auth::SessionGrant::on(&ext)]);
    let job = apps.audit_deferred(Audit::service("data.copy_started", &id, &env, actor(&ext), asked), change, |j| Some(j.as_ref().map_or_else(|_| Vec::new(), |j| vec![("job", json!(j.id))]))).await?;
    Ok((StatusCode::ACCEPTED, Json(job)).into_response())
}

/// What a copy into production's database is called in its 403: from production, or from an
/// environment that has no data of its own (its target is the linked database production uses).
fn copy_into_production(env: &str) -> &'static str {
    match env == crate::model::PRODUCTION {
        true => "copying another database into production's",
        false => "copying another database into production's database (this environment has no data of its own)",
    }
}

/// `GET …/data/copy/{copy}`: a copy that follows its source, and how far behind it the target
/// is; see `crate::data_follow`.
async fn data_copy_status(State(apps): S, Path((id, env, copy)): Path<(String, String, String)>) -> R {
    ok(apps.data_copy(&id, &env, &copy).await?)
}

/// `POST …/data/copy/{copy}/cutover`: the environment moved onto the database the copy followed
/// into, each step's outcome answered.
async fn data_copy_cutover(State(apps): S, Path((id, env, copy)): Path<(String, String, String)>, ext: Extensions, b: Bytes) -> R {
    if apps.copy_targets_production(&id, &env).await? {
        let what = match env == crate::model::PRODUCTION {
            true => "moving production onto another database",
            false => "cutting production's database over to another (this environment has no data of its own)",
        };
        check_production_code(&apps, &ext, &id, what).await?;
    }
    let out = apps.cut_over(&id, &env, &copy, body(&b)?, actor(&ext)).await?;
    apps.audit("data.copy_cutover", &id, &env, actor(&ext), json!({ "job": copy, "ok": out["ok"], "steps": out["steps"].as_array().map(|s| s.iter().map(|s| json!({ "step": s["step"], "ok": s["ok"] })).collect::<Vec<_>>()) })).await;
    ok(out)
}

#[derive(Deserialize)]
struct CancelCopyQuery {
    /// A follow left with only the source's slot to drop, forgotten without reaching the source.
    forget: Option<String>,
}

/// `DELETE …/data/copy/{copy}`: a follow canceled, its subscription and the source's slot dropped
/// (`forget`: one whose source is gone for good, forgotten).
async fn data_copy_cancel(State(apps): S, Path((id, env, copy)): Path<(String, String, String)>, Query(q): Query<CancelCopyQuery>, ext: Extensions) -> R {
    let forget = truthy(&q.forget);
    let out = apps.cancel_data_copy(&id, &env, &copy, forget).await?;
    apps.audit("data.copy_canceled", &id, &env, actor(&ext), json!({ "job": copy, "ended": out["ended"], "forgotten": forget })).await;
    ok(out)
}

async fn sandboxes(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    apps.environment(&id, &env).await?;
    ok(apps.sandboxes(&id, &env).await?)
}

async fn create_sandbox(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions, b: Bytes) -> R {
    need_fresh_on(&ext, &env, "a sandbox of production")?;
    apps.environment(&id, &env).await?;
    let b = body(&b)?;
    // With the environment's values it shows them all, as a shell does (review 32, finding 2).
    if b.get("variables") == Some(&Value::Bool(true)) {
        apps.check_secret_reveal(&id, &env, asker(&ext)).await?;
    }
    let sb = apps.create_sandbox(&id, &env, b).await?;
    apps.audit("sandbox.created", &id, &env, actor(&ext), json!({ "sandbox": sb.id, "image": sb.image, "variables": sb.variables, "network": sb.network })).await;
    Ok((StatusCode::CREATED, Json(sb)).into_response())
}

async fn get_sandbox(State(apps): S, Path((id, env, sbx)): Path<(String, String, String)>) -> R {
    ok(apps.sandbox(&id, &env, &sbx).await?)
}

async fn delete_sandbox(State(apps): S, Path((id, env, sbx)): Path<(String, String, String)>, ext: Extensions) -> R {
    // Its entry goes with its row's delete, after its container is gone.
    apps.audit_change(Audit::service("sandbox.deleted", &id, &env, actor(&ext), json!({ "sandbox": sbx })), apps.delete_sandbox(&id, &env, &sbx)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// A command's run (its text isn't audited: it can hold a secret).
async fn sandbox_exec(State(apps): S, Path((id, env, sbx)): Path<(String, String, String)>, ext: Extensions, b: Bytes) -> R {
    need_fresh_on(&ext, &env, "running a command in a sandbox of production")?;
    let body = body(&b)?;
    let out = apps.sandbox_exec(&id, &env, &sbx, body.clone()).await?;
    let len = body.get("command").and_then(Value::as_str).map_or(0, str::len);
    apps.audit("sandbox.command", &id, &env, actor(&ext), json!({ "sandbox": sbx, "command_bytes": len, "exit_code": out["exit_code"] })).await;
    ok(out)
}

#[derive(Deserialize)]
struct SandboxPath {
    path: String,
}

async fn sandbox_get_file(State(apps): S, Path((id, env, sbx)): Path<(String, String, String)>, Query(q): Query<SandboxPath>, ext: Extensions) -> R {
    need_fresh_on(&ext, &env, "reading a file of a sandbox of production")?;
    let data = apps.sandbox_get_file(&id, &env, &sbx, &q.path).await?;
    apps.audit("sandbox.file_read", &id, &env, actor(&ext), json!({ "sandbox": sbx, "path": q.path })).await;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream")], data).into_response())
}

async fn sandbox_put_file(State(apps): S, Path((id, env, sbx)): Path<(String, String, String)>, Query(q): Query<SandboxPath>, mut ext: Extensions, b: Bytes) -> R {
    // It's small, but nothing says how fast it comes.
    stay::still(&mut ext).await?;
    need_fresh_on(&ext, &env, "writing a file of a sandbox of production")?;
    let bytes = b.len();
    apps.sandbox_put_file(&id, &env, &sbx, &q.path, b).await?;
    apps.audit("sandbox.file_written", &id, &env, actor(&ext), json!({ "sandbox": sbx, "path": q.path, "bytes": bytes })).await;
    ok(json!({ "path": q.path, "bytes": bytes }))
}

async fn domains(State(apps): S, Path((id, env)): Path<(String, String)>) -> R {
    ok(apps.domains(&id, &env).await?)
}

async fn add_domain(State(apps): S, Path((id, env)): Path<(String, String)>, ext: Extensions, b: Bytes) -> R {
    let entry = Audit::service("domain.added", &id, &env, actor(&ext), json!({}));
    let d = apps.audit_deferred(entry, apps.add_domain(&id, &env, body(&b)?), |d| Some(d.as_ref().map_or_else(|_| Vec::new(), |d| vec![("hostname", json!(d.hostname))]))).await?;
    Ok((StatusCode::CREATED, Json(d)).into_response())
}

async fn verify_domain(State(apps): S, Path((id, env, host)): Path<(String, String, String)>) -> R {
    ok(apps.verify_domain(&id, &env, &host).await?)
}

async fn patch_domain(State(apps): S, Path((id, env, host)): Path<(String, String, String)>, ext: Extensions, b: Bytes) -> R {
    ok(apps.patch_domain(&id, &env, &host, body(&b)?, actor(&ext)).await?)
}

async fn delete_domain(State(apps): S, Path((id, env, host)): Path<(String, String, String)>, ext: Extensions) -> R {
    apps.audit_change(Audit::service("domain.removed", &id, &env, actor(&ext), json!({ "hostname": host })), apps.delete_domain(&id, &env, &host)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}
