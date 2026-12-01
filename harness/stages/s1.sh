#!/usr/bin/env bash
# Stage S1 — Foundation: `makefast init` and `makefast plan` with OpenTofu and Terraform.
# Written from docs/plans/slice-1.md and docs/plans/product-plan.md §7 row 1 (commit 1b4eea2).
#
# CHECK: S1-01 baseline — init without --force refuses to overwrite an existing makefast.toml
# CHECK: S1-02 new — bare --no-prompt init creates no .makefast/ state directory
# CHECK: S1-03 new — bare --no-prompt init reports scan findings, sets mode="ask" and [iac] opentofu/infra, and writes no unconfirmed sections
# CHECK: S1-04 new — opentofu init reports root module infra/, CI workflow, Dockerfile, and compose.yaml
# CHECK: S1-05 new — opentofu init writes [project], [iac], [approval], and [app] with no unconfirmed sections or cloud
# CHECK: S1-06 new — opentofu init creates no .makefast/ state directory
# CHECK: S1-07 new — opentofu bare plan exits 0, reads [iac], initializes infra/.terraform, and reports counts
# CHECK: S1-08 new — opentofu bare plan renders + terraform_data.added, ~ terraform_data.updated, and - terraform_data.removed
# CHECK: S1-09 new — opentofu bare plan reads non-default backend state so terraform_data.kept is a no-op
# CHECK: S1-10 new — opentofu bare plan creates no .makefast/ state directory
# CHECK: S1-11 new — opentofu plan on invalid HCL exits non-zero with the engine error for main.tf
# CHECK: S1-12 new — opentofu plan with only terraform on PATH exits non-zero naming OpenTofu
# CHECK: S1-13 new — opentofu plan with only terraform on PATH does not run terraform or create infra/.terraform
# CHECK: S1-14 new — opentofu plan with only terraform on PATH never prints the terraform version
# CHECK: S1-15 new — opentofu runs leave no makefast.tfplan in infra/
# CHECK: S1-16 new — terraform init reports root module infra/, CI workflow, Dockerfile, and compose.yaml
# CHECK: S1-17 new — terraform init writes [project], [iac], [approval], and [app] with no unconfirmed sections or cloud
# CHECK: S1-18 new — terraform init creates no .makefast/ state directory
# CHECK: S1-19 new — terraform bare plan exits 0, reads [iac], initializes infra/.terraform, and reports counts
# CHECK: S1-20 new — terraform bare plan renders + terraform_data.added, ~ terraform_data.updated, and - terraform_data.removed
# CHECK: S1-21 new — terraform bare plan reads non-default backend state so terraform_data.kept is a no-op
# CHECK: S1-22 new — terraform bare plan creates no .makefast/ state directory
# CHECK: S1-23 new — terraform plan on invalid HCL exits non-zero with the engine error for main.tf
# CHECK: S1-24 new — terraform plan with only tofu on PATH exits non-zero naming Terraform
# CHECK: S1-25 new — terraform plan with only tofu on PATH does not run tofu or create infra/.terraform
# CHECK: S1-26 new — terraform plan with only tofu on PATH never prints the opentofu version
# CHECK: S1-27 new — terraform runs leave no makefast.tfplan in infra/
# CHECK: S1-28 new — $WORK/repo retains the Terraform makefast.toml with [iac] and [app] for S2

set -euo pipefail

# shellcheck source=../lib.sh
. "$HARNESS_ROOT/lib.sh"

# Run a command from inside `$dir` via `run_cmd` without subshell variable loss.
s1_run_in_dir() {
  local prefix="$1"
  local dir="$2"
  shift 2
  local saved_pwd
  saved_pwd="$(pwd -P)"
  cd "$dir"
  run_cmd "$prefix" "$@"
  cd "$saved_pwd"
}

# Return comma-separated missing scan-report substrings, or empty when all are present.
# Checks both section labels and paths from `RepoScan::render_report` so a broken scanner
# that only echoes CLI flags cannot pass.
s1_missing_scan_needles() {
  local out="$1"
  local missing=""
  local needle
  for needle in \
    "OpenTofu/Terraform configuration" \
    "root module" \
    "infra" \
    "Dockerfiles" \
    "Dockerfile" \
    "Compose files" \
    "compose.yaml" \
    "GitHub Actions workflows" \
    ".github/workflows/ci.yml"
  do
    case "$out" in
      *"$needle"*) ;;
      *) missing="${missing:+$missing, }$needle" ;;
    esac
  done
  printf '%s' "$missing"
}

# Validate active TOML sections and scoped key/value pairs using POSIX `awk`.
# Mode `bare`: allowlist `{[project], [iac], [approval]}` only.
# Mode `full`: allowlist `{[project], [iac], [approval], [[app.services]], [[app.databases]]}`.
s1_verify_toml() {
  local toml_path="$1"
  local mode="$2"
  local engine_cfg="$3"

  awk -v mode="$mode" -v engine="$engine_cfg" '
    function trim(s) {
      sub(/^[[:space:]]+/, "", s)
      sub(/[[:space:]]+$/, "", s)
      return s
    }
    function strip_comment(line,    i, n, ch, in_dq, in_sq, esc, out) {
      sub(/\r$/, "", line)
      if (line ~ /^[[:space:]]*#/) {
        return ""
      }
      n = length(line)
      in_dq = 0
      in_sq = 0
      esc = 0
      out = ""
      for (i = 1; i <= n; i++) {
        ch = substr(line, i, 1)
        if (esc) {
          esc = 0
          out = out ch
          continue
        }
        if (in_dq) {
          if (ch == "\\") {
            esc = 1
          } else if (ch == "\"") {
            in_dq = 0
          }
          out = out ch
          continue
        }
        if (in_sq) {
          if (ch == "\047") {
            in_sq = 0
          }
          out = out ch
          continue
        }
        if (ch == "#") {
          break
        }
        if (ch == "\"") {
          in_dq = 1
        } else if (ch == "\047") {
          in_sq = 1
        }
        out = out ch
      }
      return trim(out)
    }
    function add_err(msg) {
      if (errs == "") {
        errs = msg
      } else {
        errs = errs "; " msg
      }
    }
    function expect_kv(s, k, expected,    actual) {
      if (!((s SUBSEP k) in kv)) {
        add_err("missing " s " " k "=" expected)
        return
      }
      actual = kv[s SUBSEP k]
      if (actual != expected) {
        add_err(s " " k " expected " expected " got " actual)
      }
    }
    BEGIN {
      sec = ""
      errs = ""
      allowed["[project]"] = 1
      allowed["[iac]"] = 1
      allowed["[approval]"] = 1
      if (mode == "full") {
        allowed["[[app.services]]"] = 1
        allowed["[[app.databases]]"] = 1
      }
    }
    {
      raw = $0
      sub(/\r$/, "", raw)
      if (raw !~ /^[[:space:]]*#/ && raw ~ /^[[:space:]]*\[/) {
        sec = strip_comment(raw)
        sec_count[sec]++
        if (!(sec in allowed)) {
          add_err("disallowed section " sec)
        } else if (sec_count[sec] > 1) {
          add_err("duplicate section " sec)
        }
        next
      }
      line = strip_comment($0)
      if (line == "") {
        next
      }
      eq = index(line, "=")
      if (eq == 0) {
        add_err("unparsed active line: " line)
        next
      }
      k = trim(substr(line, 1, eq - 1))
      v = trim(substr(line, eq + 1))
      any_key[k] = 1
      if (sec == "") {
        add_err("top-level key outside section: " k)
        next
      }
      kv[sec SUBSEP k] = v
    }
    END {
      if (sec_count["[project]"] != 1) add_err("missing [project]")
      if (sec_count["[iac]"] != 1) add_err("missing [iac]")
      if (sec_count["[approval]"] != 1) add_err("missing [approval]")

      if (!("[project]" SUBSEP "name" in kv) || kv["[project]" SUBSEP "name"] !~ /^".+"$/) {
        add_err("missing non-empty [project] name")
      }
      if (("[project]" SUBSEP "cloud" in kv) || ("cloud" in any_key)) {
        add_err("unexpected active cloud key")
      }
      if ("services" in any_key) {
        add_err("unexpected services key")
      }

      expect_kv("[iac]", "engine", "\"" engine "\"")
      expect_kv("[iac]", "dir", "\"infra\"")
      expect_kv("[approval]", "mode", "\"ask\"")

      if (mode == "full") {
        if (sec_count["[[app.services]]"] != 1) add_err("missing [[app.services]]")
        if (sec_count["[[app.databases]]"] != 1) add_err("missing [[app.databases]]")

        expect_kv("[[app.services]]", "name", "\"app\"")
        expect_kv("[[app.services]]", "dockerfile", "\"Dockerfile\"")
        expect_kv("[[app.services]]", "compose_file", "\"compose.yaml\"")
        expect_kv("[[app.services]]", "compose_service", "\"app\"")

        expect_kv("[[app.databases]]", "name", "\"postgres\"")
        expect_kv("[[app.databases]]", "engine", "\"postgres\"")
        expect_kv("[[app.databases]]", "image", "\"postgres:16-alpine\"")
        expect_kv("[[app.databases]]", "compose_file", "\"compose.yaml\"")
        expect_kv("[[app.databases]]", "compose_service", "\"postgres\"")
      }

      if (errs != "") {
        print errs
        exit 1
      }
    }
  ' "$toml_path"
}

# Build non-default local backend state (`infra/state/custom.tfstate`) with the real
# engine against `infra/base/main.tf`, switch `infra/main.tf` to `infra/changed/main.tf`,
# and remove `.terraform`, `.terraform.lock.hcl`, `infra/base`, and `infra/changed` so:
# 1. `infra` is the sole root module in the repository when `makefast init` scans it;
# 2. `makefast plan` must run `init -input=false` (with backend enabled) to initialize
#    `infra/.terraform` and locate `infra/state/custom.tfstate`.
s1_prepare_engine_repo() {
  local repo="$1"
  local engine_bin="$2"

  cp "$repo/infra/base/main.tf" "$repo/infra/main.tf"
  rm -rf "$repo/infra/.terraform" "$repo/infra/.terraform.lock.hcl" "$repo/infra/state"
  mkdir -p "$repo/infra/state"

  local saved_path="$PATH"
  export PATH="$ENGINE_BOTH_DIR:$SYS_BIN_DIR"
  run_cmd S1_PREP_INIT env CHECKPOINT_DISABLE=1 TF_IN_AUTOMATION=1 \
    "$engine_bin" -chdir="$repo/infra" init -input=false -no-color
  if [ "$S1_PREP_INIT_RC" -ne 0 ]; then
    printf 's1.sh: state prep init failed (%s):\n%s\n' "$engine_bin" "$S1_PREP_INIT_ALL" >&2
    export PATH="$saved_path"
    return 1
  fi
  run_cmd S1_PREP_APPLY env CHECKPOINT_DISABLE=1 TF_IN_AUTOMATION=1 \
    "$engine_bin" -chdir="$repo/infra" apply -input=false -auto-approve -no-color
  if [ "$S1_PREP_APPLY_RC" -ne 0 ]; then
    printf 's1.sh: state prep apply failed (%s):\n%s\n' "$engine_bin" "$S1_PREP_APPLY_ALL" >&2
    export PATH="$saved_path"
    return 1
  fi
  export PATH="$saved_path"

  cp "$repo/infra/changed/main.tf" "$repo/infra/main.tf"
  rm -rf \
    "$repo/infra/.terraform" \
    "$repo/infra/.terraform.lock.hcl" \
    "$repo/infra/base" \
    "$repo/infra/changed"
}

# Verify bare `--no-prompt init` (no `--compose-file`, no `--dockerfile`) reports the
# repository scan findings and writes strictly `{[project], [iac], [approval]}`.
s1_check_bare_init() {
  local id="$1"
  local rc="$2"
  local out="$3"
  local toml_path="$4"

  if [ "$rc" -ne 0 ]; then
    fail_check "$id" "bare --no-prompt init exited $rc instead of 0"
    return 0
  fi

  if [ ! -f "$toml_path" ]; then
    fail_check "$id" "bare --no-prompt init did not create $toml_path"
    return 0
  fi

  local missing_scan
  missing_scan="$(s1_missing_scan_needles "$out")"
  if [ -n "$missing_scan" ]; then
    fail_check "$id" "bare --no-prompt init scan output missed: $missing_scan"
    return 0
  fi

  local toml_err=""
  if ! toml_err="$(s1_verify_toml "$toml_path" "bare" "opentofu")"; then
    fail_check "$id" "bare --no-prompt init wrote invalid makefast.toml: $toml_err"
  else
    pass_check "$id" "bare --no-prompt init reported scan findings and wrote only [project], [iac] (opentofu, infra), and [approval] (ask)"
  fi
}

# Verify `init --no-prompt --compose-file compose.yaml --engine <engine>` exit code and scan report.
s1_check_init_report() {
  local id="$1"
  local rc="$2"
  local out="$3"
  local engine_cfg="$4"

  if [ "$rc" -ne 0 ]; then
    fail_check "$id" "init ($engine_cfg) exited $rc instead of 0"
    return 0
  fi

  local missing
  missing="$(s1_missing_scan_needles "$out")"
  if [ -n "$missing" ]; then
    fail_check "$id" "init ($engine_cfg) scan report missed: $missing"
  else
    pass_check "$id" "init ($engine_cfg) exited 0 and reported root module infra/, CI workflow, Dockerfile, and compose.yaml"
  fi
}

# Verify `makefast.toml` written by `init --no-prompt --compose-file compose.yaml --engine <engine>`
# contains strictly `{[project], [iac], [approval], [[app.services]], [[app.databases]]}` with the
# expected per-section keys and no unconfirmed or legacy sections.
s1_check_init_toml() {
  local id="$1"
  local toml_path="$2"
  local engine_cfg="$3"

  if [ ! -f "$toml_path" ]; then
    fail_check "$id" "makefast.toml ($engine_cfg) was not created at $toml_path"
    return 0
  fi

  local toml_err=""
  if ! toml_err="$(s1_verify_toml "$toml_path" "full" "$engine_cfg")"; then
    fail_check "$id" "makefast.toml ($engine_cfg) failed validation: $toml_err"
  else
    pass_check "$id" "makefast.toml ($engine_cfg) has [project], [iac] ($engine_cfg, infra), [approval] (ask), [[app.services]] (app), and [[app.databases]] (postgres) only"
  fi
}

# Verify bare `makefast plan` exit code, engine header, count summary, and `.terraform/` creation.
s1_check_plan_summary() {
  local id="$1"
  local rc="$2"
  local out="$3"
  local engine_display="$4"
  local repo="$5"

  if [ "$rc" -ne 0 ]; then
    fail_check "$id" "bare makefast plan ($engine_display) exited $rc instead of 0"
    return 0
  fi

  if [ ! -d "$repo/infra/.terraform" ]; then
    fail_check "$id" "bare makefast plan ($engine_display) did not initialize infra/.terraform"
    return 0
  fi

  local missing=""
  local needle
  for needle in \
    "$engine_display " \
    "plan for infra" \
    "Plan: 1 to create, 1 to update, 0 to replace, 1 to delete."
  do
    case "$out" in
      *"$needle"*) ;;
      *) missing="${missing:+$missing, }$needle" ;;
    esac
  done

  if [ -n "$missing" ]; then
    fail_check "$id" "bare makefast plan ($engine_display) output missed: $missing"
  else
    pass_check "$id" "bare makefast plan ($engine_display) exited 0, initialized infra/.terraform, and reported expected counts"
  fi
}

# Verify bare `makefast plan` succeeded and shows the created, updated, and deleted resource addresses.
s1_check_plan_resources() {
  local id="$1"
  local rc="$2"
  local out="$3"
  local engine_display="$4"

  if [ "$rc" -ne 0 ]; then
    fail_check "$id" "bare makefast plan ($engine_display) exited $rc instead of 0"
    return 0
  fi

  local missing=""
  local needle
  for needle in \
    "+ terraform_data.added" \
    "~ terraform_data.updated" \
    "- terraform_data.removed"
  do
    case "$out" in
      *"$needle"*) ;;
      *) missing="${missing:+$missing, }$needle" ;;
    esac
  done

  if [ -n "$missing" ]; then
    fail_check "$id" "bare makefast plan ($engine_display) missed resource lines: $missing"
  else
    pass_check "$id" "bare makefast plan ($engine_display) listed + terraform_data.added, ~ terraform_data.updated, and - terraform_data.removed"
  fi
}

# Verify bare `makefast plan` succeeded and read `infra/state/custom.tfstate` so
# `terraform_data.kept` does not appear as any action while appearing in the no-state control.
s1_check_plan_kept_noop() {
  local id="$1"
  local rc="$2"
  local plan_out="$3"
  local nostate_out="$4"
  local engine_label="$5"

  if [ "$rc" -ne 0 ]; then
    fail_check "$id" "$engine_label bare plan exited $rc instead of 0"
    return 0
  fi

  check_not_contains_with_control \
    "$id" \
    "$plan_out" \
    "$nostate_out" \
    "terraform_data.kept" \
    "$engine_label bare plan read infra/state/custom.tfstate so terraform_data.kept is a no-op"
}

# Verify `makefast plan` on invalid HCL exits non-zero and surfaces the engine's `main.tf` error.
s1_check_invalid_hcl() {
  local id="$1"
  local rc="$2"
  local all_out="$3"
  local engine_display="$4"

  if [ "$rc" -eq 0 ]; then
    fail_check "$id" "plan ($engine_display) on invalid HCL unexpectedly exited 0"
    return 0
  fi

  case "$all_out" in
    *"main.tf"*)
      pass_check "$id" "plan ($engine_display) on invalid HCL exited $rc with engine error naming main.tf"
      ;;
    *)
      fail_check "$id" "plan ($engine_display) exited $rc without engine diagnostic for main.tf: $all_out"
      ;;
  esac
}

# Verify `makefast plan` when only the other engine is on PATH fails naming the chosen engine.
s1_check_wrong_engine_msg() {
  local id="$1"
  local rc="$2"
  local all_out="$3"
  local engine_display="$4"
  local engine_bin_name="$5"

  if [ "$rc" -eq 0 ]; then
    fail_check "$id" "plan ($engine_display) with wrong engine on PATH unexpectedly exited 0"
    return 0
  fi

  case "$all_out" in
    *"$engine_display"*not\ found*|*"$engine_bin_name"*not\ found*)
      pass_check "$id" "plan ($engine_display) exited $rc naming $engine_display / $engine_bin_name when missing from PATH"
      ;;
    *)
      fail_check "$id" "plan ($engine_display) exited $rc without naming missing $engine_display / $engine_bin_name: $all_out"
      ;;
  esac
}

# Verify `#2` succeeded, initialized `infra/.terraform` as the real positive control,
# and left no `infra/makefast.tfplan` behind after `#2`..`#4`.
s1_check_no_tfplan() {
  local id="$1"
  local plan_rc="$2"
  local repo="$3"
  local engine_label="$4"

  if [ "$plan_rc" -ne 0 ]; then
    fail_check "$id" "$engine_label bare plan exited $plan_rc instead of 0 before checking infra/makefast.tfplan"
    return 0
  fi

  check_path_absent_with_control \
    "$id" \
    "$repo/infra/makefast.tfplan" \
    "$repo/infra/.terraform" \
    "$engine_label runs initialized infra/.terraform and left no makefast.tfplan in infra/"
}

# ---------------------------------------------------------------------------
# Engine version strings (used in #4 to verify the other engine never ran)
# ---------------------------------------------------------------------------

S1_SAVED_PATH="$PATH"
export PATH="$ENGINE_BOTH_DIR:$SYS_BIN_DIR"

run_cmd S1_TOFU_V env CHECKPOINT_DISABLE=1 "$TOFU_BIN" version
if [ "$S1_TOFU_V_RC" -ne 0 ]; then
  printf 's1.sh: tofu version failed:\n%s\n' "$S1_TOFU_V_ALL" >&2
  exit 1
fi
S1_TOFU_VER_LINE="${S1_TOFU_V_OUT%%$'\n'*}"
S1_TOFU_VER_LINE="${S1_TOFU_VER_LINE%$'\r'}"
S1_TOFU_VER="${S1_TOFU_VER_LINE#OpenTofu v}"
S1_TOFU_VER="${S1_TOFU_VER%% *}"

run_cmd S1_TF_V env CHECKPOINT_DISABLE=1 "$TERRAFORM_BIN" version
if [ "$S1_TF_V_RC" -ne 0 ]; then
  printf 's1.sh: terraform version failed:\n%s\n' "$S1_TF_V_ALL" >&2
  exit 1
fi
S1_TF_VER_LINE="${S1_TF_V_OUT%%$'\n'*}"
S1_TF_VER_LINE="${S1_TF_VER_LINE%$'\r'}"
S1_TF_VER="${S1_TF_VER_LINE#Terraform v}"
S1_TF_VER="${S1_TF_VER%% *}"

# ---------------------------------------------------------------------------
# Prepare OpenTofu copy (`$WORK/repo-opentofu`) and Terraform repo (`$WORK/repo`)
# ---------------------------------------------------------------------------

S1_TOFU_REPO="$WORK/repo-opentofu"
S1_TF_REPO="$WORK/repo"
cp -R "$S1_TF_REPO" "$S1_TOFU_REPO"

s1_prepare_engine_repo "$S1_TOFU_REPO" "$TOFU_BIN"
s1_prepare_engine_repo "$S1_TF_REPO" "$TERRAFORM_BIN"

# ---------------------------------------------------------------------------
# Baseline & bare-init checks (S1-01 to S1-03)
# ---------------------------------------------------------------------------

S1_OVR_REPO="$WORK/repo-overwrite"
cp -R "$S1_TOFU_REPO" "$S1_OVR_REPO"
cat > "$S1_OVR_REPO/makefast.toml" <<'EOF'
[project]
name = "keep-existing-sentinel"
EOF

export PATH="$ENGINE_BOTH_DIR:$SYS_BIN_DIR"
s1_run_in_dir S1_OVR "$S1_OVR_REPO" makefast init --no-prompt
S1_OVR_AFTER="$(cat "$S1_OVR_REPO/makefast.toml" 2>/dev/null || true)"
if [ "$S1_OVR_RC" -ne 0 ] \
  && [[ "$S1_OVR_ALL" == *"already exists"* ]] \
  && [[ "$S1_OVR_ALL" == *"--force"* ]] \
  && [[ "$S1_OVR_AFTER" == *"keep-existing-sentinel"* ]]
then
  pass_check "S1-01" "init without --force refused to overwrite existing makefast.toml and preserved its contents"
else
  fail_check "S1-01" "init without --force did not refuse cleanly (rc=$S1_OVR_RC, out=$S1_OVR_ALL)"
fi

S1_BARE_REPO="$WORK/repo-bare-init"
cp -R "$S1_TOFU_REPO" "$S1_BARE_REPO"
s1_run_in_dir S1_BARE "$S1_BARE_REPO" makefast init --no-prompt

check_path_absent_with_control \
  "S1-02" \
  "$S1_BARE_REPO/.makefast" \
  "$S1_BARE_REPO/makefast.toml" \
  "bare --no-prompt init creates makefast.toml without creating .makefast/"

s1_check_bare_init "S1-03" "$S1_BARE_RC" "$S1_BARE_OUT" "$S1_BARE_REPO/makefast.toml"

# ---------------------------------------------------------------------------
# OpenTofu #1 (`makefast init --no-prompt --compose-file compose.yaml --engine opentofu`)
# ---------------------------------------------------------------------------

export PATH="$ENGINE_BOTH_DIR:$SYS_BIN_DIR"
s1_run_in_dir S1_INIT_TOFU "$S1_TOFU_REPO" \
  makefast init --no-prompt --compose-file compose.yaml --engine opentofu

s1_check_init_report "S1-04" "$S1_INIT_TOFU_RC" "$S1_INIT_TOFU_OUT" "opentofu"
s1_check_init_toml "S1-05" "$S1_TOFU_REPO/makefast.toml" "opentofu"
check_path_absent_with_control \
  "S1-06" \
  "$S1_TOFU_REPO/.makefast" \
  "$S1_TOFU_REPO/makefast.toml" \
  "opentofu init creates makefast.toml without creating .makefast/"

# Prepare isolated copies before #2 creates `infra/.terraform` in `$S1_TOFU_REPO`.
S1_NOSTATE_TOFU="$WORK/repo-nostate-opentofu"
S1_BAD_TOFU="$WORK/repo-bad-opentofu"
S1_WRONG_TOFU="$WORK/repo-wrong-opentofu"
cp -R "$S1_TOFU_REPO" "$S1_NOSTATE_TOFU"
rm -rf "$S1_NOSTATE_TOFU/infra/state"
cp -R "$S1_TOFU_REPO" "$S1_BAD_TOFU"
cat > "$S1_BAD_TOFU/infra/main.tf" <<'EOF'
resource "terraform_data" "broken" {
  input = "unterminated
EOF
cp -R "$S1_TOFU_REPO" "$S1_WRONG_TOFU"

# ---------------------------------------------------------------------------
# OpenTofu #2 & #3 (bare `makefast plan` and invalid-HCL `makefast plan`)
# ---------------------------------------------------------------------------

export PATH="$ENGINE_BOTH_DIR:$SYS_BIN_DIR"
s1_run_in_dir S1_NOSTATE_PLAN_TOFU "$S1_NOSTATE_TOFU" makefast plan
s1_run_in_dir S1_PLAN_TOFU "$S1_TOFU_REPO" makefast plan

s1_check_plan_summary "S1-07" "$S1_PLAN_TOFU_RC" "$S1_PLAN_TOFU_OUT" "OpenTofu" "$S1_TOFU_REPO"
s1_check_plan_resources "S1-08" "$S1_PLAN_TOFU_RC" "$S1_PLAN_TOFU_OUT" "OpenTofu"
s1_check_plan_kept_noop \
  "S1-09" \
  "$S1_PLAN_TOFU_RC" \
  "$S1_PLAN_TOFU_OUT" \
  "$S1_NOSTATE_PLAN_TOFU_OUT" \
  "opentofu"
check_path_absent_with_control \
  "S1-10" \
  "$S1_TOFU_REPO/.makefast" \
  "$S1_TOFU_REPO/infra/.terraform" \
  "opentofu bare plan creates no .makefast/ state directory"

s1_run_in_dir S1_BAD_PLAN_TOFU "$S1_BAD_TOFU" makefast plan
s1_check_invalid_hcl "S1-11" "$S1_BAD_PLAN_TOFU_RC" "$S1_BAD_PLAN_TOFU_ALL" "OpenTofu"

# ---------------------------------------------------------------------------
# Terraform #1 (`makefast init --no-prompt --compose-file compose.yaml --engine terraform`)
# ---------------------------------------------------------------------------

export PATH="$ENGINE_BOTH_DIR:$SYS_BIN_DIR"
s1_run_in_dir S1_INIT_TF "$S1_TF_REPO" \
  makefast init --no-prompt --compose-file compose.yaml --engine terraform

s1_check_init_report "S1-16" "$S1_INIT_TF_RC" "$S1_INIT_TF_OUT" "terraform"
s1_check_init_toml "S1-17" "$S1_TF_REPO/makefast.toml" "terraform"
check_path_absent_with_control \
  "S1-18" \
  "$S1_TF_REPO/.makefast" \
  "$S1_TF_REPO/makefast.toml" \
  "terraform init creates makefast.toml without creating .makefast/"

# Prepare isolated copies before #2 creates `infra/.terraform` in `$S1_TF_REPO`.
S1_NOSTATE_TF="$WORK/repo-nostate-terraform"
S1_BAD_TF="$WORK/repo-bad-terraform"
S1_WRONG_TF="$WORK/repo-wrong-terraform"
cp -R "$S1_TF_REPO" "$S1_NOSTATE_TF"
rm -rf "$S1_NOSTATE_TF/infra/state"
cp -R "$S1_TF_REPO" "$S1_BAD_TF"
cat > "$S1_BAD_TF/infra/main.tf" <<'EOF'
resource "terraform_data" "broken" {
  input = "unterminated
EOF
cp -R "$S1_TF_REPO" "$S1_WRONG_TF"

# ---------------------------------------------------------------------------
# Terraform #2 & #3 (bare `makefast plan` and invalid-HCL `makefast plan`)
# ---------------------------------------------------------------------------

export PATH="$ENGINE_BOTH_DIR:$SYS_BIN_DIR"
s1_run_in_dir S1_NOSTATE_PLAN_TF "$S1_NOSTATE_TF" makefast plan
s1_run_in_dir S1_PLAN_TF "$S1_TF_REPO" makefast plan

s1_check_plan_summary "S1-19" "$S1_PLAN_TF_RC" "$S1_PLAN_TF_OUT" "Terraform" "$S1_TF_REPO"
s1_check_plan_resources "S1-20" "$S1_PLAN_TF_RC" "$S1_PLAN_TF_OUT" "Terraform"
s1_check_plan_kept_noop \
  "S1-21" \
  "$S1_PLAN_TF_RC" \
  "$S1_PLAN_TF_OUT" \
  "$S1_NOSTATE_PLAN_TF_OUT" \
  "terraform"
check_path_absent_with_control \
  "S1-22" \
  "$S1_TF_REPO/.makefast" \
  "$S1_TF_REPO/infra/.terraform" \
  "terraform bare plan creates no .makefast/ state directory"

s1_run_in_dir S1_BAD_PLAN_TF "$S1_BAD_TF" makefast plan
s1_check_invalid_hcl "S1-23" "$S1_BAD_PLAN_TF_RC" "$S1_BAD_PLAN_TF_ALL" "Terraform"

# ---------------------------------------------------------------------------
# OpenTofu #4 & #5 (wrong engine on PATH; no makefast.tfplan left behind)
# ---------------------------------------------------------------------------

export PATH="$TERRAFORM_ONLY_DIR:$SYS_BIN_DIR"
s1_run_in_dir S1_WRONG_PLAN_TOFU "$S1_WRONG_TOFU" makefast plan
export PATH="$ENGINE_BOTH_DIR:$SYS_BIN_DIR"

s1_check_wrong_engine_msg "S1-12" "$S1_WRONG_PLAN_TOFU_RC" "$S1_WRONG_PLAN_TOFU_ALL" "OpenTofu" "tofu"
check_path_absent_with_control \
  "S1-13" \
  "$S1_WRONG_TOFU/infra/.terraform" \
  "$S1_TOFU_REPO/infra/.terraform" \
  "opentofu plan with only terraform on PATH did not initialize infra/.terraform"
check_not_contains_with_control \
  "S1-14" \
  "$S1_WRONG_PLAN_TOFU_ALL" \
  "$S1_PLAN_TF_ALL" \
  "$S1_TF_VER" \
  "opentofu plan with only terraform on PATH never printed terraform version $S1_TF_VER"
s1_check_no_tfplan "S1-15" "$S1_PLAN_TOFU_RC" "$S1_TOFU_REPO" "opentofu"

# ---------------------------------------------------------------------------
# Terraform #4 & #5 (wrong engine on PATH; no makefast.tfplan left behind; S2 handoff)
# ---------------------------------------------------------------------------

export PATH="$TOFU_ONLY_DIR:$SYS_BIN_DIR"
s1_run_in_dir S1_WRONG_PLAN_TF "$S1_WRONG_TF" makefast plan
export PATH="$S1_SAVED_PATH"

s1_check_wrong_engine_msg "S1-24" "$S1_WRONG_PLAN_TF_RC" "$S1_WRONG_PLAN_TF_ALL" "Terraform" "terraform"
check_path_absent_with_control \
  "S1-25" \
  "$S1_WRONG_TF/infra/.terraform" \
  "$S1_TF_REPO/infra/.terraform" \
  "terraform plan with only tofu on PATH did not initialize infra/.terraform"
check_not_contains_with_control \
  "S1-26" \
  "$S1_WRONG_PLAN_TF_ALL" \
  "$S1_PLAN_TOFU_ALL" \
  "$S1_TOFU_VER" \
  "terraform plan with only tofu on PATH never printed opentofu version $S1_TOFU_VER"
s1_check_no_tfplan "S1-27" "$S1_PLAN_TF_RC" "$S1_TF_REPO" "terraform"

# Verify `$WORK/repo` holds the complete Terraform `makefast.toml` from #1 for S2.
s1_check_init_toml "S1-28" "$S1_TF_REPO/makefast.toml" "terraform"

# Remove stage-local scratch copies while leaving `$WORK/repo` intact for S2.
rm -rf \
  "$S1_OVR_REPO" \
  "$S1_BARE_REPO" \
  "$S1_TOFU_REPO" \
  "$S1_NOSTATE_TOFU" \
  "$S1_BAD_TOFU" \
  "$S1_WRONG_TOFU" \
  "$S1_NOSTATE_TF" \
  "$S1_BAD_TF" \
  "$S1_WRONG_TF"
