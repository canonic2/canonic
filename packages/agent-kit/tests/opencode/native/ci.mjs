// Run inside the ephemeral arm64 macOS CI VM. Installed package code
// runs only in the tests' private, offline Seatbelt processes.
import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { chmodSync, copyFileSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { join } from "node:path"
import { fileURLToPath } from "node:url"
import { formatters } from "./formatters.mjs"

assert.equal(process.env.GITHUB_ACTIONS, "true")
assert.equal(process.platform, "darwin")
assert.equal(process.arch, "arm64")
const fixture = fileURLToPath(new URL(".", import.meta.url))
execFileSync(process.execPath, [
  "--test", join(fixture, "../../../crates/agent-kit/tests/opencode-cells.test.mjs"),
  join(fixture, "../../../crates/agent-kit/tests/opencode-checkpoints.test.mjs"),
  join(fixture, "../../../crates/agent-kit/tests/opencode-catalog.test.mjs"),
  join(fixture, "../../../crates/agent-kit/tests/opencode-copilot.test.mjs"),
], {
  stdio: "inherit"
})
const root = mkdtempSync("/private/tmp/agent-kit-offline-")
try {
  // Download reference inputs during provisioning. The Rust test checks the
  // document digest before parsing or launching the isolated binary.
  const document = await fetch("https://raw.githubusercontent.com/anomalyco/opencode/970b8e7a32ed4846141088e528a2eba61fc5fb0a/packages/protocol/openapi.json", {
    redirect: "error", signal: AbortSignal.timeout(30000)
  })
  assert.equal(document.status, 200)
  const schema = join(root, "openapi.json")
  const bytes = new Uint8Array(await document.arrayBuffer())
  assert.equal(bytes.length, 1132490)
  writeFileSync(schema, bytes, { flag: "wx", mode: 0o600 })
  for (const file of ["package.json", "package-lock.json"]) {
    copyFileSync(join(fixture, file), join(root, file))
  }
  execFileSync("npm", ["ci", "--ignore-scripts", "--no-audit", "--no-fund"], {
    cwd: root, stdio: "inherit"
  })
  const module = join(root, "sdk.mjs")
  // Exercise the SDK's Node resolver with npm's Git installer. Keep
  // the CI runtime outside the home hidden from the package process.
  const packageNode = join(root, "node")
  copyFileSync(process.execPath, packageNode)
  chmodSync(packageNode, 0o700)
  copyFileSync(join(fixture, "../rpc.mjs"), join(root, "rpc.mjs"))
  copyFileSync(join(fixture, "plugin.mjs"), join(root, "plugin.mjs"))
  copyFileSync(join(fixture, "ledger.mjs"), join(root, "ledger.mjs"))
  copyFileSync(join(fixture, "activation.mjs"), join(root, "activation.mjs"))
  for (const version of ["first", "next", "broken", "tail"]) {
    writeFileSync(join(root, "revision-" + version + ".mjs"),
      'import { revision } from "./activation.mjs"\nexport default revision("' + version + '")\n',
      { flag: "wx", mode: 0o600 })
  }
  copyFileSync(join(fixture, "client-mcp.mjs"), join(root, "client-mcp.mjs"))
  copyFileSync(join(fixture, "browser-socket.mjs"), join(root, "browser-socket.mjs"))
  copyFileSync(join(fixture, "../../../crates/agent-kit-opencode/src/opencode/sdk/browser.mjs"), join(root, "browser.mjs"))
  copyFileSync(join(fixture, "terminal.mjs"), join(root, "terminal.mjs"))
  copyFileSync(join(fixture, "persistent.mjs"), join(root, "persistent.mjs"))
  copyFileSync(join(fixture, "ceilings.mjs"), join(root, "ceilings.mjs"))
  copyFileSync(join(fixture, "catalog-check.mjs"), join(root, "catalog-check.mjs"))
  copyFileSync(join(fixture, "gateway-check.mjs"), join(root, "gateway-check.mjs"))
  copyFileSync(join(fixture, "../../../crates/agent-kit-opencode/src/opencode/sdk/catalog.mjs"), join(root, "catalog.mjs"))
  copyFileSync(join(fixture, "pages.mjs"), join(root, "pages.mjs"))
  copyFileSync(join(fixture, "watch-host.mjs"), join(root, "watch-host.mjs"))
  copyFileSync(join(fixture, "packages.mjs"), join(root, "packages.mjs"))
  copyFileSync(join(fixture, "oauth.mjs"), join(root, "oauth.mjs"))
  copyFileSync(join(fixture, "codemode.mjs"), join(root, "codemode.mjs"))
  copyFileSync(join(fixture, "../../../crates/agent-kit-opencode/src/opencode/sdk/copilot.mjs"), join(root, "copilot.mjs"))
  copyFileSync(join(fixture, "copilot-test.mjs"), join(root, "copilot-test.mjs"))
  copyFileSync(join(fixture, "recovery.mjs"), join(root, "recovery.mjs"))
  copyFileSync(join(fixture, "../../../crates/agent-kit-opencode/src/opencode/sdk/cells.mjs"), join(root, "cells.mjs"))
  copyFileSync(join(fixture, "../../../crates/agent-kit-opencode/src/opencode/sdk/checkpoints.mjs"), join(root, "checkpoints.mjs"))
  copyFileSync(join(fixture, "../../../crates/agent-kit-opencode/src/opencode/sdk/automation.mjs"), join(root, "automation.mjs"))
  copyFileSync(join(fixture, "../../../crates/agent-kit-opencode/src/opencode/sdk/calendar.mjs"), join(root, "calendar.mjs"))
  copyFileSync(join(fixture, "http.mjs"), join(root, "http.mjs"))
  copyFileSync(join(fixture, "events.mjs"), join(root, "events.mjs"))
  copyFileSync(join(fixture, "startup.mjs"), join(root, "startup.mjs"))
  copyFileSync(join(fixture, "config-text.mjs"), join(root, "config-text.mjs"))
  copyFileSync(join(fixture, "claude.mjs"), join(root, "claude.mjs"))
  copyFileSync(join(fixture, "claude-bridge.mjs"), join(root, "claude-bridge.mjs"))
  copyFileSync(join(fixture, "claude-sync.mjs"), join(root, "claude-sync.mjs"))
  copyFileSync(join(fixture, "claude-registry.mjs"), join(root, "claude-registry.mjs"))
  copyFileSync(join(fixture, "cancel.mjs"), join(root, "cancel.mjs"))
  copyFileSync(join(fixture, "automations.mjs"), join(root, "automations.mjs"))
  copyFileSync(join(fixture, "lifecycle.mjs"), join(root, "lifecycle.mjs"))
  copyFileSync(join(fixture, "watch.mjs"), join(root, "watch.mjs"))
  copyFileSync(join(fixture, "edit.mjs"), join(root, "edit.mjs"))
  copyFileSync(join(fixture, "diagnostics.mjs"), join(root, "diagnostics.mjs"))
  copyFileSync(join(fixture, "skills.mjs"), join(root, "skills.mjs"))
  copyFileSync(join(fixture, "../../../crates/agent-kit-opencode-config/src/opencode/config/normalize.mjs"), join(root, "normalize.mjs"))
  copyFileSync(join(fixture, "login.mjs"), join(root, "login.mjs"))
  copyFileSync(join(fixture, "../../../crates/agent-kit-opencode-client/src/opencode/api/terminal/port.mjs"), join(root, "port.mjs"))
  copyFileSync(join(fixture, "../../../crates/agent-kit-opencode-client/src/opencode/api/mcp/client.mjs"), join(root, "client.mjs"))
  copyFileSync(join(fixture, "integration.mjs"), join(root, "integration.mjs"))
  copyFileSync(join(fixture, "discovery.mjs"), join(root, "discovery.mjs"))
  copyFileSync(join(fixture, "workspace.mjs"), join(root, "workspace.mjs"))
  writeFileSync(module, 'export { OpenCode } from "@opencode/sdk"\n')
  const effect = join(root, "sdk-effect.mjs")
  writeFileSync(effect, [
    'export { OpenCode } from "@opencode/sdk/effect"',
    'export { fromPromise } from "@opencode/core/plugin/promise"',
    'export { Effect, Exit, Scope, Stream, Schema } from "effect"',
  ].join("\n"))

  function installed(name, version, executable) {
    const pkg = join(root, "node_modules", name)
    const meta = JSON.parse(readFileSync(join(pkg, "package.json"), "utf8"))
    assert.equal(meta.name, name)
    assert.equal(meta.version, version)
    console.log(name, meta.version)
    if (!executable) return
    const files = readdirSync(pkg, { recursive: true, withFileTypes: true })
      .filter(file => file.isFile() && executable.test(file.name))
    assert.equal(files.length, 1, `Expected a single executable in ${name}`)
    return join(files[0].parentPath, files[0].name)
  }

  installed("@opencode/sdk", "2.7.0")
  installed("@opencode/client", "2.7.0")
  installed("@opencode/codemode", "2.7.0")
  installed("@opencode/plugin", "2.7.0")
  const binary = installed("@opencode/cli-darwin-arm64", "2.7.0", /^opencode(?:\.exe)?$/)
  const runtime = installed("@oven/bun-darwin-aarch64", "1.3.14", /^bun$/)
  const ripgrep = installed("@vscode/ripgrep-darwin-arm64", "1.18.0", /^rg$/)
  const daemon = installed("@opencode/pty-darwin-arm64", "0.6.1", /^opencode-pty$/)
  chmodSync(daemon, 0o700)
  const probes = await formatters(root)
  execFileSync("cargo", [
    "nextest", "run", "--locked", "--all-features", "-p", "canonic-agent-kit",
    "--test", "opencode_sdk", "--test", "opencode_native", "--run-ignored", "only",
    "--no-fail-fast", "--test-threads", "1", "--no-tests=fail",
    "--success-output", "final",
    "-E", "test(=isolated_embedded_session_persists_across_private_sdk_hosts) | " +
      "test(=isolated_embedded_turn_reopens_in_effect) | " +
      "test(=isolated_embedded_turn_uses_rust_transport) | " +
      "test(=isolated_embedded_turn_dispatches_an_application_tool) | " +
      "test(=isolated_embedded_project_resolves_catalog_and_assets) | " +
      "test(=isolated_embedded_project_activates_skills_and_runs_commands) | " +
      "test(=isolated_embedded_reload_preserves_projects_and_private_scratch) | " +
      "test(=isolated_embedded_history_reverts_only_the_reviewed_branch) | " +
      "test(=isolated_embedded_session_controls_correlate_delivery_and_viewed_time) | " +
      "test(=isolated_embedded_manual_compaction_resolves_the_delivered_message) | " +
      "test(=isolated_compaction_thresholds_match_the_native_calculator) | " +
      "test(=isolated_native_file_pages_and_model_tool_visibility_match) | " +
      "test(=isolated_model_reads_searches_edits_and_writes_files) | " +
      "test(=isolated_model_applies_a_patch_with_a_move) | " +
      "test(=isolated_model_formats_edits_and_writes_in_order) | " +
      "test(=isolated_model_formats_only_the_patch_destination) | " +
      "test(=isolated_embedded_automatic_compaction_keeps_the_next_input) | " +
      "test(=isolated_embedded_compaction_recovers_from_provider_overflow) | " +
      "test(=isolated_embedded_checkpoint_trigger_recovers_and_switches_models) | " +
      "test(=isolated_embedded_persistent_mode_restores_reminders_and_retires_the_budget) | " +
      "test(=isolated_embedded_warming_discards_proposals_and_stops_on_a_cache_miss) | " +
      "test(=isolated_embedded_local_model_catalogs_match_all_three_plugins) | " +
      "test(=isolated_embedded_gateway_sign_in_rotates_and_revokes_a_private_grant) | " +
      "test(=isolated_embedded_gateway_catalogs_match_native_pages_and_metadata) | " +
      "test(=isolated_embedded_instruction_deltas_survive_restart_and_retire_removed_sources) | " +
      "test(=isolated_embedded_skill_catalog_reuses_and_replaces_files_across_restarts) | " +
      "test(=isolated_embedded_subagent_reports_twice_to_the_same_parent) | " +
      "test(=isolated_embedded_side_question_follow_up_and_reviewed_handoff) | " +
      "test(=isolated_embedded_joined_subagent_recovers_held_work_after_restart) | " +
      "test(=isolated_embedded_roles_match_ordered_permissions_and_visibility) | " +
      "test(=isolated_embedded_code_mode_returns_a_checked_worker_value) | " +
      "test(=isolated_embedded_code_mode_reuses_a_worker_and_generates_without_history) | " +
      "test(=isolated_embedded_program_keeps_data_and_console_output_separate) | " +
      "test(=isolated_embedded_checkpoint_endpoint_recovers_and_switches_models) | " +
      "test(=isolated_embedded_timer_retains_one_manual_delivery_after_restart) | " +
      "test(=isolated_embedded_event_watch_resumes_from_the_accepted_delivery) | " +
      "test(=isolated_embedded_background_job_cancels_only_the_selected_shell) | " +
      "test(=isolated_embedded_blocking_shell_moves_to_the_background) | " +
      "test(=isolated_embedded_interrupt_stops_only_running_work) | " +
      "test(=isolated_embedded_credentials_reconcile_across_hosts) | " +
      "test(=isolated_embedded_forms_reconcile_answers_and_cancellation) | " +
      "test(=isolated_embedded_permissions_reconcile_sessions_and_grants) | " +
      "test(=isolated_embedded_mcp_reconnects_and_routes_app_calls) | " +
      "test(=isolated_embedded_binary_files_round_trip) | " +
      "test(=isolated_embedded_checkout_resolves_a_collision_and_preserves_the_root) | " +
      "test(=isolated_embedded_terminal_changes_size_and_issues_a_ticket) | " +
      "test(=isolated_embedded_persistent_terminal_checks_the_screen_and_stops_its_daemon) | " +
      "test(=isolated_embedded_terminal_survives_sdk_handoff) | " +
      "test(=isolated_embedded_blobs_keep_shared_bytes_after_one_removal) | " +
      "test(=isolated_embedded_artifacts_stay_local) | " +
      "test(=isolated_embedded_shell_output_resumes_by_cursor) | " +
      "test(=isolated_embedded_events_filter_cancel_and_reconnect) | " +
      "test(=isolated_embedded_discovery_selects_a_search_provider_and_preserves_references) | " +
      "test(=isolated_embedded_git_package_updates_reactivate_and_persist) | " +
      "test(=isolated_embedded_voice_negotiates_keyless_token_and_sdp_transports) | " +
      "test(=isolated_embedded_global_generation_uses_the_configured_pricing_tiers) | " +
      "test(=isolated_embedded_video_job_resumes_after_process_replacement) | " +
      "test(=isolated_embedded_assets_retain_filtered_counts_and_verified_bytes) | " +
      "test(=isolated_embedded_session_move_waits_for_the_active_turn_and_view_checks_idle) | " +
      "test(=isolated_embedded_eviction_retires_bindings_but_keeps_other_services_loaded) | " +
      "test(=isolated_embedded_diagnostic_restricts_the_disposable_process_receipt) | " +
      "test(=isolated_embedded_generation_checks_the_image_byte_budget) | " +
      "test(=isolated_embedded_generation_correlates_typed_decisions_and_refusals) | " +
      "test(=isolated_embedded_generation_delivers_speech_deltas_as_binary_audio) | " +
      "test(=isolated_embedded_generation_preserves_word_timing_from_audio_uploads) | " +
      "test(=isolated_embedded_logins_refresh_oauth_and_cancel_plugin_commands) | " +
      "test(=isolated_embedded_origin_loads_remote_commands_and_clears_them_on_logout) | " +
      "test(=isolated_embedded_spaces_resume_pages_and_recover_after_restart) | " +
      "test(=isolated_embedded_space_subscriptions_deliver_catch_up_and_deletion) | " +
      "test(=isolated_embedded_inbox_recovers_after_stream_and_process_loss) | " +
      "test(=isolated_embedded_instances_share_and_restore_plugins) | " +
      "test(=isolated_embedded_workspaces_recover_and_replace_bindings) | " +
      "test(=isolated_embedded_transfer_checks_redaction_and_conflict) | " +
      "test(=isolated_embedded_plugin_dispatches_typed_rpc) | " +
      "test(=isolated_embedded_plugin_replacement_preserves_the_admitted_callback) | " +
      "test(=isolated_opencode_acp_session_survives_process_replacement) | " +
      "test(=prompt::isolated_opencode_acp_turn_replays_cancels_and_resumes) | " +
      "test(=redirect::family::isolated_acp_follows_nested_child_notifications) | " +
      "test(=redirect::isolated_acp_injects_reviewed_blocks_during_an_active_turn) | " +
      "test(=redirect::isolated_acp_scopes_two_pages_and_rejects_stale_attachments) | " +
      "test(=redirect::isolated_acp_login_negotiates_three_fresh_handshakes) | " +
      "test(=content::isolated_acp_compaction_and_replay_keep_one_summary) | " +
      "test(=content::isolated_acp_model_and_effort_survive_reload_and_reset) | " +
      "test(=content::isolated_acp_uses_the_primary_agent_model_and_effort) | " +
      "test(=content::isolated_acp_replaces_http_grants_and_retires_tools_on_close) | " +
      "test(=content::isolated_acp_releases_shared_tools_only_after_the_last_close) | " +
      "test(=content::isolated_acp_resolves_resources_and_images) | " +
      "test(=content::isolated_acp_lists_commands_and_routes_slash_input) | " +
      "test(=content::isolated_acp_command_supersedes_the_same_named_skill) | " +
      "test(=content::isolated_acp_permission_diffs_and_saved_grants) | " +
      "test(=content::isolated_acp_cancel_keeps_a_sibling_permission_live) | " +
      "test(=content::isolated_acp_question_includes_reviewed_custom_choices) | " +
      "test(=cli::isolated_cli_resumes_exports_and_restores_a_private_session) | " +
      "test(=codemode::isolated_cells_restore_bindings_and_resume_one_pending_read) | " +
      "test(=server::isolated_local_terminal_resizes_and_replays_by_cursor) | " +
      "test(=server::isolated_persistent_terminal_replays_transfers_control_and_exits) | " +
      "test(=server::isolated_client_mcp_registers_calls_and_retires_on_disconnect) | " +
      "test(=server::isolated_browser_attachment_ends_on_socket_close) | " +
      "test(=oauth::selected_account_refresh_with_official_provider) | " +
      "test(=oauth::isolated_copilot_catalog_refreshes_auto_and_persistent_variants) | " +
      "test(=recovery::isolated_early_mcp_changes_and_recovered_subagent_cursors) | " +
      "test(=oauth::isolated_http_negotiation_and_session_expiry) | " +
      "test(=events::isolated_polling_resumes_after_publisher_recovery) | " +
      "test(=oauth::isolated_stdio_startup_recovers_late_discovery) | " +
      "test(=config::isolated_command_and_config_text_matches_native_readers) | " +
      "test(=claude::isolated_claude_provider_tracks_catalog_updates_and_aliases) | " +
      "test(=bridge::isolated_claude_tool_calls_and_stream_parts_match) | " +
      "test(=claude_sync::isolated_claude_checkpoint_and_launch_readers_agree) | " +
      "test(=claude_sync::isolated_claude_registry_refuses_missing_directory_and_forgets_profiles) | " +
      "test(=cancel::isolated_cancel_distinguishes_settled_work_from_direct_idle_children) | " +
      "test(=automations::isolated_local_automation_tools_preserve_targets_and_project_views) | " +
      "test(=lifecycle::isolated_automation_storage_matches_timer_and_event_transitions) | " +
      "test(=watch::isolated_config_watches_include_real_targets_and_policy_precedes_mcp_setup) | " +
      "test(=edit::isolated_edit_plugin_conflicts_preserve_read_gate_and_line_selection) | " +
      "test(=diagnostics::isolated_provider_failures_and_command_file_mentions) | " +
      "test(=skills::isolated_skill_client_reads_bundled_and_generated_files) | " +
      "test(=config::isolated_config_conversion_preserves_review_and_native_priority) | " +
      "test(=server::accounts::isolated_server_switches_the_active_provider_across_restarts) | " +
      "test(=server::event_watch::isolated_server_resumes_the_watch_after_replacing_the_publisher) | " +
      "test(=server::isolated_server_session_survives_process_replacement) | " +
      "test(=server::isolated_server_with_local_session_routes)"
  ], {
    stdio: "inherit",
    env: {
      ...process.env, TMPDIR: root, AGENT_KIT_LIVE_RUNTIME: runtime, AGENT_KIT_LIVE_ACP_LOOPBACK: "1",
      AGENT_KIT_LIVE_LOCAL_PTY: join(root, "terminal.mjs"),
      AGENT_KIT_LIVE_BROWSER_SOCKET: join(root, "browser-socket.mjs"),
      AGENT_KIT_LIVE_PERSISTENT: join(root, "persistent.mjs"),
      AGENT_KIT_LIVE_CEILINGS: join(root, "ceilings.mjs"),
      AGENT_KIT_LIVE_PAGES: join(root, "pages.mjs"),
      AGENT_KIT_LIVE_FORMATTERS: probes,
      AGENT_KIT_LIVE_WATCH_SDK: join(root, "watch-host.mjs"),
      AGENT_KIT_LIVE_PACKAGE_SDK: join(root, "packages.mjs"),
      AGENT_KIT_LIVE_PACKAGE_NODE: packageNode,
      AGENT_KIT_LIVE_MCP_OAUTH: join(root, "oauth.mjs"),
      AGENT_KIT_LIVE_CODEMODE: join(root, "codemode.mjs"),
      AGENT_KIT_LIVE_COPILOT: join(root, "copilot-test.mjs"),
      AGENT_KIT_LIVE_RECOVERY: join(root, "recovery.mjs"),
      AGENT_KIT_LIVE_MCP_HTTP: join(root, "http.mjs"),
      AGENT_KIT_LIVE_MCP_EVENTS: join(root, "events.mjs"),
      AGENT_KIT_LIVE_MCP_STARTUP: join(root, "startup.mjs"),
      AGENT_KIT_LIVE_CONFIG_TEXT: join(root, "config-text.mjs"),
      AGENT_KIT_LIVE_CLAUDE: join(root, "claude.mjs"),
      AGENT_KIT_LIVE_CLAUDE_BRIDGE: join(root, "claude-bridge.mjs"),
      AGENT_KIT_LIVE_CLAUDE_SYNC: join(root, "claude-sync.mjs"),
      AGENT_KIT_LIVE_CLAUDE_REGISTRY: join(root, "claude-registry.mjs"),
      AGENT_KIT_LIVE_CANCEL: join(root, "cancel.mjs"),
      AGENT_KIT_LIVE_AUTOMATIONS: join(root, "automations.mjs"),
      AGENT_KIT_LIVE_LIFECYCLE: join(root, "lifecycle.mjs"),
      AGENT_KIT_LIVE_CONFIG_WATCH: join(root, "watch.mjs"),
      AGENT_KIT_LIVE_EDIT_HINTS: join(root, "edit.mjs"),
      AGENT_KIT_LIVE_DIAGNOSTICS: join(root, "diagnostics.mjs"),
      AGENT_KIT_LIVE_MCP_SKILLS: join(root, "skills.mjs"),
      AGENT_KIT_LIVE_NORMALIZE: join(root, "normalize.mjs"),
      AGENT_KIT_LIVE_PAIR:"1", AGENT_KIT_LIVE_OPENAPI: schema,
      AGENT_KIT_LIVE_CLIENT_LOOPBACK: "1", AGENT_KIT_LIVE_CLIENT_MCP: join(root, "client-mcp.mjs"),
      AGENT_KIT_LIVE_CLI_LOOPBACK: "1",
      AGENT_KIT_LIVE_PLUGIN: join(root, "plugin.mjs"), AGENT_KIT_LIVE_RPC: join(root, "rpc.mjs"),
      AGENT_KIT_LIVE_WORKSPACE: join(root, "workspace.mjs"),
      AGENT_KIT_LIVE_INTEGRATION: join(root, "integration.mjs"),
      AGENT_KIT_LIVE_DISCOVERY: join(root, "discovery.mjs"),
      AGENT_KIT_LIVE_RIPGREP: ripgrep,
      AGENT_KIT_LIVE_PTY: daemon,
      AGENT_KIT_LIVE_SDK: module, AGENT_KIT_LIVE_EFFECT_SDK: effect, AGENT_KIT_LIVE_BINARY: binary
    }
  })
} finally {
  rmSync(root, { recursive: true, force: true })
}
