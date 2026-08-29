#!/usr/bin/env bash
# Human Test の機械確認。実 .clip を開かず、evidence 以外の worktree 変更を失敗として扱う。

set -u

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
project_root="$(cd "${script_dir}/../.." && pwd -P)"
test_name="issue-1-read-only-csp-document-mcp"
timestamp="$(date -u +%Y%m%dT%H%M%SZ)"
evidence_dir="${project_root}/docs/evidence/${test_name}/${timestamp}"
mkdir -p "${evidence_dir}"

stdout_log="${evidence_dir}/stdout.log"
stderr_log="${evidence_dir}/stderr.log"
commands_log="${evidence_dir}/commands.log"
summary_json="${evidence_dir}/summary.json"
before_snapshot="${evidence_dir}/worktree-before.txt"
after_snapshot="${evidence_dir}/worktree-after.txt"
worktree_delta="${evidence_dir}/worktree-delta.txt"

: > "${stdout_log}"
: > "${stderr_log}"
: > "${commands_log}"

snapshot_worktree() {
  git -C "${project_root}" status --porcelain=v1 --untracked-files=all
  git -C "${project_root}" diff --no-ext-diff --binary
  git -C "${project_root}" diff --cached --no-ext-diff --binary
  while IFS= read -r -d '' untracked_file; do
    shasum -a 256 "${project_root}/${untracked_file}"
  done < <(git -C "${project_root}" ls-files --others --exclude-standard -z)
}

record_command() {
  printf '$' >> "${commands_log}"
  printf ' %q' "$@" >> "${commands_log}"
  printf '\n' >> "${commands_log}"
}

overall_status="passed"
npm_test_status="skipped"
npm_typecheck_status="skipped"
cargo_test_status="skipped"
worktree_status="passed"

record_command git -C "${project_root}" status/diff/snapshot
snapshot_worktree > "${before_snapshot}" 2>> "${stderr_log}" || overall_status="failed"

run_step() {
  local step_name="$1"
  shift
  record_command "$@"
  if "$@" >> "${stdout_log}" 2>> "${stderr_log}"; then
    printf '%s: passed\n' "${step_name}" >> "${stdout_log}"
    return 0
  fi
  printf '%s: failed\n' "${step_name}" >> "${stderr_log}"
  overall_status="failed"
  return 1
}

if command -v npm >/dev/null 2>&1; then
  run_step "npm test" npm --prefix "${project_root}" test && npm_test_status="passed" || npm_test_status="failed"
  run_step "npm typecheck" npm --prefix "${project_root}" run typecheck && npm_typecheck_status="passed" || npm_typecheck_status="failed"
else
  printf 'npm is not available\n' >> "${stderr_log}"
  npm_test_status="failed"
  npm_typecheck_status="failed"
  overall_status="failed"
fi

if command -v cargo >/dev/null 2>&1; then
  run_step "cargo test" cargo test --manifest-path "${project_root}/Cargo.toml" --workspace && cargo_test_status="passed" || cargo_test_status="failed"
else
  printf 'cargo is not available\n' >> "${stderr_log}"
  cargo_test_status="failed"
  overall_status="failed"
fi

record_command git -C "${project_root}" status/diff/snapshot
snapshot_worktree > "${after_snapshot}" 2>> "${stderr_log}" || overall_status="failed"
if ! cmp -s "${before_snapshot}" "${after_snapshot}"; then
  diff -u "${before_snapshot}" "${after_snapshot}" > "${worktree_delta}" 2>/dev/null || true
  printf 'worktree changed outside docs/evidence\n' >> "${stderr_log}"
  worktree_status="failed"
  overall_status="failed"
fi

printf '{\n' > "${summary_json}"
printf '  "status": "%s",\n' "${overall_status}" >> "${summary_json}"
printf '  "evidence_dir": "%s",\n' "${evidence_dir}" >> "${summary_json}"
printf '  "steps": [\n' >> "${summary_json}"
printf '    {"name":"npm test","status":"%s"},\n' "${npm_test_status}" >> "${summary_json}"
printf '    {"name":"npm typecheck","status":"%s"},\n' "${npm_typecheck_status}" >> "${summary_json}"
printf '    {"name":"cargo test --workspace","status":"%s"},\n' "${cargo_test_status}" >> "${summary_json}"
printf '    {"name":"worktree comparison","status":"%s"}\n' "${worktree_status}" >> "${summary_json}"
printf '  ],\n' >> "${summary_json}"
printf '  "warnings": ["This rehearsal does not open a user .clip file."]\n' >> "${summary_json}"
printf '}\n' >> "${summary_json}"

printf 'evidence_dir=%s\n' "${evidence_dir}"
if [ "${overall_status}" = "passed" ]; then
  exit 0
fi
exit 1
