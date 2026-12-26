#!/usr/bin/env bash
# Stage S1 — Foundation: `forgeway init` and `forgeway plan` with OpenTofu and Terraform.
# Stage S1 foundation checks (see docs/init.md, docs/plan.md, and docs/e2e-platform-status.md).
#
# CHECK: S1-01 baseline — init without --force refuses to overwrite an existing forgeway.toml
# CHECK: S1-02 new — bare --no-prompt init creates no .forgeway/ state directory
# CHECK: S1-03 new — bare --no-prompt init reports scan findings, sets mode="ask" and [iac] opentofu/infra, and writes no unconfirmed sections
# CHECK: S1-04 new — opentofu init reports root module infra/, CI workflow, Dockerfile, and compose.yaml
# CHECK: S1-05 new — opentofu init writes [project], [iac], [approval], and [app] with no unconfirmed sections or cloud
# CHECK: S1-06 new — opentofu init creates no .forgeway/ state directory
# CHECK: S1-07 new — opentofu bare plan exits 0, reads [iac], initializes infra/.terraform, and reports counts
# CHECK: S1-08 new — opentofu bare plan renders + terraform_data.added, ~ terraform_data.updated, and - terraform_data.removed
# CHECK: S1-09 new — opentofu bare plan reads non-default backend state so terraform_data.kept is a no-op
# CHECK: S1-10 new — opentofu bare plan creates no .forgeway/ state directory
# CHECK: S1-11 new — opentofu plan on invalid HCL exits non-zero with the engine error for main.tf
# CHECK: S1-12 new — opentofu plan with only terraform on PATH exits non-zero naming OpenTofu
# CHECK: S1-13 new — opentofu plan with only terraform on PATH does not run terraform or create infra/.terraform
# CHECK: S1-14 new — opentofu plan with only terraform on PATH never prints the terraform version
# CHECK: S1-15 new — opentofu runs leave no forgeway.tfplan in infra/
# CHECK: S1-16 new — terraform init reports root module infra/, CI workflow, Dockerfile, and compose.yaml
# CHECK: S1-17 new — terraform init writes [project], [iac], [approval], and [app] with no unconfirmed sections or cloud
# CHECK: S1-18 new — terraform init creates no .forgeway/ state directory
# CHECK: S1-19 new — terraform bare plan exits 0, reads [iac], initializes infra/.terraform, and reports counts
# CHECK: S1-20 new — terraform bare plan renders + terraform_data.added, ~ terraform_data.updated, and - terraform_data.removed
# CHECK: S1-21 new — terraform bare plan reads non-default backend state so terraform_data.kept is a no-op
# CHECK: S1-22 new — terraform bare plan creates no .forgeway/ state directory
# CHECK: S1-23 new — terraform plan on invalid HCL exits non-zero with the engine error for main.tf
# CHECK: S1-24 new — terraform plan with only tofu on PATH exits non-zero naming Terraform
# CHECK: S1-25 new — terraform plan with only tofu on PATH does not run tofu or create infra/.terraform
# CHECK: S1-26 new — terraform plan with only tofu on PATH never prints the opentofu version
# CHECK: S1-27 new — terraform runs leave no forgeway.tfplan in infra/
# CHECK: S1-28 new — $WORK/repo retains the Terraform forgeway.toml with [iac] and [app] for S2
# CHECK: S1-29 new — --json init writes forgeway.toml, emits pure JSON matching it, and creates no .forgeway/
# CHECK: S1-30 new — dangling-symlink forgeway.toml stops bare plan naming forgeway.toml without initializing .terraform
# CHECK: S1-31 new — module-dir .terraform-version selects Terraform ignoring examples/, and conflicting version files fail
# CHECK: S1-32 new — live plan hides refreshed prior_state output and sensitive root variable secrets in text and --json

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
# 1. `infra` is the sole root module in the repository when `forgeway init` scans it;
# 2. `forgeway plan` must run `init -input=false` (with backend enabled) to initialize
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
    fail_check "$id" "bare --no-prompt init wrote invalid forgeway.toml: $toml_err"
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

# Verify `forgeway.toml` written by `init --no-prompt --compose-file compose.yaml --engine <engine>`
# contains strictly `{[project], [iac], [approval], [[app.services]], [[app.databases]]}` with the
# expected per-section keys and no unconfirmed or legacy sections.
s1_check_init_toml() {
  local id="$1"
  local toml_path="$2"
  local engine_cfg="$3"

  if [ ! -f "$toml_path" ]; then
    fail_check "$id" "forgeway.toml ($engine_cfg) was not created at $toml_path"
    return 0
  fi

  local toml_err=""
  if ! toml_err="$(s1_verify_toml "$toml_path" "full" "$engine_cfg")"; then
    fail_check "$id" "forgeway.toml ($engine_cfg) failed validation: $toml_err"
  else
    pass_check "$id" "forgeway.toml ($engine_cfg) has [project], [iac] ($engine_cfg, infra), [approval] (ask), [[app.services]] (app), and [[app.databases]] (postgres) only"
  fi
}

# Verify bare `forgeway plan` exit code, engine header, count summary, and `.terraform/` creation.
s1_check_plan_summary() {
  local id="$1"
  local rc="$2"
  local out="$3"
  local engine_display="$4"
  local repo="$5"

  if [ "$rc" -ne 0 ]; then
    fail_check "$id" "bare forgeway plan ($engine_display) exited $rc instead of 0"
    return 0
  fi

  if [ ! -d "$repo/infra/.terraform" ]; then
    fail_check "$id" "bare forgeway plan ($engine_display) did not initialize infra/.terraform"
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
    fail_check "$id" "bare forgeway plan ($engine_display) output missed: $missing"
  else
    pass_check "$id" "bare forgeway plan ($engine_display) exited 0, initialized infra/.terraform, and reported expected counts"
  fi
}

# Verify bare `forgeway plan` succeeded and shows the created, updated, and deleted resource addresses.
s1_check_plan_resources() {
  local id="$1"
  local rc="$2"
  local out="$3"
  local engine_display="$4"

  if [ "$rc" -ne 0 ]; then
    fail_check "$id" "bare forgeway plan ($engine_display) exited $rc instead of 0"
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
    fail_check "$id" "bare forgeway plan ($engine_display) missed resource lines: $missing"
  else
    pass_check "$id" "bare forgeway plan ($engine_display) listed + terraform_data.added, ~ terraform_data.updated, and - terraform_data.removed"
  fi
}

# Verify bare `forgeway plan` succeeded and read `infra/state/custom.tfstate` so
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

# Verify `forgeway plan` on invalid HCL exits non-zero and surfaces the engine's `main.tf` error.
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

# Verify `forgeway plan` when only the other engine is on PATH fails naming the chosen engine.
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
# and left no `infra/forgeway.tfplan` behind after `#2`..`#4`.
s1_check_no_tfplan() {
  local id="$1"
  local plan_rc="$2"
  local repo="$3"
  local engine_label="$4"

  if [ "$plan_rc" -ne 0 ]; then
    fail_check "$id" "$engine_label bare plan exited $plan_rc instead of 0 before checking infra/forgeway.tfplan"
    return 0
  fi

  check_path_absent_with_control \
    "$id" \
    "$repo/infra/forgeway.tfplan" \
    "$repo/infra/.terraform" \
    "$engine_label runs initialized infra/.terraform and left no forgeway.tfplan in infra/"
}

# Strictly parse a JSON object `{ ... }` from stdin with POSIX `awk` (rejecting any leading
# prose banner before `{` or trailing text after `}`) and verify expected fields for `init`
# or `plan` mode.
s1_verify_json() {
  local mode="$1"
  local expected_project="$2"

  awk -v mode="$mode" -v expected_project="$expected_project" '
    function cur_path(    d, p) {
      p = ""
      for (d = 1; d <= depth; d++) {
        if (kind[d] == "obj") {
          p = p "." key_stack[d]
        } else {
          p = p "[" arr_idx[d] "]"
        }
      }
      return p
    }
    function after_val() {
      if (depth == 0) {
        top_done = 1
        return "eof"
      }
      if (kind[depth] == "obj") {
        return "obj_comma_or_end"
      }
      return "arr_comma_or_end"
    }
    function is_ws(ch) {
      return (ch == " " || ch == "\t" || ch == "\n" || ch == "\r")
    }
    function is_hex(ch) {
      return (ch ~ /[0-9A-Fa-f]/)
    }
    function parse_str(    ch, esc, k, out) {
      pos++
      out = ""
      while (pos <= len) {
        ch = substr(buf, pos, 1)
        if (ch == "\"") {
          pos++
          parsed_str = out
          return 1
        }
        if (ch == "\\") {
          pos++
          if (pos > len) {
            err = "unterminated escape in JSON string"
            return 0
          }
          esc = substr(buf, pos, 1)
          if (esc == "\"" || esc == "\\" || esc == "/") {
            out = out esc
            pos++
          } else if (esc == "b" || esc == "f" || esc == "n" || esc == "r" || esc == "t") {
            out = out "\\" esc
            pos++
          } else if (esc == "u") {
            if (pos + 4 > len) {
              err = "truncated \\uXXXX escape in JSON string"
              return 0
            }
            for (k = 1; k <= 4; k++) {
              if (!is_hex(substr(buf, pos + k, 1))) {
                err = "invalid hex digit in \\uXXXX escape"
                return 0
              }
            }
            out = out substr(buf, pos - 1, 6)
            pos += 5
          } else {
            err = "invalid JSON string escape: \\" esc
            return 0
          }
          continue
        }
        if (ch == "\n" || ch == "\r" || ch == "\t") {
          err = "unescaped control character in JSON string"
          return 0
        }
        out = out ch
        pos++
      }
      err = "unterminated JSON string"
      return 0
    }
    function parse_num(    start, ch, num_str) {
      start = pos
      if (substr(buf, pos, 1) == "-") pos++
      if (pos > len) {
        err = "bare minus in JSON number"
        return 0
      }
      ch = substr(buf, pos, 1)
      if (ch == "0") {
        pos++
      } else if (ch ~ /[1-9]/) {
        while (pos <= len && substr(buf, pos, 1) ~ /[0-9]/) pos++
      } else {
        err = "invalid integer part in JSON number"
        return 0
      }
      if (pos <= len && substr(buf, pos, 1) == ".") {
        pos++
        if (pos > len || substr(buf, pos, 1) !~ /[0-9]/) {
          err = "invalid fraction in JSON number"
          return 0
        }
        while (pos <= len && substr(buf, pos, 1) ~ /[0-9]/) pos++
      }
      if (pos <= len && (substr(buf, pos, 1) == "e" || substr(buf, pos, 1) == "E")) {
        pos++
        if (pos <= len && (substr(buf, pos, 1) == "+" || substr(buf, pos, 1) == "-")) pos++
        if (pos > len || substr(buf, pos, 1) !~ /[0-9]/) {
          err = "invalid exponent in JSON number"
          return 0
        }
        while (pos <= len && substr(buf, pos, 1) ~ /[0-9]/) pos++
      }
      num_str = substr(buf, start, pos - start)
      parsed_num = num_str
      return 1
    }
    function expect_field(p, want) {
      if (!(p in jval)) {
        err = err (err == "" ? "" : "; ") "missing JSON path " p " (wanted " want ")"
      } else if (jval[p] != want) {
        err = err (err == "" ? "" : "; ") "JSON " p " expected " want " got " jval[p]
      }
    }
    NR == 1 {
      buf = $0
      next
    }
    {
      buf = buf "\n" $0
    }
    END {
      err = ""
      sub(/[\r\n]+$/, "", buf)
      len = length(buf)
      if (len == 0) {
        print "empty stdout"
        exit 1
      }
      if (substr(buf, 1, 1) != "{") {
        print "stdout did not begin with { (prose banner or non-object prefix)"
        exit 1
      }
      if (substr(buf, len, 1) != "}") {
        print "stdout did not end with }"
        exit 1
      }

      pos = 1
      depth = 0
      top_done = 0
      state = "val"
      while (pos <= len) {
        c = substr(buf, pos, 1)
        if (is_ws(c)) {
          pos++
          continue
        }
        if (state == "eof") {
          print "trailing non-whitespace after root JSON object at byte " pos
          exit 1
        }
        if (state == "obj_key_or_end") {
          if (c == "}") {
            depth--
            pos++
            state = after_val()
            continue
          }
          state = "obj_key"
        }
        if (state == "obj_key") {
          if (c != "\"") {
            print "expected object key string at byte " pos
            exit 1
          }
          if (!parse_str()) {
            print err
            exit 1
          }
          key_stack[depth] = parsed_str
          state = "colon"
          continue
        }
        if (state == "colon") {
          if (c != ":") {
            print "expected : after object key at byte " pos
            exit 1
          }
          pos++
          state = "val"
          continue
        }
        if (state == "arr_val_or_end") {
          if (c == "]") {
            depth--
            pos++
            state = after_val()
            continue
          }
          arr_idx[depth] = 0
          state = "val"
        }
        if (state == "val") {
          if (c == "{") {
            depth++
            kind[depth] = "obj"
            key_stack[depth] = ""
            pos++
            state = "obj_key_or_end"
            continue
          }
          if (c == "[") {
            depth++
            kind[depth] = "arr"
            arr_idx[depth] = 0
            pos++
            state = "arr_val_or_end"
            continue
          }
          if (c == "\"") {
            if (!parse_str()) {
              print err
              exit 1
            }
            p = cur_path()
            jval[p] = parsed_str
            jtype[p] = "str"
            state = after_val()
            continue
          }
          if (c == "-" || c ~ /[0-9]/) {
            if (!parse_num()) {
              print err
              exit 1
            }
            p = cur_path()
            jval[p] = parsed_num
            jtype[p] = "num"
            state = after_val()
            continue
          }
          if (substr(buf, pos, 4) == "true") {
            p = cur_path()
            jval[p] = "true"
            jtype[p] = "bool"
            pos += 4
            state = after_val()
            continue
          }
          if (substr(buf, pos, 5) == "false") {
            p = cur_path()
            jval[p] = "false"
            jtype[p] = "bool"
            pos += 5
            state = after_val()
            continue
          }
          if (substr(buf, pos, 4) == "null") {
            p = cur_path()
            jval[p] = "null"
            jtype[p] = "null"
            pos += 4
            state = after_val()
            continue
          }
          print "unexpected token in JSON value at byte " pos ": " substr(buf, pos, 12)
          exit 1
        }
        if (state == "obj_comma_or_end") {
          if (c == ",") {
            pos++
            state = "obj_key"
            continue
          }
          if (c == "}") {
            depth--
            pos++
            state = after_val()
            continue
          }
          print "expected , or } in object at byte " pos
          exit 1
        }
        if (state == "arr_comma_or_end") {
          if (c == ",") {
            arr_idx[depth]++
            pos++
            state = "val"
            continue
          }
          if (c == "]") {
            depth--
            pos++
            state = after_val()
            continue
          }
          print "expected , or ] in array at byte " pos
          exit 1
        }
      }

      if (depth != 0 || state != "eof" || top_done != 1) {
        print "incomplete JSON document (depth=" depth ", state=" state ")"
        exit 1
      }

      if (mode == "init") {
        expect_field(".project", expected_project)
        expect_field(".iac.engine", "opentofu")
        expect_field(".iac.dir", "infra")
        expect_field(".mode", "ask")
        expect_field(".app.services[0].name", "app")
        expect_field(".app.services[0].dockerfile", "Dockerfile")
        expect_field(".app.services[0].compose_file", "compose.yaml")
        expect_field(".app.databases[0].name", "postgres")
        expect_field(".app.databases[0].engine", "postgres")
        expect_field(".app.databases[0].image", "postgres:16-alpine")
      } else if (mode == "plan") {
        expect_field(".dir", "infra")
        if (!(".engine" in jval) || jval[".engine"] !~ /^OpenTofu /) {
          err = err (err == "" ? "" : "; ") "JSON .engine expected OpenTofu prefix, got " jval[".engine"]
        }
        if (!(".plan.counts.create" in jval) || jtype[".plan.counts.create"] != "num" || (jval[".plan.counts.create"] + 0) < 1) {
          err = err (err == "" ? "" : "; ") "JSON .plan.counts.create expected positive integer"
        }
      }

      if (err != "") {
        print err
        exit 1
      }
    }
  '
}

# Verify `forgeway --json init --compose-file compose.yaml --engine opentofu` (`S1-29`).
s1_check_json_init() {
  local id="$1"
  local rc="$2"
  local out="$3"
  local repo="$4"
  local toml_path="$repo/forgeway.toml"

  if [ "$rc" -ne 0 ]; then
    fail_check "$id" "--json init exited $rc instead of 0"
    return 0
  fi

  local json_err=""
  if ! json_err="$(printf '%s' "$out" | s1_verify_json "init" "repo-json-init")"; then
    fail_check "$id" "--json init stdout failed JSON check: $json_err"
    return 0
  fi

  if [ ! -f "$toml_path" ]; then
    fail_check "$id" "--json init did not create $toml_path"
    return 0
  fi

  local toml_err=""
  if ! toml_err="$(s1_verify_toml "$toml_path" "full" "opentofu")"; then
    fail_check "$id" "--json init wrote invalid forgeway.toml: $toml_err"
    return 0
  fi

  check_path_absent_with_control \
    "$id" \
    "$repo/.forgeway" \
    "$toml_path" \
    "--json init emitted valid JSON with no banner, wrote matching forgeway.toml, and created no .forgeway/"
}

# Verify dangling-symlink `forgeway.toml` stops bare `forgeway plan` before any engine runs (`S1-30`).
s1_check_dangling_toml() {
  local id="$1"
  local rc="$2"
  local all_out="$3"
  local dangling_repo="$4"
  local control_terraform_dir="$5"

  if [ "$rc" -eq 0 ]; then
    fail_check "$id" "bare forgeway plan with dangling-symlink forgeway.toml unexpectedly exited 0"
    return 0
  fi

  case "$all_out" in
    *"forgeway.toml"*) ;;
    *)
      fail_check "$id" "bare forgeway plan with dangling-symlink forgeway.toml exited $rc without naming forgeway.toml: $all_out"
      return 0
      ;;
  esac

  check_path_absent_with_control \
    "$id" \
    "$dangling_repo/infra/.terraform" \
    "$control_terraform_dir" \
    "dangling-symlink forgeway.toml stopped bare plan naming forgeway.toml without initializing infra/.terraform"
}

# Verify module-directory engine selection from `infra/.terraform-version` (ignoring `examples/demo/`)
# and conflict refusal when `infra/.opentofu-version` is also present (`S1-31`).
s1_check_module_engine_evidence() {
  local id="$1"
  local rc_a="$2"
  local out_a="$3"
  local all_a="$4"
  local a_init_ok="$5"
  local rc_b="$6"
  local all_b="$7"
  local repo="$8"
  local control_terraform_dir="$9"

  if [ "$rc_a" -ne 0 ]; then
    fail_check "$id" "module-dir .terraform-version plan exited $rc_a instead of 0: $all_a"
    return 0
  fi

  if [ "$a_init_ok" -ne 1 ]; then
    fail_check "$id" "module-dir .terraform-version plan did not initialize infra/.terraform"
    return 0
  fi

  local missing_a=""
  local needle
  for needle in \
    "Terraform " \
    "plan for infra" \
    "Plan: 1 to create, 1 to update, 0 to replace, 1 to delete."
  do
    case "$out_a" in
      *"$needle"*) ;;
      *) missing_a="${missing_a:+$missing_a, }$needle" ;;
    esac
  done
  if [ -n "$missing_a" ]; then
    fail_check "$id" "module-dir .terraform-version plan output missed: $missing_a"
    return 0
  fi

  case "$all_a" in
    *".terraform-version"*) ;;
    *)
      fail_check "$id" "module-dir .terraform-version plan did not cite .terraform-version: $all_a"
      return 0
      ;;
  esac

  if [ "$rc_b" -eq 0 ]; then
    fail_check "$id" "conflicting .terraform-version and .opentofu-version unexpectedly exited 0"
    return 0
  fi

  local missing_b=""
  for needle in ".terraform-version" ".opentofu-version"; do
    case "$all_b" in
      *"$needle"*) ;;
      *) missing_b="${missing_b:+$missing_b, }$needle" ;;
    esac
  done
  if [ -n "$missing_b" ]; then
    fail_check "$id" "conflicting module-dir version files missed $missing_b: $all_b"
    return 0
  fi

  check_path_absent_with_control \
    "$id" \
    "$repo/infra/.terraform" \
    "$control_terraform_dir" \
    "module-dir .terraform-version selected Terraform ignoring examples/demo/, and conflicting .opentofu-version stopped plan before running an engine"
}

# Verify live OpenTofu text and `--json` plans hide refreshed `prior_state` output + `remote_state`
# defaults + sensitive root variable values in unmarked attributes and `for_each` keys (`S1-32`).
s1_check_secret_hiding() {
  local id="$1"
  local text_rc="$2"
  local text_out="$3"
  local text_all="$4"
  local json_rc="$5"
  local json_out="$6"
  local json_all="$7"
  local pub_tok="$8"
  local state_tok="$9"
  local refresh_tok="${10}"
  local var_tok="${11}"
  local pos_ctrl="${12}"

  if [ "$text_rc" -ne 0 ]; then
    fail_check "$id" "live secret-hiding text plan exited $text_rc instead of 0"
    return 0
  fi

  if [ "$json_rc" -ne 0 ]; then
    fail_check "$id" "live secret-hiding --json plan exited $json_rc instead of 0"
    return 0
  fi

  local json_err=""
  if ! json_err="$(printf '%s' "$json_out" | s1_verify_json "plan" "")"; then
    fail_check "$id" "live secret-hiding --json plan stdout failed JSON check: $json_err"
    return 0
  fi

  case "$text_out" in
    *"(sensitive)"*) ;;
    *)
      fail_check "$id" "live text plan did not render (sensitive)"
      return 0
      ;;
  esac
  case "$text_out" in
    *"$pub_tok"*) ;;
    *)
      fail_check "$id" "live text plan did not render $pub_tok"
      return 0
      ;;
  esac

  case "$json_out" in
    *"(sensitive)"*) ;;
    *)
      fail_check "$id" "live --json plan did not render (sensitive)"
      return 0
      ;;
  esac
  case "$json_out" in
    *"$pub_tok"*) ;;
    *)
      fail_check "$id" "live --json plan did not render $pub_tok"
      return 0
      ;;
  esac

  local combined_out="${text_all}"$'\n'"${json_all}"
  local tok
  for tok in "$refresh_tok" "$var_tok"; do
    case "$combined_out" in
      *"$tok"*)
        fail_check "$id" "live plan output unexpectedly contained a test-only sensitive token"
        return 0
        ;;
    esac
    case "$pos_ctrl" in
      *"$tok"*) ;;
      *)
        fail_check "$id" "positive control files did not contain expected test-only token"
        return 0
        ;;
    esac
  done

  check_not_contains_with_control \
    "$id" \
    "$combined_out" \
    "$pos_ctrl" \
    "$state_tok" \
    "live text and --json plan hid refreshed prior_state output and sensitive root variable values while keeping $pub_tok"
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
cat > "$S1_OVR_REPO/forgeway.toml" <<'EOF'
[project]
name = "keep-existing-sentinel"
EOF

export PATH="$ENGINE_BOTH_DIR:$SYS_BIN_DIR"
s1_run_in_dir S1_OVR "$S1_OVR_REPO" forgeway init --no-prompt
S1_OVR_AFTER="$(cat "$S1_OVR_REPO/forgeway.toml" 2>/dev/null || true)"
if [ "$S1_OVR_RC" -ne 0 ] \
  && [[ "$S1_OVR_ALL" == *"already exists"* ]] \
  && [[ "$S1_OVR_ALL" == *"--force"* ]] \
  && [[ "$S1_OVR_AFTER" == *"keep-existing-sentinel"* ]]
then
  pass_check "S1-01" "init without --force refused to overwrite existing forgeway.toml and preserved its contents"
else
  fail_check "S1-01" "init without --force did not refuse cleanly (rc=$S1_OVR_RC, out=$S1_OVR_ALL)"
fi

S1_BARE_REPO="$WORK/repo-bare-init"
cp -R "$S1_TOFU_REPO" "$S1_BARE_REPO"
s1_run_in_dir S1_BARE "$S1_BARE_REPO" forgeway init --no-prompt

check_path_absent_with_control \
  "S1-02" \
  "$S1_BARE_REPO/.forgeway" \
  "$S1_BARE_REPO/forgeway.toml" \
  "bare --no-prompt init creates forgeway.toml without creating .forgeway/"

s1_check_bare_init "S1-03" "$S1_BARE_RC" "$S1_BARE_OUT" "$S1_BARE_REPO/forgeway.toml"

# ---------------------------------------------------------------------------
# OpenTofu #1 (`forgeway init --no-prompt --compose-file compose.yaml --engine opentofu`)
# ---------------------------------------------------------------------------

export PATH="$ENGINE_BOTH_DIR:$SYS_BIN_DIR"
s1_run_in_dir S1_INIT_TOFU "$S1_TOFU_REPO" \
  forgeway init --no-prompt --compose-file compose.yaml --engine opentofu

s1_check_init_report "S1-04" "$S1_INIT_TOFU_RC" "$S1_INIT_TOFU_OUT" "opentofu"
s1_check_init_toml "S1-05" "$S1_TOFU_REPO/forgeway.toml" "opentofu"
check_path_absent_with_control \
  "S1-06" \
  "$S1_TOFU_REPO/.forgeway" \
  "$S1_TOFU_REPO/forgeway.toml" \
  "opentofu init creates forgeway.toml without creating .forgeway/"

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
# OpenTofu #2 & #3 (bare `forgeway plan` and invalid-HCL `forgeway plan`)
# ---------------------------------------------------------------------------

export PATH="$ENGINE_BOTH_DIR:$SYS_BIN_DIR"
s1_run_in_dir S1_NOSTATE_PLAN_TOFU "$S1_NOSTATE_TOFU" forgeway plan
s1_run_in_dir S1_PLAN_TOFU "$S1_TOFU_REPO" forgeway plan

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
  "$S1_TOFU_REPO/.forgeway" \
  "$S1_TOFU_REPO/infra/.terraform" \
  "opentofu bare plan creates no .forgeway/ state directory"

s1_run_in_dir S1_BAD_PLAN_TOFU "$S1_BAD_TOFU" forgeway plan
s1_check_invalid_hcl "S1-11" "$S1_BAD_PLAN_TOFU_RC" "$S1_BAD_PLAN_TOFU_ALL" "OpenTofu"

# ---------------------------------------------------------------------------
# Terraform #1 (`forgeway init --no-prompt --compose-file compose.yaml --engine terraform`)
# ---------------------------------------------------------------------------

export PATH="$ENGINE_BOTH_DIR:$SYS_BIN_DIR"
s1_run_in_dir S1_INIT_TF "$S1_TF_REPO" \
  forgeway init --no-prompt --compose-file compose.yaml --engine terraform

s1_check_init_report "S1-16" "$S1_INIT_TF_RC" "$S1_INIT_TF_OUT" "terraform"
s1_check_init_toml "S1-17" "$S1_TF_REPO/forgeway.toml" "terraform"
check_path_absent_with_control \
  "S1-18" \
  "$S1_TF_REPO/.forgeway" \
  "$S1_TF_REPO/forgeway.toml" \
  "terraform init creates forgeway.toml without creating .forgeway/"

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
# Terraform #2 & #3 (bare `forgeway plan` and invalid-HCL `forgeway plan`)
# ---------------------------------------------------------------------------

export PATH="$ENGINE_BOTH_DIR:$SYS_BIN_DIR"
s1_run_in_dir S1_NOSTATE_PLAN_TF "$S1_NOSTATE_TF" forgeway plan
s1_run_in_dir S1_PLAN_TF "$S1_TF_REPO" forgeway plan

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
  "$S1_TF_REPO/.forgeway" \
  "$S1_TF_REPO/infra/.terraform" \
  "terraform bare plan creates no .forgeway/ state directory"

s1_run_in_dir S1_BAD_PLAN_TF "$S1_BAD_TF" forgeway plan
s1_check_invalid_hcl "S1-23" "$S1_BAD_PLAN_TF_RC" "$S1_BAD_PLAN_TF_ALL" "Terraform"

# ---------------------------------------------------------------------------
# OpenTofu #4 & #5 (wrong engine on PATH; no forgeway.tfplan left behind)
# ---------------------------------------------------------------------------

export PATH="$TERRAFORM_ONLY_DIR:$SYS_BIN_DIR"
s1_run_in_dir S1_WRONG_PLAN_TOFU "$S1_WRONG_TOFU" forgeway plan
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
# Terraform #4 & #5 (wrong engine on PATH; no forgeway.tfplan left behind; S2 handoff)
# ---------------------------------------------------------------------------

export PATH="$TOFU_ONLY_DIR:$SYS_BIN_DIR"
s1_run_in_dir S1_WRONG_PLAN_TF "$S1_WRONG_TF" forgeway plan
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

# Verify `$WORK/repo` holds the complete Terraform `forgeway.toml` from #1 for S2.
s1_check_init_toml "S1-28" "$S1_TF_REPO/forgeway.toml" "terraform"

# ---------------------------------------------------------------------------
# H2 ratcheted binary & cross-command checks (S1-29 to S1-32)
# ---------------------------------------------------------------------------

# S1-29: `forgeway --json init --compose-file compose.yaml --engine opentofu`
S1_JSON_INIT_REPO="$WORK/repo-json-init"
cp -R "$S1_TOFU_REPO" "$S1_JSON_INIT_REPO"
rm -rf \
  "$S1_JSON_INIT_REPO/forgeway.toml" \
  "$S1_JSON_INIT_REPO/.forgeway" \
  "$S1_JSON_INIT_REPO/infra/.terraform" \
  "$S1_JSON_INIT_REPO/infra/.terraform.lock.hcl"

export PATH="$ENGINE_BOTH_DIR:$SYS_BIN_DIR"
s1_run_in_dir S1_JSON_INIT "$S1_JSON_INIT_REPO" \
  forgeway --json init --compose-file compose.yaml --engine opentofu
s1_check_json_init "S1-29" "$S1_JSON_INIT_RC" "$S1_JSON_INIT_OUT" "$S1_JSON_INIT_REPO"

# S1-30: Dangling-symlink `forgeway.toml` stops bare `forgeway plan` naming `forgeway.toml`
S1_DANGLING="$WORK/repo-dangling-toml"
cp -R "$S1_TOFU_REPO" "$S1_DANGLING"
rm -rf \
  "$S1_DANGLING/forgeway.toml" \
  "$S1_DANGLING/.forgeway" \
  "$S1_DANGLING/infra/.terraform" \
  "$S1_DANGLING/infra/.terraform.lock.hcl"
ln -sf missing.toml "$S1_DANGLING/forgeway.toml"

export PATH="$ENGINE_BOTH_DIR:$SYS_BIN_DIR"
s1_run_in_dir S1_DANGLING_PLAN "$S1_DANGLING" forgeway plan
s1_check_dangling_toml \
  "S1-30" \
  "$S1_DANGLING_PLAN_RC" \
  "$S1_DANGLING_PLAN_ALL" \
  "$S1_DANGLING" \
  "$S1_TOFU_REPO/infra/.terraform"

# S1-31: Module-directory engine selection & conflict refusal (`docs/plan.md` Step 3)
S1_MOD_EVID="$WORK/repo-mod-evidence"
cp -R "$S1_TF_REPO" "$S1_MOD_EVID"
rm -rf \
  "$S1_MOD_EVID/forgeway.toml" \
  "$S1_MOD_EVID/.forgeway" \
  "$S1_MOD_EVID/infra/.terraform" \
  "$S1_MOD_EVID/infra/.terraform.lock.hcl"
cat > "$S1_MOD_EVID/forgeway.toml" <<'EOF'
[project]
name = "mod-evidence"

[iac]
dir = "infra"

[approval]
mode = "ask"
EOF
printf '1.17.2\n' > "$S1_MOD_EVID/infra/.terraform-version"
mkdir -p "$S1_MOD_EVID/examples/demo" "$S1_MOD_EVID/infra/examples/demo"
printf '1.13.11\n' > "$S1_MOD_EVID/examples/demo/.opentofu-version"
printf 'resource "terraform_data" "decoy" {}\n' > "$S1_MOD_EVID/examples/demo/main.tofu"
printf '1.13.11\n' > "$S1_MOD_EVID/infra/examples/demo/.opentofu-version"
printf 'resource "terraform_data" "decoy_inner" {}\n' > "$S1_MOD_EVID/infra/examples/demo/main.tofu"

export PATH="$TERRAFORM_ONLY_DIR:$SYS_BIN_DIR"
s1_run_in_dir S1_MOD_A "$S1_MOD_EVID" forgeway plan
S1_MOD_A_INIT_OK=0
if [ -d "$S1_MOD_EVID/infra/.terraform" ]; then
  S1_MOD_A_INIT_OK=1
fi

rm -rf "$S1_MOD_EVID/infra/.terraform" "$S1_MOD_EVID/infra/.terraform.lock.hcl"
printf '1.13.11\n' > "$S1_MOD_EVID/infra/.opentofu-version"
export PATH="$ENGINE_BOTH_DIR:$SYS_BIN_DIR"
s1_run_in_dir S1_MOD_B "$S1_MOD_EVID" forgeway plan

s1_check_module_engine_evidence \
  "S1-31" \
  "$S1_MOD_A_RC" \
  "$S1_MOD_A_OUT" \
  "$S1_MOD_A_ALL" \
  "$S1_MOD_A_INIT_OK" \
  "$S1_MOD_B_RC" \
  "$S1_MOD_B_ALL" \
  "$S1_MOD_EVID" \
  "$S1_TF_REPO/infra/.terraform"

# S1-32: End-to-end live engine secret hiding across refreshed `prior_state` + sensitive root var
S1_SEC_REPO="$WORK/repo-secret-plan"
cp -R "$S1_TOFU_REPO" "$S1_SEC_REPO"
rm -rf \
  "$S1_SEC_REPO/forgeway.toml" \
  "$S1_SEC_REPO/.forgeway" \
  "$S1_SEC_REPO/infra/.terraform" \
  "$S1_SEC_REPO/infra/.terraform.lock.hcl" \
  "$S1_SEC_REPO/infra/state"
mkdir -p "$S1_SEC_REPO/infra/state"

S1_SEC_STATE_TOK="TESTONLY-REDACT-9911"
S1_SEC_REFRESH_TOK="TESTONLY-REDACT-6644"
S1_SEC_VAR_TOK="TESTONLY-REDACT-8822"
S1_SEC_PUB_TOK="PUBLIC-CONTROL-7733"

cat > "$S1_SEC_REPO/infra/main.tf" <<EOF
terraform {
  backend "local" {
    path = "state/custom.tfstate"
  }
}

resource "terraform_data" "keep" {
  input = "keep-v1"
}

output "db_secret" {
  value     = "$S1_SEC_STATE_TOK"
  sensitive = true
}
EOF

export PATH="$ENGINE_BOTH_DIR:$SYS_BIN_DIR"
run_cmd S1_SEC_INIT env CHECKPOINT_DISABLE=1 TF_IN_AUTOMATION=1 \
  "$TOFU_BIN" -chdir="$S1_SEC_REPO/infra" init -input=false -no-color
if [ "$S1_SEC_INIT_RC" -ne 0 ]; then
  printf 's1.sh: secret-plan state prep init failed:\n%s\n' "$S1_SEC_INIT_ALL" >&2
  exit 1
fi
run_cmd S1_SEC_APPLY env CHECKPOINT_DISABLE=1 TF_IN_AUTOMATION=1 \
  "$TOFU_BIN" -chdir="$S1_SEC_REPO/infra" apply -input=false -auto-approve -no-color
if [ "$S1_SEC_APPLY_RC" -ne 0 ]; then
  printf 's1.sh: secret-plan state prep apply failed:\n%s\n' "$S1_SEC_APPLY_ALL" >&2
  exit 1
fi

cat > "$S1_SEC_REPO/infra/main.tf" <<EOF
terraform {
  backend "local" {
    path = "state/custom.tfstate"
  }
}

variable "api_secret" {
  type      = string
  default   = "$S1_SEC_VAR_TOK"
  sensitive = true
}

data "terraform_remote_state" "prev" {
  backend = "local"
  config = {
    path = "state/custom.tfstate"
  }
  defaults = {
    refreshed_secret = sensitive("$S1_SEC_REFRESH_TOK")
  }
}

resource "terraform_data" "keep" {
  input = "keep-v1"
}

resource "terraform_data" "sink" {
  input = {
    public         = "$S1_SEC_PUB_TOK"
    from_prev      = nonsensitive(data.terraform_remote_state.prev.outputs.db_secret)
    from_refreshed = nonsensitive(data.terraform_remote_state.prev.outputs.refreshed_secret)
    from_var       = nonsensitive(var.api_secret)
  }
}

resource "terraform_data" "keyed" {
  for_each = toset([
    nonsensitive(data.terraform_remote_state.prev.outputs.db_secret),
    nonsensitive(data.terraform_remote_state.prev.outputs.refreshed_secret),
    nonsensitive(var.api_secret),
  ])
  input = "$S1_SEC_PUB_TOK"
}
EOF

rm -rf "$S1_SEC_REPO/infra/.terraform" "$S1_SEC_REPO/infra/.terraform.lock.hcl"
cat > "$S1_SEC_REPO/forgeway.toml" <<'EOF'
[project]
name = "secret-plan"

[iac]
engine = "opentofu"
dir = "infra"

[approval]
mode = "ask"
EOF

s1_run_in_dir S1_SEC_TEXT "$S1_SEC_REPO" forgeway plan
s1_run_in_dir S1_SEC_JSON "$S1_SEC_REPO" forgeway --json plan
export PATH="$S1_SAVED_PATH"

S1_SEC_POS_CTRL="$(cat "$S1_SEC_REPO/infra/state/custom.tfstate" "$S1_SEC_REPO/infra/main.tf")"
s1_check_secret_hiding \
  "S1-32" \
  "$S1_SEC_TEXT_RC" \
  "$S1_SEC_TEXT_OUT" \
  "$S1_SEC_TEXT_ALL" \
  "$S1_SEC_JSON_RC" \
  "$S1_SEC_JSON_OUT" \
  "$S1_SEC_JSON_ALL" \
  "$S1_SEC_PUB_TOK" \
  "$S1_SEC_STATE_TOK" \
  "$S1_SEC_REFRESH_TOK" \
  "$S1_SEC_VAR_TOK" \
  "$S1_SEC_POS_CTRL"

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
  "$S1_WRONG_TF" \
  "$S1_JSON_INIT_REPO" \
  "$S1_DANGLING" \
  "$S1_MOD_EVID" \
  "$S1_SEC_REPO"
