import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {mkdtempSync, rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';

// The Windows-only flows no other platform compiles (#2065). Each test target is
// named explicitly so the selection never runs transport_flow, whose Windows
// branches only switch a backend, and the compiled binary has to hold every
// name: a renamed or removed case fails this step instead of running nothing.
// `flows` and scripts/ci-changes.mjs's `windows_native` paths describe the same
// tests: the paths decide whether this step runs, this list decides what it runs.
// Change both together. If a test here lives outside those paths, a PR touching it
// reaches this step only on the daily sweep or through another matching file; a
// Windows-only test left out of `flows` never runs, the daily sweep included.
export const flows = [
  {package: 'dim-agent-capabilities', target: 'capabilities_flow', tests: [
    'file_storage_flow::file_storage_flow',
    'host_platform_windows_flow::a_helper_without_a_backend_reports_no_confinement_and_keeps_every_limit',
    'host_platform_windows_flow::agent_exec_filters_sentinel_and_keeps_windows_essentials',
    'host_platform_windows_flow::windows_sandbox_probe_reports_backend_honestly_and_refuses_strict_when_unavailable',
    'host_platform_windows_flow::unsandboxed_persistent_powershell_runs_commands_in_conpty',
    'host_platform_windows_flow::mxc_exec_enforces_model_a_boundaries_grants_temp_and_junctions',
    'host_platform_windows_flow::mxc_persistent_shell_runs_powershell_in_conpty_refreshes_grants_and_kills_descendants',
    'host_platform_windows_flow::write_restricted_runs_cmd_powershell_and_git_via_pipe_and_conpty',
    'host_platform_windows_flow::write_restricted_enforces_workspace_temp_grants_and_blocks_outside_and_junctions',
    'host_platform_windows_flow::write_restricted_preserves_dacl_inheritance_and_protected_flag_across_stamp_and_revoke',
    'host_platform_windows_flow::write_restricted_revokes_via_host_platform_and_prunes_deleted_root',
    'host_platform_windows_flow::write_restricted_refuses_network_off_and_reports_truthful_prompt_boundary',
    'host_platform_windows_flow::write_restricted_cancellation_terminates_descendant_tree_via_job_object',
    'host_platform_windows_flow::write_restricted_shares_session_temp_across_commands_and_isolates_sessions',
    'workspace_files::atomic_mutations_preserve_native_security',
    'workspace_files::bounded_windows_path_spellings_resolve_in_every_file_tool',
    'workspace_files::bounded_windows_refuses_outside_and_escaping_junctions_uniformly',
    'workspace_files::session_search_failures_keep_the_tool_diagnostics_across_presets',
    'workspace_files::bounded_windows_session_resolves_the_same_target_for_approval_and_execution',
    'workspace_files::windows_path_spellings_resolve_existing_targets_in_every_file_tool',
    'workspace_files::windows_drive_relative_paths_are_rejected_by_every_file_tool',
    'workspace_files::windows_search_reports_missing_and_locked_paths_separately',
  ]},
  {package: 'dim-app-server', target: 'app_server_flow', tests: [
    'named_pipe_flow::native_client_authenticates_before_rpc_and_exits_without_stdin_eof',
    'named_pipe_flow::named_pipe_is_private_exclusive_and_shares_session_cleanup',
    'named_pipe_flow::the_native_client_reports_the_bridge_close_after_a_daemon_restart',
    'storage_flow::offline_migration_flushes_staging_and_backup_and_preserves_existing_backup_sidecars',
    'windows_output_isolation_flow::drive_absolute_overlap_refuses_create_and_fork',
    'windows_output_isolation_flow::legacy_single_component_ids_remain_operable',
    'windows_output_isolation_flow::verbatim_overlap_refuses_create_and_fork',
    'windows_write_grant_revocation_flow::grant_removal_revokes_windows_cap_sid_aces_respecting_shared_and_active_references',
    'worktree_removal_flow::a_non_force_removal_refuses_an_unregistered_directory',
  ]},
];

if (import.meta.main) {
  for (const flow of flows) console.log(`${flow.package} ${flow.target}: ${flow.tests.join(', ')}`);
  if (process.argv.includes('--list')) process.exit(0);
  assert.equal(process.platform, 'win32', 'Native Windows flows require Windows');
  process.chdir(fileURLToPath(new URL('../', import.meta.url)));
  const temporary = mkdtempSync(join(tmpdir(), 'dim-windows-ci-'));
  try {
    const env = {...process.env, DIMCODE_HOME: join(temporary, 'home')};
    for (const flow of flows) {
      const args = ['test', '--locked', '-p', flow.package, '--test', flow.target];
      const listing = execFileSync('cargo', [...args, '--', '--list', '--format=terse'],
        {encoding: 'utf8', env, stdio: ['ignore', 'pipe', 'inherit']});
      const available = listing.split('\n').filter(line => line.endsWith(': test'))
        .map(line => line.slice(0, -': test'.length));
      for (const test of flow.tests) {
        assert.equal(available.filter(name => name === test).length, 1,
          `Expected one ${test} in ${flow.target}`);
      }
      execFileSync('cargo', [...args, '--', '--exact', ...flow.tests], {env, stdio: 'inherit'});
    }
  } finally {
    rmSync(temporary, {recursive: true, force: true});
  }
}
