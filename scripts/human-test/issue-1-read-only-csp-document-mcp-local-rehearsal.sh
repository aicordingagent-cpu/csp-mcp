#!/usr/bin/env bash
# Human Test の機械確認。実 .clip は開かず、証跡には内容・絶対 path・コマンド全文を残さない。

set -u
set -o pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
project_root="$(cd "${script_dir}/../.." && pwd -P)"
test_name="issue-1-read-only-csp-document-mcp"
timestamp="$(date -u +%Y%m%dT%H%M%SZ)"
evidence_relative="docs/evidence/${test_name}/${timestamp}"
evidence_dir="${project_root}/${evidence_relative}"
mkdir -p "${evidence_dir}"

stdout_log="${evidence_dir}/stdout.log"
stderr_log="${evidence_dir}/stderr.log"
commands_log="${evidence_dir}/commands.log"
summary_json="${evidence_dir}/summary.json"

: > "${stdout_log}"
: > "${stderr_log}"
: > "${commands_log}"

# binary diff と未追跡ファイルは比較用の一時ストリームだけで扱い、内容や path を証跡へ複製しない。
worktree_fingerprint() {
  {
    git -C "${project_root}" diff --no-ext-diff --binary
    git -C "${project_root}" diff --cached --no-ext-diff --binary
    while IFS= read -r -d '' untracked_file; do
      printf '%s\0' "${untracked_file}"
      shasum -a 256 "${project_root}/${untracked_file}"
    done < <(git -C "${project_root}" ls-files --others --exclude-standard -z)
  } | shasum -a 256 | awk '{print $1}'
}

record_step() {
  # コマンド文字列や絶対引数ではなく、固定の相対識別子だけを保存する。
  printf 'step=%s\n' "$1" >> "${commands_log}"
}

run_step() {
  local step_id="$1"
  shift
  record_step "${step_id}"
  if "$@" >/dev/null 2>/dev/null; then
    printf 'step=%s status=passed\n' "${step_id}" >> "${stdout_log}"
    return 0
  fi
  printf 'step=%s status=failed\n' "${step_id}" >> "${stderr_log}"
  overall_status="failed"
  return 1
}

overall_status="passed"
npm_test_status="skipped"
npm_typecheck_status="skipped"
cargo_test_status="skipped"
worktree_status="passed"

before_fingerprint="$(worktree_fingerprint)" || {
  printf 'step=worktree-before status=failed\n' >> "${stderr_log}"
  overall_status="failed"
  before_fingerprint=""
}

if command -v npm >/dev/null 2>&1; then
  run_step "npm-test" npm --prefix "${project_root}" test && npm_test_status="passed" || npm_test_status="failed"
  run_step "npm-typecheck" npm --prefix "${project_root}" run typecheck && npm_typecheck_status="passed" || npm_typecheck_status="failed"
else
  printf 'step=npm status=unavailable\n' >> "${stderr_log}"
  npm_test_status="failed"
  npm_typecheck_status="failed"
  overall_status="failed"
fi

if command -v cargo >/dev/null 2>&1; then
  run_step "cargo-test-workspace-locked" cargo test --manifest-path "${project_root}/Cargo.toml" --workspace --locked && cargo_test_status="passed" || cargo_test_status="failed"
else
  printf 'step=cargo status=unavailable\n' >> "${stderr_log}"
  cargo_test_status="failed"
  overall_status="failed"
fi

after_fingerprint="$(worktree_fingerprint)" || {
  printf 'step=worktree-after status=failed\n' >> "${stderr_log}"
  overall_status="failed"
  after_fingerprint="different"
}
if [ "${before_fingerprint}" != "${after_fingerprint}" ]; then
  printf 'step=worktree-comparison status=changed\n' >> "${stderr_log}"
  worktree_status="failed"
  overall_status="failed"
else
  printf 'step=worktree-comparison status=unchanged\n' >> "${stdout_log}"
fi

printf '{\n' > "${summary_json}"
printf '  "status": "%s",\n' "${overall_status}" >> "${summary_json}"
printf '  "evidence_dir": "%s",\n' "${evidence_relative}" >> "${summary_json}"
printf '  "steps": [\n' >> "${summary_json}"
printf '    {"name":"npm-test","status":"%s"},\n' "${npm_test_status}" >> "${summary_json}"
printf '    {"name":"npm-typecheck","status":"%s"},\n' "${npm_typecheck_status}" >> "${summary_json}"
printf '    {"name":"cargo-test-workspace-locked","status":"%s"},\n' "${cargo_test_status}" >> "${summary_json}"
printf '    {"name":"worktree-comparison","status":"%s"}\n' "${worktree_status}" >> "${summary_json}"
printf '  ],\n' >> "${summary_json}"
printf '  "warnings": ["This rehearsal does not open a user .clip file or retain command output."]\n' >> "${summary_json}"
printf '}\n' >> "${summary_json}"

printf 'evidence_dir=%s\n' "${evidence_relative}"
if [ "${overall_status}" = "passed" ]; then
  exit 0
fi
exit 1
