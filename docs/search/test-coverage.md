# roll search — test coverage

What guards each of roll search's flows a person relies on: every `/v1/search` route, every MCP
tool for search, every `roll search` command and the dashboard's search flows, each with the tests
that cover it. A flow with no test is listed as a **gap**. [docs/code/test-coverage.md](../code/test-coverage.md)
is the model. `roll-cli`'s `every_search_command_is_in_the_coverage_map` enforces the commands' table;
nothing enforces the rest yet. When you add, rename or remove a route, a tool, a command, a
dashboard flow or a test that covers one, update its row here.

What runs them (README, [Tests](README.md#tests)):

- `pnpm test:search` (`scripts/test-search.sh`) runs every search crate's tests, `rolld`'s and
  `roll-cli`'s, the dashboard's search tests, and the YAML REST suites against `search-dev`.
- `pnpm test:search --docker` also runs search-control's suites (its unit tests, `cluster.rs` and
  `control.rs`) on Postgres, a fleet's catalog: a throwaway `postgres:18-alpine` container and
  `ROLL_CODE_TEST_DATABASE` for that run. The `control.rs` and `cluster.rs` tests in the rows
  below then run on both catalogs. Without it they run on SQLite only.
- `pnpm --filter dashboard test` runs the dashboard's vitest suite, the search component tests
  (`apps/dashboard/src/components/search/*.test.tsx`) and logic tests (`src/lib/search-*.test.ts`)
  among it. CI runs it on every pull request.
- `pnpm test:mcp-sweep` calls every MCP tool through `/v1/mcp` against a fresh rolld
  (`scripts/mcp-sweep.py`; its `search_flow` is one person's whole search flow through their own
  scoped token).

Paths are relative to `crates/`, except the dashboard rows, which are relative to
`apps/dashboard/src/components/search/`. `file.rs::name` names a test function; `control.rs` and
`cluster.rs` are `search-control/tests/` (`cloud_repositories.rs`, `roll_stream.rs` and `roll_postgres.rs` are under `tests/control/`), and
`search.rs` in the CLI table is `roll-cli/tests/search.rs`.

The layers under the control plane have their own tests, not mapped here: the engine crates' unit
tests, the REST API's fixtures against Elasticsearch (`search-es/tests/`), the node
(`search-server/tests/`), the YAML REST suites and their minimums ([compatibility.md](compatibility.md)),
the differential suite against Elasticsearch, the client matrix (`tests/search/clients/run.sh`) and
the fleet of real `rolld` processes (`rolld/tests/fleet_e2e.rs`).

## `/v1/search` routes

Every method and path `search-control/src/api.rs` declares, plus the inference secrets routes rolld
adds (`rolld/src/secrets/syncs/search.rs`). Each route's tests are the ones that call it, those that
call it most first. Two tests cover every route as a whole and aren't repeated in the rows:
`rolld/tests/auth.rs::every_control_plane_route_needs_the_operator_token` (no route is open without a
token) and `pnpm test:mcp-sweep` (every route with a tool answers its tool's arguments). A
`dashboard` cell names the component test of the flow that calls the route, with the API faked.

| Route | Tests |
| --- | --- |
| `GET /v1/search` | `control.rs::people_reach_only_their_own_clusters_within_their_caps`, `control.rs::lifecycle`, `control.rs::a_rotation_reseals_the_catalog_and_sleeping_clusters` (`reseal` after a key rotation: the catalog and a sleeping cluster resealed, `"all"` once the old-key node's heartbeat is past, everything opening with the new key alone), `cluster.rs::a_reseal_wakes_only_the_clusters_placed_on_the_node`, `control.rs::a_cluster_no_key_opens_is_counted_and_the_reseal_goes_on`, `control.rs::an_old_key_write_after_a_finished_reseal_never_reads_as_all` (a node on the old key still heartbeating keeps "all" off), `control.rs::all_comes_once_the_old_key_node_stopped_and_a_pass_ran_after`, `control.rs::a_capped_cluster_woken_for_its_reseal_runs_no_job` (at its spend cap its due watch doesn't run and nothing is billed; the cap lifted, it runs on the reseal's instance and on the next load), `control.rs::a_reseal_wakes_a_cluster_only_when_the_node_has_room_for_its_size` (the room is the size it was last measured at; nothing in use is unloaded for it), `control.rs::a_cold_start_on_a_rotating_node_serves_before_its_reseal` (the waking request is answered while the reseal hasn't run; `pending` until it has), `search-es` `opensearch/jobs.rs::a_held_scheduler_runs_nothing_until_it_is_let_go`, `search-es` `seal.rs::an_update_that_keeps_a_secret_never_undoes_the_reseal` (a watch put back with its secrets redacted, prepared before the reseal and saved after it, leaves nothing under the previous key), `seal.rs::every_sealed_value_put_back_after_the_reseal_is_sealed_again` (every family and repository put back at once, a realm's and an inference endpoint's keys among them; the walk visits every sealed value the fixture stores), `seal.rs::an_smtp_credential_pointed_back_after_the_reseal_is_sealed_again` (a secure setting bound to state outside its family), `seal.rs::an_update_sealing_into_a_family_the_reseal_doesnt_walk_is_refused` (debug builds), `reseal.rs::a_record_from_before_an_old_key_node_s_last_word_never_counts_again`, `meter.rs::roll_s_own_loads_bill_nothing_until_used`, `meter.rs::a_reseal_load_kept_for_the_cluster_s_work_is_billed`, `search-es` `seal.rs::a_rotation_reseals_what_the_previous_key_sealed` |
| `GET /v1/search/clusters` | `control.rs::people_reach_only_their_own_clusters_within_their_caps`, `control.rs::deleted_clusters_are_kept_for_their_window`, `control.rs::lifecycle`, `control.rs::opensearch_flavor_and_cluster_hook_shape`, +4 more |
| `POST /v1/search/clusters` | `control.rs::people_reach_only_their_own_clusters_within_their_caps`, `control.rs::results_across_clusters_equal_one_clusters`, `control.rs::keys_reach_only_what_they_were_given`, `control.rs::reads_beyond_the_request_take_the_callers_privileges`, +88 more |
| `GET /v1/search/usage` | `control.rs::cost_follows_use` |
| `GET /v1/search/clusters/{id}` | `control.rs::lifecycle`, `control.rs::people_reach_only_their_own_clusters_within_their_caps`, `control.rs::browsers_search_with_browser_keys`, `control.rs::documents`, +22 more |
| `PATCH /v1/search/clusters/{id}` | `control.rs::browsers_search_with_browser_keys`, `control.rs::people_reach_only_their_own_clusters_within_their_caps`, `control.rs::lifecycle`, `control.rs::cost_follows_use`, +15 more, `rolld/tests/auth.rs::a_developer_writes_a_search_cluster_only_while_it_isnt_protected`, dashboard `resource/search/settings.test.tsx` |
| `DELETE /v1/search/clusters/{id}` | `cluster.rs::a_delete_that_broke_off_ends_in_the_list_or_under_deleted`, `cluster.rs::a_delete_without_a_window_is_finished_by_the_purge`, `cluster.rs::a_deletes_name_is_taken_until_its_storage_is_gone`, `cluster.rs::a_delete_that_hung_leaves_what_has_its_name_now_alone`, `control.rs::browsers_search_with_browser_keys`, `control.rs::people_reach_only_their_own_clusters_within_their_caps`, `control.rs::deleted_clusters_are_kept_for_their_window`, `control.rs::lifecycle`, +16 more, dashboard `resource/search/settings.test.tsx` |
| `GET /v1/search/clusters/{id}/branches` | `control.rs::the_audit_log_names_who_did_what_through_roll`, `control.rs::people_reach_only_their_own_clusters_within_their_caps`, `control.rs::branches` |
| `POST /v1/search/clusters/{id}/branches` | `cluster.rs::a_branch_never_clears_a_name_somebody_else_has`, `cluster.rs::a_half_made_branch_goes_and_its_name_is_free`, `cluster.rs::a_change_during_a_branchs_copy_holds_on_the_branch` (who may reach it is the parent's when the copy ends), `cluster.rs::a_login_and_an_address_taken_away_during_a_branchs_copy_dont_open_the_branch`, `control.rs::branches`, `control.rs::browsers_search_with_browser_keys`, `control.rs::people_reach_only_their_own_clusters_within_their_caps`, `control.rs::a_branch_acts_as_none_of_its_parents`, +11 more |
| `POST /v1/search/clusters/{id}/password` | `control.rs::lifecycle`, `control.rs::people_reach_only_their_own_clusters_within_their_caps`, `control.rs::a_filtered_key_reads_only_its_documents_through_every_lookup`, `control.rs::changes_during_a_wake_apply` |
| `POST /v1/search/clusters/{id}/unload` | `control.rs::documents`, `control.rs::always_on_clusters_load_without_a_request`, `control.rs::lifecycle`, `control.rs::branches`, +8 more |
| `DELETE /v1/search/held-names/{name}` | `control.rs::deleted_clusters_are_kept_for_their_window` |
| `POST /v1/search/clusters/{id}/restore` | `control.rs::deleted_clusters_are_kept_for_their_window`, `cluster.rs::a_restore_whose_claim_was_taken_over_leaves_the_live_search_alone`, `cluster.rs::a_slow_restore_keeps_its_claim`, `cluster.rs::a_purge_whose_claim_was_taken_over_leaves_a_new_search_alone`, `control.rs::people_reach_only_their_own_clusters_within_their_caps`, `control.rs::a_cluster_restores_to_a_moment_in_place`, `control.rs::the_audit_log_records_what_matters_for_security` |
| `POST /v1/search/clusters/{id}/reset` | `control.rs::a_cluster_restores_to_a_moment_in_place`, `control.rs::a_branch_resets_to_its_copy`, `control.rs::a_reset_from_a_copy_is_decided_by_the_copys_allowlist`, `cluster.rs::a_branch_resets_on_its_owner`, +1 more, dashboard `resource/search/settings.test.tsx` |
| `GET /v1/search/clusters/{id}/indices` | `control.rs::lifecycle`, `control.rs::documents`, `search.rs::clusters_and_requests`, `control.rs::people_reach_only_their_own_clusters_within_their_caps`, +8 more, dashboard `resource/search/indexes.test.ts` |
| `POST /v1/search/clusters/{id}/request` | `control.rs::browsers_search_with_browser_keys`, `control.rs::lifecycle`, `control.rs::keys_reach_only_what_they_were_given`, `control.rs::migrating_from_another_cluster`, +22 more |
| `GET /v1/search/clusters/{id}/usage` | `control.rs::cost_follows_use`, `control.rs::browsers_search_with_browser_keys`, `control.rs::idle_clusters_unload_and_meter_exactly`, `control.rs::the_embedding_pool_takes_turns_caps_queues_and_meters_cpu`, +6 more |
| `GET /v1/search/clusters/{id}/metrics` | `control.rs::metrics_and_slow_logs`, `control.rs::people_reach_only_their_own_clusters_within_their_caps`, `cluster.rs::a_cluster_runs_on_its_owner_and_moves_on_a_drain` |
| `GET /v1/search/clusters/{id}/metrics/prometheus` | `control.rs::a_prometheus_scrape_shows_the_performance_numbers` (format, numbers, a stranger's 404, asleep stays asleep), `rolld/tests/auth.rs::every_control_plane_route_needs_the_operator_token` (a token for one cluster scrapes it and gets 403 on another) |
| `GET /v1/search/clusters/{id}/slowlog` | `control.rs::metrics_and_slow_logs`, `control.rs::people_reach_only_their_own_clusters_within_their_caps` |
| `GET /v1/search/clusters/{id}/audit` | `control.rs::people_reach_only_their_own_clusters_within_their_caps`, `control.rs::the_audit_log_records_what_matters_for_security`, `control.rs::the_audit_log_names_who_did_what_through_roll`, `cluster.rs::a_forward_carries_the_clients_address_to_the_owner` |
| `GET /v1/search/clusters/{id}/analytics` | `control.rs::search_analytics`, `control.rs::search_application_experiments`, `control.rs::metrics_and_slow_logs` |
| `POST /v1/search/clusters/{id}/keys` | `control.rs::keys_reach_only_what_they_were_given`, `control.rs::names_are_authorized_as_the_request_resolves_them`, `control.rs::otlp_logs_land_in_otel_data_streams_with_an_otel_key`, `control.rs::the_audit_log_names_who_did_what_through_roll`, +7 more, dashboard `resource/search/settings.test.tsx` |
| `PUT /v1/search/clusters/{id}/repositories/{name}` | `control.rs::an_s3_repository_takes_its_keys_from_roll_secrets` |
| `DELETE /v1/search/clusters/{id}/keys/{key}` | `control.rs::keys_reach_only_what_they_were_given`, `control.rs::deleted_clusters_are_kept_for_their_window`, `control.rs::the_audit_log_names_who_did_what_through_roll`, `control.rs::browsers_search_with_browser_keys`, +1 more, dashboard `resource/search/settings.test.tsx` |
| `POST /v1/search/clusters/{id}/migrate/inspect` | `control.rs::a_migration_is_bounded`, `control.rs::migrating_from_another_cluster`, `control.rs::saas_keys_are_never_shown`, `control.rs::importing_from_algolia`, +3 more |
| `POST /v1/search/clusters/{id}/migrate` | `control.rs::catching_up_and_cutting_over`, `control.rs::a_migration_is_bounded`, `control.rs::importing_from_algolia`, `control.rs::migrating_from_another_cluster`, +6 more, dashboard `resource/search/copying.test.ts` |
| `GET /v1/search/clusters/{id}/browser-keys` | `control.rs::browsers_search_with_browser_keys`, `control.rs::an_app_preset_index_searches_pushed_json_from_the_browser`, `control.rs::a_filtered_key_reads_only_its_documents_through_every_lookup`, `control.rs::keys_reach_only_what_they_were_given` |
| `POST /v1/search/clusters/{id}/browser-keys` | `control.rs::a_filtered_key_reads_only_its_documents_through_every_lookup`, `control.rs::browsers_search_with_browser_keys`, `control.rs::an_app_preset_index_searches_pushed_json_from_the_browser`, `control.rs::search_application_experiments`, +3 more, dashboard `resource/search/settings.test.tsx` |
| `DELETE /v1/search/clusters/{id}/browser-keys/{key}` | `control.rs::browsers_search_with_browser_keys` |
| `POST /v1/search/clusters/{id}/browser-keys/{key}/rotate` | `control.rs::browsers_search_with_browser_keys` |
| `POST /v1/search/clusters/{id}/browser-keys/from-parent` | `control.rs::browsers_search_with_browser_keys` |
| `POST /v1/search/clusters/{id}/browser-keys/from-parent/prune` | `control.rs::browsers_search_with_browser_keys` |
| `GET /v1/search/clusters/{id}/browser-keys/{key}/usage` | `control.rs::browsers_search_with_browser_keys` |
| `GET /v1/search/clusters/{id}/remotes` | `control.rs::cross_cluster_search_between_linked_clusters` |
| `GET /v1/search/clusters/{id}/alerts` | `control.rs::health_alerts_fire_and_recover_once_each` |
| `POST /v1/search/clusters/{id}/alerts` | `control.rs::health_alerts_fire_and_recover_once_each` |
| `GET /v1/search/clusters/{id}/alerts/{rule}` | **gap**: only the MCP sweep calls it |
| `DELETE /v1/search/clusters/{id}/alerts/{rule}` | **gap**: only the MCP sweep calls it |
| `POST /v1/search/clusters/{id}/alerts/{rule}/test` | `control.rs::health_alerts_fire_and_recover_once_each` |
| `GET /v1/search/clusters/{id}/alerts/{rule}/deliveries` | `control.rs::health_alerts_fire_and_recover_once_each` |
| `GET /v1/search/clusters/{id}/export` | `control.rs::an_export_pushes_metrics_slow_logs_and_audit_over_otlp` (each stream's state, never a header's value or the URL's query; a stranger's 404), `rolld/tests/auth.rs::every_control_plane_route_needs_the_operator_token` (a read token reads it) |
| `PUT /v1/search/clusters/{id}/export` | `control.rs::an_export_pushes_metrics_slow_logs_and_audit_over_otlp` (all three streams delivered to a fake collector once each, its headers sent and sealed, a held batch's backoff and `Retry-After`, the read positions across a restart), `control.rs::a_slow_log_line_written_beside_a_later_one_is_exported` (two writes that overlap on Postgres, the later number first: each line once), `control.rs::an_export_to_a_private_address_is_refused`, `control.rs::a_new_collector_never_gets_the_old_ones_key`, `control.rs::a_batch_too_large_for_the_collector_is_halved`, `control.rs::targets_send_metrics_and_logs_to_their_own_urls_with_their_own_keys` (`?target=`: two targets, each URL used as is with its own key and signal, one failing holds only its own; a URL as is with both signals, a bad name and a fifth target refused), `control.rs::an_export_set_before_targets_is_the_default_target` (an upgrade keeps the URL, sealed headers and places), `control.rs::a_protobuf_target_sends_the_same_records_as_a_json_one` (`encoding`: a protobuf target's metrics, slow log, audit and test decoded with the official OTLP definitions and equal to the JSON target's records, as `application/x-protobuf` with its headers; the JSON target's bytes as before; its protobuf `partial_success` and refusal read, a rejected count past the batch counted as the batch and a total at the top of its range staying there; kept on a change, another refused), `roll-otlp` `proto::tests` (the encoder against the official definitions, byte for byte; a field without a row, a value past its field and two members of a oneof refused by name; protobuf answers) and `tests::an_encoding_writes_the_batch_and_reads_its_answer` (rejected counts clamped in both encodings, a status with no words), `rolld/tests/auth.rs::every_control_plane_route_needs_the_operator_token` (admin only; a token for another cluster gets 403) |
| `DELETE /v1/search/clusters/{id}/export` | `control.rs::an_export_pushes_metrics_slow_logs_and_audit_over_otlp`, `control.rs::targets_send_metrics_and_logs_to_their_own_urls_with_their_own_keys` (one target by name, the others kept), `rolld/tests/auth.rs::every_control_plane_route_needs_the_operator_token` (admin only) |
| `POST /v1/search/clusters/{id}/export/test` | `control.rs::an_export_pushes_metrics_slow_logs_and_audit_over_otlp` (queued, sent by the worker, its outcome shown; a second at once refused), `control.rs::targets_send_metrics_and_logs_to_their_own_urls_with_their_own_keys` (a metrics-only target's test as a metric point to its URL), `rolld/tests/auth.rs::every_control_plane_route_needs_the_operator_token` (a read token gets 403) |
| `POST /v1/search/clusters/{id}/export/streams/{stream}/skip` | `control.rs::targets_send_metrics_and_logs_to_their_own_urls_with_their_own_keys` (a held batch skipped by `?target=`), `control.rs::a_refused_batch_holds_its_stream_until_an_admin_skips_it` (a 413 of one record and an unreadable audit object held and shown, skipped once, a stranger's 404, nothing held 409; a maker who may no longer administer pauses it), `control.rs::a_skip_drops_only_the_refused_batch`, `control.rs::a_pause_keeps_a_held_batch_visible_and_skippable`, `rolld/tests/auth.rs::every_control_plane_route_needs_the_operator_token` (admin only) |
| `PUT /v1/search/clusters/{id}/remotes/{alias}` | `control.rs::results_across_clusters_equal_one_clusters`, `control.rs::cross_cluster_search_between_linked_clusters`, `control.rs::opensearch_flavor_clusters_link_with_the_remotes_own_mappings`, `control.rs::following_is_decided_on_the_leader_and_ends_with_its_grant`, `control.rs::a_follower_waits_while_its_links_maker_cant_be_looked_up`, +6 more |
| `DELETE /v1/search/clusters/{id}/remotes/{alias}` | `control.rs::cross_cluster_search_between_linked_clusters`, `control.rs::opensearch_flavor_clusters_link_with_the_remotes_own_mappings`, `control.rs::following_is_decided_on_the_leader_and_ends_with_its_grant` |
| `GET /v1/search/clusters/{id}/indices/{index}` | `control.rs::names_are_authorized_as_the_request_resolves_them`, `control.rs::opensearch_flavor_clusters_link_with_the_remotes_own_mappings` |
| `PUT /v1/search/clusters/{id}/indices/{index}` | `control.rs::relevance_tuning_routes`, `control.rs::deleted_clusters_are_kept_for_their_window`, `control.rs::opensearch_flavor_clusters_link_with_the_remotes_own_mappings` |
| `DELETE /v1/search/clusters/{id}/indices/{index}` | `control.rs::opensearch_flavor_clusters_link_with_the_remotes_own_mappings` |
| `PUT /v1/search/clusters/{id}/indices/{index}/mapping` | `control.rs::documents` |
| `GET /v1/search/clusters/{id}/indices/{index}/mapping` | `control.rs::documents` |
| `GET /v1/search/clusters/{id}/indices/{index}/settings` | `control.rs::relevance_tuning_routes` |
| `PUT /v1/search/clusters/{id}/indices/{index}/settings` | `control.rs::relevance_tuning_routes` |
| `POST /v1/search/clusters/{id}/indices/{index}/explain/{doc}` | `control.rs::relevance_tuning_routes` |
| `GET /v1/search/clusters/{id}/synonyms` | `control.rs::relevance_tuning_routes` |
| `GET /v1/search/clusters/{id}/synonyms/{set}` | `control.rs::relevance_tuning_routes` |
| `PUT /v1/search/clusters/{id}/synonyms/{set}` | `control.rs::relevance_tuning_routes` |
| `DELETE /v1/search/clusters/{id}/synonyms/{set}` | `control.rs::relevance_tuning_routes` |
| `GET /v1/search/clusters/{id}/synonyms/{set}/{rule}` | **gap**: only the MCP sweep calls it |
| `PUT /v1/search/clusters/{id}/synonyms/{set}/{rule}` | `control.rs::relevance_tuning_routes` |
| `DELETE /v1/search/clusters/{id}/synonyms/{set}/{rule}` | **gap**: only the MCP sweep calls it |
| `GET /v1/search/clusters/{id}/judgments` | `control.rs::evaluate_scores_configurations_on_judged_queries` |
| `GET /v1/search/clusters/{id}/judgments/{name}` | `control.rs::evaluate_scores_configurations_on_judged_queries`, `control.rs::judgments_are_built_from_clicks` |
| `PUT /v1/search/clusters/{id}/judgments/{name}` | `control.rs::evaluate_scores_configurations_on_judged_queries` |
| `DELETE /v1/search/clusters/{id}/judgments/{name}` | `control.rs::evaluate_scores_configurations_on_judged_queries` |
| `POST /v1/search/clusters/{id}/judgments/{name}/_from_clicks` | `control.rs::judgments_are_built_from_clicks` |
| `GET /v1/search/clusters/{id}/query_rules` | `control.rs::relevance_tuning_routes` |
| `GET /v1/search/clusters/{id}/query_rules/{ruleset}` | `control.rs::relevance_tuning_routes` |
| `PUT /v1/search/clusters/{id}/query_rules/{ruleset}` | `control.rs::relevance_tuning_routes` |
| `DELETE /v1/search/clusters/{id}/query_rules/{ruleset}` | `control.rs::relevance_tuning_routes` |
| `POST /v1/search/clusters/{id}/query_rules/{ruleset}/test` | `control.rs::relevance_tuning_routes` |
| `POST /v1/search/clusters/{id}/indices/{index}/refresh` | `rolld/tests/auth.rs::mcp_search_with_a_project_token` (through `search_refresh`: the bulk's documents are found right after) |
| `POST /v1/search/clusters/{id}/indices/{index}/analyze` | `control.rs::documents` |
| `POST /v1/search/clusters/{id}/indices/{index}/search` | `control.rs::relevance_tuning_routes` |
| `POST /v1/search/clusters/{id}/esql` | `control.rs::esql_reads_only_the_indices_the_grant_reaches` |
| `POST /v1/search/clusters/{id}/indices/{index}/esql` | `control.rs::esql_reads_only_the_indices_the_grant_reaches` |
| `POST /v1/search/clusters/{id}/indices/{index}/docs` | `control.rs::documents` |
| `GET /v1/search/clusters/{id}/indices/{index}/docs/{doc}` | `control.rs::documents` |
| `PUT /v1/search/clusters/{id}/indices/{index}/docs/{doc}` | `control.rs::relevance_tuning_routes` |
| `DELETE /v1/search/clusters/{id}/indices/{index}/docs/{doc}` | `control.rs::documents` |
| `POST /v1/search/clusters/{id}/indices/{index}/bulk` | `control.rs::an_app_preset_index_searches_pushed_json_from_the_browser` |
| `POST /v1/search/clusters/{id}/indices/{index}/delete_by_query` | `control.rs::documents` |
| `POST /v1/search/clusters/{id}/indices/{index}/update_by_query` | `control.rs::update_by_query_re_embeds_an_indexs_documents` |
| `POST /v1/search/clusters/{id}/indices/{index}/evaluate` | `control.rs::evaluate_reads_a_workbench_judgment_list`, `control.rs::evaluate_scores_configurations_on_judged_queries` |
| `GET /v1/search/clusters/{id}/tasks/{task}` | `control.rs::opensearch_semantic_search_follows_the_guide`, `control.rs::update_by_query_re_embeds_an_indexs_documents` |
| `GET /v1/search/clusters/{id}/indices/{index}/suggestions` | `control.rs::query_suggestions_from_search_analytics`, `control.rs::search_analytics` |
| `POST /v1/search/clusters/{id}/indices/{index}/suggestions/rebuild` | `control.rs::query_suggestions_from_search_analytics`, `control.rs::search_analytics` |
| `POST /v1/search/clusters/{id}/indices/{index}/preset` | `control.rs::an_app_preset_index_searches_pushed_json_from_the_browser` |
| `GET /v1/search/clusters/{id}/saved-searches` | `control.rs::saved_searches_are_kept_per_cluster` |
| `POST /v1/search/clusters/{id}/saved-searches` | `control.rs::saved_searches_are_kept_per_cluster` |
| `GET /v1/search/clusters/{id}/saved-searches/{search}` | `control.rs::saved_searches_are_kept_per_cluster` |
| `PUT /v1/search/clusters/{id}/saved-searches/{search}` | `control.rs::saved_searches_are_kept_per_cluster` |
| `DELETE /v1/search/clusters/{id}/saved-searches/{search}` | `control.rs::saved_searches_are_kept_per_cluster` |
| `GET /v1/search/clusters/{id}/site-verifications` | `control.rs::crawler_verifications_are_each_clusters` |
| `POST /v1/search/clusters/{id}/site-verifications` | `control.rs::crawler_site_tokens_follow_the_clusters_project`, `control.rs::crawler_sites_verified_for_higher_limits`, `control.rs::crawler_verifications_are_each_clusters` |
| `DELETE /v1/search/clusters/{id}/site-verifications/{site}` | `control.rs::crawler_verifications_are_each_clusters` |
| `POST /v1/search/clusters/{id}/site-verifications/{site}/check` | `control.rs::crawler_site_tokens_follow_the_clusters_project`, `control.rs::crawler_sites_verified_for_higher_limits`, `control.rs::crawler_verifications_are_each_clusters` |
| `POST /v1/search/clusters/{id}/connectors/roll-stream` | `control.rs::roll_stream::a_roll_stream_topic_lands_in_an_index` (records of a real broker's topic become documents, end to end in process; a value that isn't JSON lands in `<index>-dead-letter`; after the cluster unloads the next sync reads only the new records, no duplicates; a token reading another tenant's stream, and a stream or topic that doesn't exist, get the same 403 and nothing is made; a connector made through the cluster's own endpoint never reads; a maker who loses read stops the next page), `roll_stream::a_console_request_cannot_forge_the_link`, `roll_stream::keys_are_documents_and_tombstones_delete_them`, `roll_stream::binary_keys_never_share_a_document`, `roll_stream::records_too_large_for_a_page_never_wedge_the_connector`, `roll_stream::a_cluster_that_pushes_back_keeps_the_cursor`, `search-es/tests/connectors.rs::a_branch_never_reads_a_stream_as_its_parents_maker`, `search-es` `sync::tests::a_stream_connectors_schedule_never_wakes_a_sleeping_cluster`, `sync::tests::a_stream_sync_is_told_apart_from_its_start`, `search-server` `node::tests::a_stream_sync_never_keeps_an_idle_cluster_awake`, `rolld/tests/auth.rs::every_control_plane_route_needs_the_operator_token`, `cluster.rs::a_stream_link_moves_with_its_cluster_and_wakes_it` (the stream's owner and the cluster's owner are different nodes; the cluster's owner drains mid-sync and the next owner goes on from the committed cursor, every record once and no more than the page in flight sent again; asleep, no wake without records past the cursor, and one with them), `rolld/tests/node.rs::a_linked_stream_wakes_its_sleeping_cluster` (rolld's own wiring, `streams_for_search`: a link by name lands, and the job-wake sweep wakes the sleeping cluster for new records), `search-es` `stream::tests::news_is_only_what_a_read_from_the_cursor_gets` (a cursor past the end or behind retention never wakes), `roll_stream::a_maker_who_lost_read_wakes_nothing` (no wake, and the row backs off), `roll_stream::a_wake_that_reads_nothing_isnt_repeated` (one wake for ends a read never reaches, not one a look), `search-control` `store::stream_wake_tests::capped_clusters_never_hold_up_others_wakes` (a capped cluster's due rows never hide another's), `stream-broker/tests/storage.rs::idle_partitions_scale_to_zero_and_wake_on_demand` (a closed partition's offsets from the chunk index, opening nothing); MCP `search_link_stream`, `cluster.rs::due_jobs_run_once_on_the_next_owner`, `cluster.rs::a_wake_refused_while_a_cluster_moves_is_tried_again_at_the_next_look` |
| `POST /v1/search/clusters/{id}/connectors/roll-postgres` | `control.rs::roll_postgres::a_roll_postgres_table_lands_and_follows_updates` (a table copied whole by the first full sync, then a changed row and a new one read by the next incremental sync by `updated_at`, and only those; its live state told as copying then synced, and on the cluster's status; the role the sync signed in as, made by roll's own `reader_sql`, can't sign in once the sync ended; signed in, it is `roll_reader`'s member and no owner's (not even an owner holding `pg_read_all_data`), its sessions are read-only (the only thing keeping a `SECURITY DEFINER` function from writing for it), it reads the app's tables and not `pg_authid` or `pg_subscription`, and an owner's `public.to_json(integer)` and views over owner functions reading those get nothing into the index; a role of its kind of name that isn't a reader is never taken over; a failed login statement's verifier appears only in Postgres' CONTEXT, never in the message pg-control keeps; an id taken (409), a column named `_id`, a missing key, incremental column or table (400) are refused before anything is made; NULL keys are left out and counted; a key of several columns is a JSON array id; an incremental sync reads a late-committed row within the lookback; a full sync deletes rows gone; an unlink of a connector re-aimed at another database is a 409 and drops nothing; a paused link stays paused while its cluster sleeps; a linked query calling a function that writes fails read-only and writes nothing, its link `failed` with why; a query with its key column; a token's link stops at the next sync once its maker can't reveal the database; needs `ROLL_E2E_CONNECTORS_PG`, `scripts/search-connectors-e2e.sh`), `roll_postgres::linking_needs_reveal_on_the_database` (a token that may write the cluster but not reveal the database, and a project that doesn't exist, get the same 403 and nothing is made, no role either; a body roll can't read is a 400 first), `roll_postgres::a_console_request_cannot_forge_the_postgres_link`, `roll-access/tests/access.rs::a_link_or_a_branch_needs_rights_on_what_it_takes` (the gate asks reveal on the body's database), `search-es` `roll_postgres::tests::a_link_reads_a_table_or_a_query_never_both`, `rolld` `search::connector_change_tests::a_connector_state_is_the_workspace_part_contract` (a connector event as the workspace's `resource.changed` part: count while it reads, reason when it fails), `rolld` `search::postgres_for_search_tests` (a project by id or a unique name; a login goes where `connection_uri` says, as the reader; a login is QUIET and sends only the verifier, the reader a member of `OWNERS_SQL`'s roles); MCP `search_link_postgres` |
| `GET /v1/search/clusters/{id}/connectors/roll-postgres`, `GET …/roll-postgres/{connector}`, `POST …/{connector}/pause`, `POST …/{connector}/resume`, `DELETE …/{connector}` | `control.rs::roll_postgres::a_roll_postgres_table_lands_and_follows_updates` (listed, read with its last job, paused and resumed; deleting drops its role and keeps the index; another connector is a 404); MCP `search_list_postgres_links`, `search_get_postgres_link`, `search_pause_postgres_link`, `search_resume_postgres_link`, `search_unlink_postgres` |
| `POST /v1/search/clusters/{id}/crawl-test` | `control.rs::crawler_sites_verified_for_higher_limits`, dashboard `connectors.test.ts` |
| `POST /v1/search/clusters/{id}/chat/{profile}` | `control.rs::completion_tokens_are_metered` |
| `GET /v1/search/clusters/{id}/inference/secrets` | `rolld/tests/node.rs::an_inference_endpoint_keyed_by_a_secret_follows_its_rotation` |
| `POST /v1/search/clusters/{id}/inference/secrets` | `rolld/tests/node.rs::an_inference_endpoint_keyed_by_a_secret_follows_its_rotation` |

## MCP tools

The search tools of `/v1/mcp` (`roll-mcp/src/tools.rs`; [docs/mcp.md](../mcp.md)). Each tool is
one route called through the gated router, so its route's tests (above) cover what it does, and
`pnpm test:mcp-sweep` calls every one of them with arguments made from its schema. "Calls the tool"
names the tests that call it as an agent would; "Route tested" says **gap** where its route has no test of its own.
The routes search keeps without a tool (credentials, the operator's) are in
`roll-mcp/src/no-tool.txt`, which roll-mcp's tests hold to the routes.

| Tool | Route | Calls the tool | Route tested |
| --- | --- | --- | --- |
| `search_list_clusters` | `GET /v1/search/clusters` | `rolld/tests/auth.rs::a_dpop_bound_connection_works_at_mcp_with_its_key_only` | yes |
| `search_get_cluster` | `GET /v1/search/clusters/{cluster}` | — | yes |
| `search_create_cluster` | `POST /v1/search/clusters` | `rolld/tests/auth.rs::mcp_search_with_a_project_token`, sweep `search_flow` | yes |
| `search_list_branches` | `GET /v1/search/clusters/{cluster}/branches` | — | yes |
| `search_list_remotes` | `GET /v1/search/clusters/{cluster}/remotes` | — | yes |
| `search_overview` | `GET /v1/search` | — | yes |
| `search_list_alerts` | `GET /v1/search/clusters/{cluster}/alerts` | — | yes |
| `search_get_alert` | `GET /v1/search/clusters/{cluster}/alerts/{rule}` | — | **gap** |
| `search_delete_alert` | `DELETE /v1/search/clusters/{cluster}/alerts/{rule}` | — | **gap** |
| `search_test_alert` | `POST /v1/search/clusters/{cluster}/alerts/{rule}/test` | — | yes |
| `search_alert_deliveries` | `GET /v1/search/clusters/{cluster}/alerts/{rule}/deliveries` | — | yes |
| `search_get_export` | `GET /v1/search/clusters/{cluster}/export` | — | yes |
| `search_delete_export` | `DELETE /v1/search/clusters/{cluster}/export` | — | yes |
| `search_test_export` | `POST /v1/search/clusters/{cluster}/export/test` | — | yes |
| `search_unlink_remote` | `DELETE /v1/search/clusters/{cluster}/remotes/{alias}` | — | yes |
| `search_revoke_key` | `DELETE /v1/search/clusters/{cluster}/keys/{key}` | — | yes |
| `search_list_browser_keys` | `GET /v1/search/clusters/{cluster}/browser-keys` | — | yes |
| `search_browser_key_usage` | `GET /v1/search/clusters/{cluster}/browser-keys/{key}/usage` | — | yes |
| `search_revoke_browser_key` | `DELETE /v1/search/clusters/{cluster}/browser-keys/{key}` | — | yes |
| `search_create_inference_endpoint` | `POST /v1/search/clusters/{cluster}/inference/secrets` | — | yes |
| `search_list_inference_secrets` | `GET /v1/search/clusters/{cluster}/inference/secrets` | — | yes |
| `search_branch_cluster` | `POST /v1/search/clusters/{cluster}/branches` | — | yes |
| `search_reset_branch` | `POST /v1/search/clusters/{cluster}/reset` | — | yes |
| `search_update_cluster` | `PATCH /v1/search/clusters/{cluster}` | — | yes |
| `search_delete_cluster` | `DELETE /v1/search/clusters/{cluster}` | — | yes |
| `search_restore_cluster` | `POST /v1/search/clusters/{cluster}/restore` | — | yes |
| `search_cluster_metrics` | `GET /v1/search/clusters/{cluster}/metrics` | — | yes |
| `search_slowlog` | `GET /v1/search/clusters/{cluster}/slowlog` | — | yes |
| `search_audit` | `GET /v1/search/clusters/{cluster}/audit` | — | yes |
| `search_analytics` | `GET /v1/search/clusters/{cluster}/analytics` | — | yes |
| `search_list_saved_searches` | `GET /v1/search/clusters/{cluster}/saved-searches` | — | yes |
| `search_get_saved_search` | `GET /v1/search/clusters/{cluster}/saved-searches/{saved}` | — | yes |
| `search_save_search` | `POST /v1/search/clusters/{cluster}/saved-searches` | — | yes |
| `search_update_saved_search` | `PUT /v1/search/clusters/{cluster}/saved-searches/{saved}` | — | yes |
| `search_delete_saved_search` | `DELETE /v1/search/clusters/{cluster}/saved-searches/{saved}` | — | yes |
| `search_suggestions` | `GET /v1/search/clusters/{cluster}/indices/{index}/suggestions` | — | yes |
| `search_rebuild_suggestions` | `POST /v1/search/clusters/{cluster}/indices/{index}/suggestions/rebuild` | — | yes |
| `search_usage` | `GET /v1/search/clusters/{cluster}/usage` | — | yes |
| `search_usage_all` | `GET /v1/search/usage` | — | yes |
| `search_list_indices` | `GET /v1/search/clusters/{cluster}/indices` | — | yes |
| `search_get_index` | `GET /v1/search/clusters/{cluster}/indices/{index}` | — | yes |
| `search_create_index` | `PUT /v1/search/clusters/{cluster}/indices/{index}` | sweep `search_flow` | yes |
| `search_create_app_index` | `POST /v1/search/clusters/{cluster}/indices/{index}/preset` | — | yes |
| `search_delete_index` | `DELETE /v1/search/clusters/{cluster}/indices/{index}` | — | yes |
| `search_put_mapping` | `PUT /v1/search/clusters/{cluster}/indices/{index}/mapping` | — | yes |
| `search_get_mapping` | `GET /v1/search/clusters/{cluster}/indices/{index}/mapping` | — | yes |
| `search_index_settings` | `GET /v1/search/clusters/{cluster}/indices/{index}/settings` | — | yes |
| `search_put_index_settings` | `PUT /v1/search/clusters/{cluster}/indices/{index}/settings` | — | yes |
| `search_explain` | `POST /v1/search/clusters/{cluster}/indices/{index}/explain/{doc}` | — | yes |
| `search_list_synonyms` | `GET /v1/search/clusters/{cluster}/synonyms` | — | yes |
| `search_get_synonyms` | `GET /v1/search/clusters/{cluster}/synonyms/{set}` | — | yes |
| `search_put_synonyms` | `PUT /v1/search/clusters/{cluster}/synonyms/{set}` | — | yes |
| `search_delete_synonyms` | `DELETE /v1/search/clusters/{cluster}/synonyms/{set}` | — | yes |
| `search_get_synonym_rule` | `GET /v1/search/clusters/{cluster}/synonyms/{set}/{rule}` | — | **gap** |
| `search_put_synonym_rule` | `PUT /v1/search/clusters/{cluster}/synonyms/{set}/{rule}` | — | yes |
| `search_delete_synonym_rule` | `DELETE /v1/search/clusters/{cluster}/synonyms/{set}/{rule}` | — | **gap** |
| `search_list_query_rulesets` | `GET /v1/search/clusters/{cluster}/query_rules` | — | yes |
| `search_get_query_ruleset` | `GET /v1/search/clusters/{cluster}/query_rules/{ruleset}` | — | yes |
| `search_put_query_ruleset` | `PUT /v1/search/clusters/{cluster}/query_rules/{ruleset}` | — | yes |
| `search_delete_query_ruleset` | `DELETE /v1/search/clusters/{cluster}/query_rules/{ruleset}` | — | yes |
| `search_test_query_ruleset` | `POST /v1/search/clusters/{cluster}/query_rules/{ruleset}/test` | — | yes |
| `search_crawl_test` | `POST /v1/search/clusters/{cluster}/crawl-test` | — | yes |
| `search_list_site_verifications` | `GET /v1/search/clusters/{cluster}/site-verifications` | — | yes |
| `search_verify_site` | `POST /v1/search/clusters/{cluster}/site-verifications` | `rolld/tests/auth.rs::mcp_search_with_a_project_token` | yes |
| `search_check_site_verification` | `POST /v1/search/clusters/{cluster}/site-verifications/{site}/check` | `rolld/tests/auth.rs::mcp_search_with_a_project_token` | yes |
| `search_delete_site_verification` | `DELETE /v1/search/clusters/{cluster}/site-verifications/{site}` | `rolld/tests/auth.rs::mcp_search_with_a_project_token` | yes |
| `search_refresh` | `POST /v1/search/clusters/{cluster}/indices/{index}/refresh` | `rolld/tests/auth.rs::mcp_search_with_a_project_token`, sweep `search_flow` | yes |
| `search_analyze` | `POST /v1/search/clusters/{cluster}/indices/{index}/analyze` | — | yes |
| `search_evaluate` | `POST /v1/search/clusters/{cluster}/indices/{index}/evaluate` | sweep `search_flow` | yes |
| `search_list_judgments` | `GET /v1/search/clusters/{cluster}/judgments` | — | yes |
| `search_get_judgments` | `GET /v1/search/clusters/{cluster}/judgments/{name}` | — | yes |
| `search_put_judgments` | `PUT /v1/search/clusters/{cluster}/judgments/{name}` | — | yes |
| `search_judgments_from_clicks` | `POST /v1/search/clusters/{cluster}/judgments/{name}/_from_clicks` | — | yes |
| `search_delete_judgments` | `DELETE /v1/search/clusters/{cluster}/judgments/{name}` | — | yes |
| `search_add_document` | `POST /v1/search/clusters/{cluster}/indices/{index}/docs` | — | yes |
| `search_bulk` | `POST /v1/search/clusters/{cluster}/indices/{index}/bulk` | `rolld/tests/auth.rs::mcp_search_with_a_project_token`, sweep `search_flow` | yes |
| `search_delete_by_query` | `POST /v1/search/clusters/{cluster}/indices/{index}/delete_by_query` | — | yes |
| `search_update_by_query` | `POST /v1/search/clusters/{cluster}/indices/{index}/update_by_query` | — | yes |
| `search_wait_task` | `GET /v1/search/clusters/{cluster}/tasks/{task}` | — | yes |
| `search_query` | `POST /v1/search/clusters/{cluster}/indices/{index}/search` | `rolld/tests/auth.rs::mcp_search_with_a_project_token`, sweep `search_flow` | yes |
| `search_esql` | `POST /v1/search/clusters/{cluster}/esql` | — | yes |
| `search_esql_index` | `POST /v1/search/clusters/{cluster}/indices/{index}/esql` | — | yes |
| `search_chat` | `POST /v1/search/clusters/{cluster}/chat/{profile}` | — | yes |
| `search_get_document` | `GET /v1/search/clusters/{cluster}/indices/{index}/docs/{doc}` | — | yes |
| `search_index_document` | `PUT /v1/search/clusters/{cluster}/indices/{index}/docs/{doc}` | — | yes |
| `search_delete_document` | `DELETE /v1/search/clusters/{cluster}/indices/{index}/docs/{doc}` | — | yes |

## `roll search` commands

Every command of `roll search` (`roll-cli/src/search.rs`, `search_chat.rs`, `search_crawler.rs`),
run by `roll-cli/tests/search.rs` as the real `roll` binary against an in-process control plane.
`roll search migrate`'s other sources (Elasticsearch, OpenSearch, Algolia, Typesense) are the
control plane's tests (`control.rs::migrating_from_another_cluster`, `importing_from_algolia`,
`importing_from_typesense`); the CLI runs Meilisearch's. `roll-cli`'s
`every_search_command_is_in_the_coverage_map` (`src/main.rs`) fails when a command has no row here,
a row names a command `roll` doesn't have, or a row names a test `tests/search.rs` doesn't have; a
command with no test says **gap**.

| Command | Tests (`roll-cli/tests/search.rs`) |
| --- | --- |
| `roll search clusters list` | `clusters_and_requests` |
| `roll search clusters create` | `clusters_and_requests`, `api_keys`, `relevance_tuning`, `inference_endpoints`, `chat_answers_with_sources`, `crawler_import_reads_an_open_crawler_config`, `an_app_preset_index_is_searchable_from_a_browser_key`, `migrate_from_meilisearch`, `evaluate_gates_a_relevance_change` |
| `roll search clusters show` | `clusters_and_requests` |
| `roll search clusters set` | `clusters_and_requests` |
| `roll search clusters delete` | `clusters_and_requests` |
| `roll search clusters restore` | `clusters_and_requests` |
| `roll search clusters branch` | `clusters_and_requests` |
| `roll search clusters password` | `clusters_and_requests` |
| `roll search clusters unload` | `clusters_and_requests` |
| `roll search clusters url` | `clusters_and_requests` |
| `roll search clusters indices` | `clusters_and_requests` |
| `roll search clusters usage` | `clusters_and_requests` |
| `roll search reset` | `clusters_and_requests` |
| `roll search request` | `clusters_and_requests`, `inference_endpoints`, `chat_answers_with_sources`, `crawler_import_reads_an_open_crawler_config`, `migrate_from_meilisearch` |
| `roll search esql` | **gap** |
| `roll search index show` | **gap** |
| `roll search index create` | `clusters_and_requests`, `relevance_tuning`, `an_app_preset_index_is_searchable_from_a_browser_key` |
| `roll search index delete` | `clusters_and_requests`, `relevance_tuning` |
| `roll search index mapping` | **gap** |
| `roll search index search` | `clusters_and_requests`, `relevance_tuning` |
| `roll search index bulk` | `clusters_and_requests`, `an_app_preset_index_is_searchable_from_a_browser_key` |
| `roll search index delete-by-query` | **gap** |
| `roll search index evaluate` | `evaluate_gates_a_relevance_change` |
| `roll search index settings get` | **gap** |
| `roll search index settings set` | **gap** |
| `roll search synonyms list` | `relevance_tuning` |
| `roll search synonyms get` | `relevance_tuning` |
| `roll search synonyms put` | `relevance_tuning` |
| `roll search synonyms delete` | `relevance_tuning` |
| `roll search rules list` | `relevance_tuning` |
| `roll search rules get` | **gap** |
| `roll search rules put` | `relevance_tuning` |
| `roll search rules delete` | `relevance_tuning` |
| `roll search rules test` | `relevance_tuning` |
| `roll search judgments list` | `evaluate_gates_a_relevance_change` |
| `roll search judgments get` | **gap** |
| `roll search judgments put` | `evaluate_gates_a_relevance_change` |
| `roll search judgments from-clicks` | **gap** |
| `roll search judgments delete` | **gap** |
| `roll search explain` | `relevance_tuning` |
| `roll search docs get` | `clusters_and_requests` |
| `roll search docs put` | `clusters_and_requests`, `relevance_tuning`, `evaluate_gates_a_relevance_change` |
| `roll search docs add` | `relevance_tuning` |
| `roll search docs delete` | `relevance_tuning` |
| `roll search usage` | **gap** |
| `roll search keys list` | `api_keys` |
| `roll search keys create` | `api_keys`, `relevance_tuning` |
| `roll search keys revoke` | `api_keys` |
| `roll search inference list` | `inference_endpoints` |
| `roll search inference create` | `inference_endpoints` |
| `roll search inference test` | `inference_endpoints` |
| `roll search inference delete` | `inference_endpoints` |
| `roll search chat` | `chat_answers_with_sources` |
| `roll search chat profiles list` | `chat_answers_with_sources` |
| `roll search chat profiles create` | `chat_answers_with_sources` |
| `roll search chat profiles delete` | `chat_answers_with_sources` |
| `roll search crawler import` | `crawler_import_reads_an_open_crawler_config` |
| `roll search crawler create` | **gap** |
| `roll search crawler test` | **gap** |
| `roll search crawler verify` | **gap** |
| `roll search crawler sites` | **gap** |
| `roll search migrate` | `migrate_from_meilisearch` |
| `roll search browser-keys create` | `an_app_preset_index_is_searchable_from_a_browser_key` |
| `roll search browser-keys usage` | **gap** |
| `roll search browser-keys derive` | **gap** |
| `roll search alerts list` | `clusters_and_requests` |
| `roll search alerts create` | `clusters_and_requests` |
| `roll search alerts delete` | **gap** |
| `roll search alerts test` | **gap** |
| `roll search alerts deliveries` | **gap** |
| `roll search export get` | `export_pushes_to_a_collector_and_skips_a_refused_batch` |
| `roll search export set` | `export_pushes_to_a_collector_and_skips_a_refused_batch` |
| `roll search export test` | `export_pushes_to_a_collector_and_skips_a_refused_batch` |
| `roll search export skip` | `export_pushes_to_a_collector_and_skips_a_refused_batch` |
| `roll search export delete` | `export_pushes_to_a_collector_and_skips_a_refused_batch` |

## Dashboard flows

A cluster's page on its project's canvas, as a person uses it. The tests are in
`apps/dashboard/src/components/resource/search/` and fake the server at `fetch`. Logic shared with other
pages is tested in `src/lib/search-*.test.ts`.

| Flow | Test |
| --- | --- |
| Connect: a key only for the indexes named and as long as said, covered until somebody looks, never stored in the browser | `settings.test.tsx` › makes a key under Connect only for what's named, and covers it until somebody looks |
| The password a new cluster is made with: shown to whoever made it, covered, until they have it, sign out or load the page again; never stored in the browser | `settings.test.tsx` › shows whoever made it its password, covered, until they have it, and nobody who signs in after them |
| Making one: a daily backup unless it's switched off, with what it costs in words | `src/components/workspace/add/add.test.tsx` › makes a search cluster with a daily backup unless it's switched off, and says what that costs |
| API keys: revoked only after a yes | `settings.test.tsx` › takes a key back only once somebody says so |
| Browser keys: for one search application with a filter (one that isn't JSON refused first), covered | `settings.test.tsx` › makes a page's key for one application, and none with a filter that can't be read |
| The IP allowlist: the first network asks, since it shuts everybody else out | `settings.test.tsx` › shuts everybody else out only once somebody says so |
| Rotate the password: after a yes, the new one covered | `settings.test.tsx` › changes the password only once somebody says so, and covers the new one |
| Delete a cluster: only once its name is typed | `settings.test.tsx` › deletes the cluster only once its name is typed |
| Restore to a moment in place: only once its name is typed | `settings.test.tsx` › goes back in time only once its name is typed |
| Putting back what it held before it went back: only once its name is typed, from that copy | `settings.test.tsx` › puts back what it held only once its name is typed, from that copy |
| A delete that didn't finish: said for a week | `src/lib/search-clusters.test.ts` › says for a week why a cluster somebody deleted is in the list again |
| A list of ratings and a watch: deleted only after a yes | `settings.test.tsx` › deletes ${what} only once somebody says so |
| Discover for developers and viewers, who may not list the fields: a logs link reads its documents, and only once somebody says so; without a time field it says what to open | `discover-place.test.tsx` › a developer / a viewer reads what a service's logs link looks for, also when the fields are refused; says what to open when nothing says which field is the time |
| Two documents of an index with the same id and another routing, in Discover: a click opens the one that was clicked, "What came around it" is about that one, Live shows both and an export writes both | `discover-place.test.tsx` › opens the document that was clicked and shows what came around it, also when another one has its id under another routing; `src/lib/search-tail-flows.test.ts` › an id that repeats under another routing is another line: both show; `src/lib/search-export.test.ts` › writes both of two documents that share an id under two routings, where a page ends between them |
| Viewers, and developers where it's protected: they read documents once they ask for them, and are offered no change, no Console and no tool the server refuses them | `readers.test.tsx` › a viewer reads an index's documents once they ask for them, and is offered nothing the server refuses; a viewer finds Compare under Tools, and neither the tools nor the Console that only admins may use |
| A document somebody changes on an index's page: it stays open with what they typed when the documents are read again, and saving it is a change of the one they began with | `documents-view.test.tsx` › keeps the document somebody changes, with what they typed, when the documents are read again |
| Two documents of an index with the same id and another routing: opening one while the other is being changed shows its own text, and saving goes to it alone | `documents-view.test.tsx` › tells two documents with one id apart by their routing: what's typed in one isn't in the other |
| What somebody typed in a document and hasn't saved: opening others, adding one, a read without it, another page and a save that ends after its page was left leave it as it is, its row says so, and one press leads back to it, in Discover also before anything is read; the tab asks before it's closed | `documents-view.test.tsx` › keeps what's typed in a document while others are opened, and leads back to it until it's saved or left; `discover-place.test.tsx` › leads back to what isn't saved before anything is read again |
| Bring an index from elsewhere: a name that leads to another index is moved only after a yes | `copying.test.ts` › a name that leads elsewhere stays there until somebody says it may move |
| Bring an index from elsewhere: only the index of a first copy that was begun here and never finished is offered for deleting, all of it is named, and any other stays | `copy-runs.test.tsx` › deletes the index a copy made and didn't finish, all of it, once somebody says so; never offers to delete an index whose first copy finished, when bringing what changed fails or is stopped; never offers to delete the index of a copy that ${what}; keeps the index when somebody else ${what} meanwhile; keeps the index of a copy that was told to stop and ${what}; deletes the index of a copy that wrote on it that it stopped, when the cluster slept since and ${what}; keeps the index when its documents change while the question stands there |
| Bring an index from elsewhere: a step that finds no room says so and is offered again, and waits for no turn | `copy-runs.test.tsx` › says that others are being copied when a step finds no room, and doesn't wait for a turn that never comes |
| The address the page had before: its tab opens the place it is now, also for a branch and for a cluster in no project | `old-links.test.ts` › leads an old link to the same thing on the project's page, a branch to its cluster's card |
| Restore a snapshot: beside today's indexes, never over them | `copied.test.ts` › brings indexes of a copy back beside today's, never over them |
| Import a file: sent in pieces, the refused documents named | `file.test.ts` › documents go in pieces, and each that was refused is named by where it stands |
| Discover: a link's filters, or the saved search it names | `came.test.tsx` › fills in what a link to Discover looks for and takes it out of the address |
| Documents: somebody else's change meanwhile is shown, never written over | `documents.test.ts` › shows what somebody else changed meanwhile, and puts only that into what was typed |
| Connectors: none begins while the indexes can't be read, nor over documents without a yes | `connector-new.test.tsx` › fills no index while it can't read which are there, and one with documents only once somebody says so |
| Connectors: none is put over one of its name, nor where the look for it is refused | `connector-new.test.tsx` › puts no connector over one of its name, nor where the look for it answers %i |
| Connectors: no secret of one is kept | `connectors.test.ts` › keeps no secret of a connector, also of one that answers it |
| What was typed is there again after leaving, but no password | `typed.test.tsx` › has what was typed again after the page was left, but no password, until it's made |
| Export metrics: a change that doesn't name the key leaves it alone | `elsewhere.test.ts` › leaves the key and how it's written alone in a change that names neither |
| Ask it: the documents before the answer | `ask.test.ts` › shows the documents before the answer, and ends with the model's last word |
| Models: settings go where each provider reads them, and no typed key beside one of roll secrets | `models.test.ts` › puts each provider's settings where the engine reads them, and says what's missing |
| Synonyms and ratings: a new list never takes a name that's there | `words.test.ts` › a new list never takes a name that's there, or one that apps couldn't write in an address |
| Synonyms: a first list in one press, all of it taken back when a step is refused | `first-list.test.tsx` › gives an index its first list of synonyms in one press, and takes all of it back when a step is refused |

Gaps, the flows a person relies on with no component test, those that hold credentials or destroy
data first:

- An undo copy's Keep (on the copy's own page; the restore and its undo are tested above).
- Browser keys' derivable signing secret (shown once) and its rotation; CORS origins and the browser
  ceiling.
- Remotes: linking a cluster (it lends the remote's credentials) and unlinking it.
- Index browser and New index: deleting an index, deleting documents, editing mappings.
- Snapshots: registering a repository (with its credentials), taking and deleting snapshots,
  SLM/SM policies.
- Branches tab, Usage tab (the spend cap), the history window.
- Console, Playground's search side, Analyze, Relevance (synonyms, query rules, evaluate),
  Pipelines, Analytics, Audit log, Data streams, Templates, Crawl site.

## The shared node's slots

One exception to the layers not mapped above: how a tenant's requests share a node's slots
(docs/search/architecture.md, "Thread pools on a shared node" and "Waits on remote services hold
no slot") is behaviour every tenant relies on, so its flows are listed here. Paths are under
`crates/`.

| Flow | Tests |
| --- | --- |
| A quiet tenant is served while a noisy one saturates the node | `search-server/tests/fairness.rs::a_quiet_tenant_is_served_while_a_noisy_one_saturates_the_node` |
| Searches never wait behind the node's writes | `fairness.rs::searches_never_wait_behind_the_nodes_writes` |
| A tenant alone writes on all but one write slot | `fairness.rs::a_tenant_alone_writes_on_all_but_one_write_slot` |
| Writes waiting on their endpoints hold no slot; a third tenant's writes go through | `fairness.rs::writes_waiting_on_endpoints_hold_no_slot` |
| A `_bulk` whose client goes mid-wait completes, every item applied, as in Elasticsearch, and leaves nothing held | `fairness.rs::a_dropped_bulk_completes_and_gives_everything_back` |
| A single-document write whose client goes mid-embedding lands, as in Elasticsearch, keeps its cluster loaded until it ends, and leaves nothing held | `fairness.rs::a_dropped_doc_write_completes_and_gives_everything_back` |
| A shard whose merges fall behind reports `indexing.is_throttled` and a growing `throttle_time_in_millis` on itself and every total (index, `_all`, `_nodes/stats`); both stop when the merges catch up, and the time survives an unload | `search-server/tests/persist.rs::a_throttled_shard_reports_its_indexing_throttle` (the mechanism: `search-index/src/shard/mod.rs::tests::indexing_is_throttled_while_merges_fall_behind`) |
| A disconnect stops searches and other reads, and every write, inference call and scroll, point-in-time or SQL cursor close completes; across every route, no `PUT`, `DELETE`, data write or `_flush` stops | `search-es/src/rest/tests.rs::what_a_disconnect_stops` |
| Async results are saved one save at a time: when the saving request's client goes away mid-save, the request waiting behind it stores both results before it answers, and they survive an unload and a wake | `search-server/tests/durability.rs::results_another_request_was_saving_survive_its_client_going` |
| A request whose async result change another request's save took isn't acknowledged before that save stored it | `search-es/src/xpack/async_results.rs::a_request_whose_change_another_save_took_waits_for_it` |
| A delete or update by query scans as a search its caller may make: `index`, `delete` or `write` without `read` is 403 on `indices:data/read/search` (an API key with the search only on its owner's side too, and an OpenSearch role's `write`, `delete` or `index`), with `read` it runs; a role shaped as roll's `append` and `otel` keys still writes and runs neither; a wildcard over an index the caller may not search is refused unless `ignore_unavailable` drops it; the scan applies document and field level security | `search-es/tests/read_security.rs::a_by_query_scan_is_a_search_its_caller_may_make` |
| A delete or update by query writes as its caller's bulk request, item by item: a write the caller may not make (the shard action, a delete, an update by query's index item, its script's delete) is that document's entry in `failures` (`{index, id, cause, status}`, 403, the action named), the batch's other writes are made and the run ends with the batch, a 403, as a task too; a grant on an alias alone writes nothing through it; a second batch needs the scroll by name (a plain 403 after the first batch), and a run that reads none doesn't; an OpenSearch role's shard request is authorized as one, so one missing action fails all its items, in a by-query and in `_bulk`, and the bulk and the scroll are cluster permissions there; a write a pipeline moves fails under the index it moved to (`create_doc` there, a raw index action without the shard action); `slices=auto` needs `indices:admin/shards/search_shards` on one index it names (every one on OpenSearch), a number of slices doesn't, a reindex's too; a script that fails on a batch's second document leaves the first unwritten and earlier batches written; a reindex's writes on OpenSearch fail beside a delete the caller may not make | `search-es/tests/read_security.rs::a_by_query_write_is_an_item_its_caller_may_write` |
| A document's write is a bulk item where it lands: the index, create, delete and update APIs ask for `indices:data/write/bulk` by name after their own action (a cluster permission on OpenSearch); a write a pipeline moves (the request's or the index's default) is authorized at the destination with the shard action and its own action, so `create_doc` there adds through a pipeline and overwrites nothing, a create stays a create (roll's `append` and `otel` keys), a raw index action writes nothing, and a destination that doesn't exist asks for its creation first and isn't created; `_bulk` names the refused item by where it moved, and a reindex's failure too; where it lands is named by a role's index names as Elasticsearch reads them (`a?`, `/a[0-9]/`) | `search-es/tests/read_security.rs::a_document_write_is_a_bulk_item_where_it_lands` |
| A scroll's next page is authorized by its caller's roles as they are then: the scroll action by name on some index (403 once a role is taken away, the scroll left where it was; `read` on another index continues it; a raw search opens a scroll it can't continue; an API key needs it on its own side too); an id that doesn't parse is that 403 with the parse error as its cause, after the request's own 400s; somebody else's scroll is the 404 and stays its opener's; clearing by id needs no privilege and `_all` the cluster's `clear_all`; a call of roll's scoped routes continues only a scroll of its own scope | `search-es/tests/read_security.rs::a_scroll_page_asks_its_callers_roles_as_they_are_now` |
| A SQL cursor's next page is authorized by its caller's roles as they are then: the SQL action by name (403 for anyone's cursor and a missing one), then the search of the indices the query read (403 naming the search); a 403 leaves the cursor where it was; once the caller's document or field level security isn't what it was at open the cursor ends with no rows, and under the same restriction it pages on; closing asks nothing | `search-es/tests/read_security.rs::a_sql_cursors_page_asks_its_callers_roles_as_they_are_now` |
| A pattern past roll's bounds is refused where it is put and answered where it arrives anyway: a role's or a key's regular expression nested past the limit, a name or field pattern over 32,766 bytes (Elasticsearch's words, none stored, the longest one kept); `_has_privileges` asked about a name it can't compare (Elasticsearch's 400), about more than 10,000 names times privileges, about two patterns whose product is 25 million states (answered, never built); a linked cluster's access header with such a pattern is a 403 | `search-es/tests/read_security.rs::a_pattern_past_the_bounds_is_refused_and_answered` |
| A pattern stored before the bounds (nested, stacked, too long, too large to build) names no index and no field and holds nothing in `_has_privileges`, on a worker's 2 MiB stack; the longest and the most nested patterns that fit are read; a comparison of two patterns answers within its steps or refuses its request, never by a guess; the kept regular expressions are within their bounds whenever the cache is looked at, other threads adding to it meanwhile, and count exactly what they hold; the ones used longest ago go one at a time, and sixteen askers of a cold one compile it once | `search-es/src/xpack/security/patterns.rs::a_pattern_past_a_bound_names_nothing_and_never_aborts`, `::a_comparison_of_patterns_is_bounded`, `::kept_regular_expressions_are_bounded` |
| A regular expression never recurses once a character: nesting past 250 (groups, `~`, stacked operators) is a syntax error on a 2 MiB stack, runs of `\|`, `&` and plain characters of 150,000 are lists parsed, built and dropped in loops, and a tree a million nodes high drops in a loop; a caller's budget stops a build as it grows (states, transitions, the table before it is allocated), a wildcard's too; a subset is searched for, not built, and stops when its steps are spent | `search-codec/src/automaton/regexp.rs::nesting_past_the_limit_is_refused_without_recursing`, `::long_runs_are_parsed_built_and_dropped_in_loops`, `::a_callers_budget_stops_a_build_as_it_grows`, `search-codec/src/automaton/dfa.rs::a_wildcard_is_built_within_its_budget`, `::a_subset_is_searched_for_not_built` |
| An optional section of a date format that doesn't match gives back what it read, and the sections after it still read; the groups of a query string close where Lucene closes them | `search-es/src/time.rs::optional_sections_give_back_what_they_read`, `search-es/src/search/query_string.rs::groups_close_as_in_lucene` |
| A constant argument of an ES\|QL function is compiled and worked out once, with its warnings given once; it, an aggregation's parameters and a full-text call's folded query are charged to the query; PPL's `BETWEEN` reads its operand once | `search-es/src/xpack/esql/exec.rs::constant_arguments_are_worked_out_once`, `::a_querys_constants_are_charged_while_it_runs`, `search-es/src/xpack/esql/fulltext.rs::a_folded_query_is_charged_to_the_query`, `search-es/src/opensearch/ppl/exec.rs::between_reads_its_operand_once` |
| A `query_string`, `simple_query_string` or `intervals` query nested to its limit runs, highlighted and explained, and one level more is a 400 that names the limit; 200 words joined by one operator are one level | `search-es/tests/deep_nesting.rs::text_queries_nest_to_their_limit`, `::long_flat_text_queries_run` |
| The query languages (ES\|QL, SQL, EQL, PPL) bound how deep they nest and answer a 400 past it; at the limit every step fits half a worker's stack; a long flat list of conditions in EQL and PPL is one level and finds what it asks for | `search-es/tests/deep_nesting.rs::query_languages_bound_their_nesting`, `::the_deepest_conditions_leave_half_a_stack`, `::long_flat_conditions_run` |
| SQL's `BETWEEN` and `GROUP BY` an alias, and ES\|QL's lists of `LIKE` and `RLIKE` patterns choose their rows, negated, nested, over an expression and with parameters | `search-es/tests/deep_nesting.rs::between_and_pattern_lists_choose_their_rows` |
| A role's index names and its field security's fields are Elasticsearch's patterns: `?` one character, `\` the next one as written, `/…/` a Lucene regular expression (`^`, `$` and `(?i)` are characters), names compared as written; a name without `*` or `?` is compared whole; `_has_privileges` asked about a pattern holds it when every name it stands for is held; the 198 patterns, 12 held sets and 44 field securities Elasticsearch 9.5.5 answered (`tests/fixtures/security/name_patterns.json`); an OpenSearch role's names as before | `search-es/src/xpack/security/patterns.rs::index_names_reach_what_elasticsearch_reaches`, `::asked_names_are_held_as_on_elasticsearch`, `::field_patterns_show_what_elasticsearch_shows`, `search-es/src/xpack/security/privileges.rs::index_names_are_read_as_the_dialect_reads_them` |
| An exception of a field security written with `?` or a regular expression hides what it names from a search, a get and a query; `a?` reads no index of two more characters and `/^a1$/` none; a role or an API key with a name Elasticsearch refuses (a `/…/` that isn't a regular expression, a list, a selector, a field pattern that can't be read) is refused with its words | `search-es/tests/read_security.rs::a_roles_names_and_fields_are_elasticsearchs_patterns` |
| A stored async result's status (async search, SQL, EQL) is anyone's to cluster `monitor` and the superuser, the opener's own where its status action lets it in (403 where it doesn't), 404 for somebody else's and for a missing id; `monitor` gets no result, deletes none and moves no expiry; an API key with `monitor` on its own descriptors or its owner's alone is refused, and a request run as another user is that user's; the body holds Elasticsearch's fields only (SQL's and EQL's no start time), never a failed search's error or its shards' failures; a failed async search's status has the shards it had and when it ended (all shards failed, a failed reduce), zeros and no end when it failed before its shards were known; `keep_alive` on the status or the get moves the opener's expiry, sooner as well as later, and nobody else's (`monitor`'s 200, a reader's 404, a refused 403); one past the clock's range keeps the result; on SQL's, EQL's and ES|QL's get too (a millisecond or more moves it, 0, `-1` and less leave it, 400 for one that doesn't parse, a result a millisecond from its end is gone), and SQL's and EQL's statuses refuse the parameter | `search-es/src/xpack/async_results.rs::monitor_reads_anyones_status_and_nothing_more` |
| A durable async result a wake deferred answers its opener (and `monitor`'s status) the breaker's 429, and anyone who may not have it 404 without being read back or charged; `cancel_task` deletes it as it is; with room again only its opener's get reads it back | `search-es/src/xpack/async_results.rs::a_deferred_result_is_missing_to_others_before_it_is_read_back` |
| A raw action name in a role or an API key's descriptors is a prefix, for cluster and index actions, when authorizing and in `_has_privileges` (held only when all of the prefix is, so not where a named privilege excludes part of it); the prefixes on a key's side or on its owner's give what both allow; a raw write action runs no by-query (403 on the search without `read`, on the bulk with it); a named privilege is its patterns and no more; a template family's name without its slash is refused as a cluster privilege; an OpenSearch role's pattern matches the whole name; the prefix is a wildcard (`?` one character, `\` the next one as written, a name ending in `\` grants nothing), when authorizing and in `_has_privileges` (two wildcards compared, a named privilege's exclusions kept); a privilege's name in any case is the one it lowercases to (a role's and a key's, kept as written, listed lowercased by `_security/user/_privileges`, asked about in `_has_privileges`, an unknown one refused by its lowercased name); a held `?` covers an asked `*` when what follows either way is covered; one `_has_privileges` request compares a bounded number of pattern characters and answers 400 past it | `search-es/src/xpack/security/privileges.rs::a_raw_action_name_is_a_prefix_as_on_elasticsearch` |
| A first write to a new index whose drain another request is running isn't acknowledged before it has an LSN | `search-server/src/persist/mod.rs::tests::a_write_another_drain_holds_waits_for_its_lsn` |
| A write a full commit took and hasn't appended yet keeps its request waiting until it has an LSN | `search-server/src/persist/mod.rs::tests::a_write_a_commit_is_appending_waits_for_its_lsn` |
| A drain behind a full commit goes on once the commit appended the queued write, not after its uploads | `search-server/src/persist/mod.rs::tests::a_drain_goes_on_once_a_commit_appended` |
| A request's branches (slices, embedding waves, nested) give slots back only while all wait, and take them back once | `search-es/src/thread_pool.rs::branches_give_slots_back_only_while_all_wait_and_take_them_back_once`, `::a_nested_fan_out_ends_into_its_branch_holding_the_slots` |
| A dropped wait's slots come back before the request goes on | `search-es/tests/reindex_remote.rs::a_reindex_cancelled_mid_page_takes_its_slots_back_before_it_goes_on`, `thread_pool.rs::a_caller_that_drops_a_waiting_internal_call_settles_its_slots` |
| What matching a wildcard, a regular expression, a fuzzy word or a term in any case takes is charged to `request` before it's built and given back with the answer, in a query, a suggester, an aggregation's `include` and `exclude` and on the thread a deep query goes on on; each shard asks for itself; a percolate or an aggregation's filter there was no room for is whole the next time | `search-es/tests/breakers.rs::a_searchs_automata_are_charged_until_its_answered`, `::every_shard_without_room_for_a_pattern_says_so`, `::an_aggregations_filter_without_room_is_whole_the_next_time`, `::a_percolate_without_room_is_whole_the_next_time`, `search-es/src/stack.rs::the_room_of_automata_crosses_the_continuation`, `search-codec/src/automaton/room.rs` |
| An internal call runs on its caller's slot of the same pool | `thread_pool.rs::an_internal_call_runs_on_its_callers_slot_of_the_same_pool` |

## Gaps

The routes, tools and commands above with no test of their own:

- Routes: `GET` and `DELETE …/alerts/{rule}`; `GET` and `DELETE …/synonyms/{set}/{rule}`.
  Their tools (`search_get_alert`, `search_delete_alert`, `search_get_synonym_rule`,
  `search_delete_synonym_rule`) are called only by the sweep, which checks the call maps onto the
  route, not what it does.
- `roll search` commands: `esql`, `index show`, `index mapping`, `index delete-by-query`,
  `index settings get|set`, `rules get`, `judgments get|from-clicks|delete`, `usage`,
  `crawler create|test|verify|sites`, `browser-keys usage|derive` (the derive vector is checked by
  the verifier, the CLI's unit test and the TypeScript helper, README "Browser search"),
  `alerts delete|test|deliveries`.
- Dashboard: the flows listed under [Dashboard flows](#dashboard-flows), and a browser-level run of
  the search pages against a real rolld (as `scripts/agents-e2e.mjs` does for the agents).
