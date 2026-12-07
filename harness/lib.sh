#!/usr/bin/env bash
# Shared assertion, execution, leftovers, and record-scrubbing helpers for
# cumulative slice harness stages (sourced by harness/run.sh and stages/s<K>.sh).
#
# Compatible with Bash 3.2+ (macOS) and Bash 5+ (Linux) and safe under
# `set -euo pipefail`: check helpers never exit or return non-zero on a failed
# check, so a single run records every check's outcome in $HARNESS_RESULTS_FILE.

_harness_sanitize_field() {
  local s="${1:-}"
  s="${s//$'\r'/ }"
  s="${s//$'\n'/ }"
  s="${s//$'\t'/ }"
  printf '%s' "$s"
}

_harness_resolve_dir() {
  local p="${1:-}"
  if [ -z "$p" ]; then
    return 0
  fi
  (cd -P "$p" 2>/dev/null && pwd -P) || printf '%s\n' "${p%/}"
}

_harness_record() {
  local id="${1:-}"
  local outcome="${2:-}"
  local msg="${3:-}"
  if [ -z "${HARNESS_RESULTS_FILE:-}" ]; then
    printf 'harness/lib.sh: HARNESS_RESULTS_FILE is not set (cannot record %s)\n' "$id" >&2
    return 1
  fi
  if [ -z "$id" ]; then
    printf 'harness/lib.sh: check ID must not be empty\n' >&2
    return 1
  fi
  local clean_id clean_msg
  clean_id="$(_harness_sanitize_field "$id")"
  clean_msg="$(_harness_sanitize_field "$msg")"
  printf '%s\t%s\t%s\n' "$clean_id" "$outcome" "$clean_msg" >> "$HARNESS_RESULTS_FILE"
  return 0
}

pass_check() {
  local id="${1:-}"
  local msg="${2:-}"
  _harness_record "$id" "PASS" "$msg"
}

fail_check() {
  local id="${1:-}"
  local msg="${2:-}"
  _harness_record "$id" "FAIL" "$msg"
}

check_eq() {
  local id="${1:-}"
  local actual="${2:-}"
  local expected="${3:-}"
  local msg="${4:-}"
  if [ "$actual" = "$expected" ]; then
    pass_check "$id" "$msg"
  else
    fail_check "$id" "$msg (expected '$expected', got '$actual')"
  fi
}

check_ne() {
  local id="${1:-}"
  local actual="${2:-}"
  local unexpected="${3:-}"
  local msg="${4:-}"
  if [ "$actual" != "$unexpected" ]; then
    pass_check "$id" "$msg"
  else
    fail_check "$id" "$msg (got unexpected '$unexpected')"
  fi
}

check_contains() {
  local id="${1:-}"
  local haystack="${2:-}"
  local needle="${3:-}"
  local msg="${4:-}"
  if [ -z "$needle" ]; then
    fail_check "$id" "$msg (needle must not be empty)"
    return 0
  fi
  if [[ "$haystack" == *"$needle"* ]]; then
    pass_check "$id" "$msg"
  else
    fail_check "$id" "$msg (did not find '$needle')"
  fi
}

check_file_exists() {
  local id="${1:-}"
  local path="${2:-}"
  local msg="${3:-}"
  if [ -n "$path" ] && [ -e "$path" ]; then
    pass_check "$id" "$msg"
  else
    fail_check "$id" "$msg (missing file '$path')"
  fi
}

check_not_contains_with_control() {
  local id="${1:-}"
  local neg_haystack="${2:-}"
  local pos_haystack="${3:-}"
  local needle="${4:-}"
  local msg="${5:-}"
  if [ -z "$needle" ]; then
    fail_check "$id" "$msg (needle must not be empty)"
    return 0
  fi
  if [[ "$neg_haystack" == *"$needle"* ]]; then
    fail_check "$id" "$msg (negative output unexpectedly contained '$needle')"
  elif [[ "$pos_haystack" != *"$needle"* ]]; then
    fail_check "$id" "$msg (positive control output did not contain '$needle')"
  else
    pass_check "$id" "$msg"
  fi
}

check_path_absent_with_control() {
  local id="${1:-}"
  local absent_path="${2:-}"
  local present_control_path="${3:-}"
  local msg="${4:-}"
  if [ -z "$absent_path" ] || [ -z "$present_control_path" ]; then
    fail_check "$id" "$msg (absent and positive control paths must be non-empty)"
    return 0
  fi
  if [ -e "$absent_path" ] || [ -L "$absent_path" ]; then
    fail_check "$id" "$msg (path '$absent_path' unexpectedly exists)"
  elif [ ! -e "$present_control_path" ]; then
    fail_check "$id" "$msg (positive control path '$present_control_path' does not exist)"
  else
    pass_check "$id" "$msg"
  fi
}

run_cmd() {
  local _rc_prefix="${1:-}"
  if [[ ! "$_rc_prefix" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]]; then
    printf 'harness/lib.sh: run_cmd invalid prefix: %s\n' "$_rc_prefix" >&2
    return 1
  fi
  shift
  if [ "$#" -eq 0 ]; then
    printf 'harness/lib.sh: run_cmd requires a command\n' >&2
    return 1
  fi

  local _rc_tmp_base="${TMPDIR:-/tmp}"
  local _rc_out_file _rc_err_file
  _rc_out_file="$(mktemp "${_rc_tmp_base%/}/harness-cmd-out.XXXXXX")"
  _rc_err_file="$(mktemp "${_rc_tmp_base%/}/harness-cmd-err.XXXXXX")"

  local _rc_code=0
  "$@" >"$_rc_out_file" 2>"$_rc_err_file" || _rc_code=$?

  local _rc_out_val="" _rc_err_val="" _rc_all_val=""
  _rc_out_val="$(cat "$_rc_out_file")"
  _rc_err_val="$(cat "$_rc_err_file")"
  rm -f "$_rc_out_file" "$_rc_err_file"

  if [ -n "$_rc_out_val" ] && [ -n "$_rc_err_val" ]; then
    _rc_all_val="${_rc_out_val}"$'\n'"${_rc_err_val}"
  elif [ -n "$_rc_out_val" ]; then
    _rc_all_val="$_rc_out_val"
  else
    _rc_all_val="$_rc_err_val"
  fi

  printf -v "${_rc_prefix}_OUT" '%s' "$_rc_out_val"
  printf -v "${_rc_prefix}_ERR" '%s' "$_rc_err_val"
  printf -v "${_rc_prefix}_ALL" '%s' "$_rc_all_val"
  printf -v "${_rc_prefix}_RC" '%s' "$_rc_code"
  return 0
}

# Run real `fmt -check`, `init -backend=false`, and `validate -json` against a generated
# OpenTofu or Terraform root module directory. Sets <prefix>_RC (0 on pass, 1 on fail)
# and <prefix>_DETAIL (diagnostic summary) without aborting under `set -euo pipefail`.
validate_iac_module() {
  local engine="${1:-}"
  local bin="${2:-}"
  local module_dir="${3:-}"
  local plugin_cache="${4:-}"
  local prefix="${5:-}"

  if [[ ! "$prefix" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]]; then
    printf 'harness/lib.sh: validate_iac_module invalid prefix: %s\n' "$prefix" >&2
    return 1
  fi
  if [ -z "$bin" ] || [ ! -x "$bin" ]; then
    printf -v "${prefix}_RC" '%s' "1"
    printf -v "${prefix}_DETAIL" '%s' "${engine} binary missing or not executable: ${bin}"
    return 0
  fi
  if [ -z "$module_dir" ] || [ ! -d "$module_dir" ]; then
    printf -v "${prefix}_RC" '%s' "1"
    printf -v "${prefix}_DETAIL" '%s' "module directory missing: ${module_dir}"
    return 0
  fi

  mkdir -p "$plugin_cache"

  local env_args=(
    CHECKPOINT_DISABLE=1
    TF_IN_AUTOMATION=1
    TF_PLUGIN_CACHE_DIR="$plugin_cache"
  )
  if [ "$engine" = "opentofu" ]; then
    env_args+=(TF_VAR_state_encryption_passphrase="harness-passphrase-at-least-16-chars")
  fi

  local _vim_out="" _vim_err="" _vim_rc=0
  local _tmp_base="${TMPDIR:-/tmp}"
  local _out_f _err_f
  _out_f="$(mktemp "${_tmp_base%/}/harness-iac-out.XXXXXX")"
  _err_f="$(mktemp "${_tmp_base%/}/harness-iac-err.XXXXXX")"

  # 1. Canonical HCL formatting check
  (cd "$module_dir" && env "${env_args[@]}" "$bin" fmt -check -diff) >"$_out_f" 2>"$_err_f" || _vim_rc=$?
  if [ "$_vim_rc" -ne 0 ]; then
    _vim_out="$(cat "$_out_f" "$_err_f")"
    rm -f "$_out_f" "$_err_f"
    printf -v "${prefix}_RC" '%s' "1"
    printf -v "${prefix}_DETAIL" '%s' "${engine} fmt -check failed (rc=${_vim_rc}): ${_vim_out:0:220}"
    return 0
  fi

  # 2. Provider initialization without remote backend
  _vim_rc=0
  (cd "$module_dir" && env "${env_args[@]}" "$bin" init -backend=false -input=false -no-color) >"$_out_f" 2>"$_err_f" || _vim_rc=$?
  if [ "$_vim_rc" -ne 0 ]; then
    _vim_err="$(cat "$_err_f" "$_out_f")"
    rm -f "$_out_f" "$_err_f"
    printf -v "${prefix}_RC" '%s' "1"
    printf -v "${prefix}_DETAIL" '%s' "${engine} init -backend=false failed (rc=${_vim_rc}): ${_vim_err:0:220}"
    return 0
  fi

  # 3. Full schema & expression validation
  _vim_rc=0
  (cd "$module_dir" && env "${env_args[@]}" "$bin" validate -json -no-color) >"$_out_f" 2>"$_err_f" || _vim_rc=$?
  _vim_out="$(cat "$_out_f")"
  _vim_err="$(cat "$_err_f")"
  rm -f "$_out_f" "$_err_f"
  if [ "$_vim_rc" -ne 0 ]; then
    printf -v "${prefix}_RC" '%s' "1"
    printf -v "${prefix}_DETAIL" '%s' "${engine} validate failed (rc=${_vim_rc}): ${_vim_err:0:120} ${_vim_out:0:120}"
    return 0
  fi

  if command -v jq >/dev/null 2>&1; then
    if ! jq -e '.valid == true and .error_count == 0' <<<"$_vim_out" >/dev/null 2>&1; then
      printf -v "${prefix}_RC" '%s' "1"
      printf -v "${prefix}_DETAIL" '%s' "${engine} validate JSON reported invalid: ${_vim_out:0:220}"
      return 0
    fi
  elif ! grep -q '"valid":[[:space:]]*true' <<<"$_vim_out"; then
    printf -v "${prefix}_RC" '%s' "1"
    printf -v "${prefix}_DETAIL" '%s' "${engine} validate output missing valid=true: ${_vim_out:0:220}"
    return 0
  fi

  printf -v "${prefix}_RC" '%s' "0"
  printf -v "${prefix}_DETAIL" '%s' "${engine} fmt+init+validate passed"
  return 0
}

# Verify a generated `variables.tf` does NOT hardcode a `default = "makefast-org/..."`
# OIDC trust repository, keeps `github_repository` required (no default), and enforces
# a validation guard rejecting `makefast-org/`.
iac_has_no_makefast_org_default() {
  local vars_file="${1:-}"
  [ -f "$vars_file" ] || return 1
  if grep -Eq '^[[:space:]]*default[[:space:]]*=.*makefast-org/' "$vars_file"; then
    return 1
  fi
  awk '
    /^variable[[:space:]]+"github_repository"[[:space:]]*\{/ {
      in_var = 1
      found_var = 1
      depth = 1
      next
    }
    in_var {
      if ($0 ~ /^[[:space:]]*default[[:space:]]*=/) has_default = 1
      if ($0 ~ /makefast-org\// && $0 ~ /startswith|validation|condition|error_message/) has_guard = 1
      tmp = $0
      n_open = gsub(/\{/, "{", tmp)
      n_close = gsub(/\}/, "}", tmp)
      depth += n_open - n_close
      if (depth <= 0) in_var = 0
    }
    END {
      exit (found_var && !has_default && has_guard) ? 0 : 1
    }
  ' "$vars_file"
}

check_no_leftovers() {
  local work_dir="${1:-}"
  local tmpdir="${2:-}"
  local runner_pid="${3:-}"

  local work_clean="${work_dir%/}"
  local work_real=""
  local runner_sess=""
  if [ -n "$work_clean" ]; then
    work_real="$(_harness_resolve_dir "$work_clean")"
    work_real="${work_real%/}"
    if [ -f "$work_clean/.runner_sess" ]; then
      runner_sess="$(tr -d '[:space:]' < "$work_clean/.runner_sess" 2>/dev/null || true)"
    fi
  fi

  local issues=""
  local self_pid="$$"
  local self_pgid=""
  local self_darwin_sid=""
  if command -v perl >/dev/null 2>&1; then
    self_pgid="$(perl -e 'print getpgrp(0)' 2>/dev/null || true)"
    if [ "$(uname -s 2>/dev/null || true)" = "Darwin" ]; then
      self_darwin_sid="$(perl -e '
        my $s0 = syscall(310, 0);
        my $sp = syscall(310, 0 + $$);
        print $s0 if $s0 > 0 && $s0 == $sp;
      ' 2>/dev/null || true)"
    fi
  fi

  local ps_ok=0
  local ps_out=""
  if ps_out="$(LC_ALL=C ps -A -o pid= -o ppid= -o pgid= -o sess= -o args= 2>/dev/null | cut -c 1-4096)" && [[ "$ps_out" == *[![:space:]]* ]]; then
    ps_ok=1
  elif ps_out="$(LC_ALL=C ps -A -o pid= -o ppid= -o pgid= -o sid= -o args= 2>/dev/null | cut -c 1-4096)" && [[ "$ps_out" == *[![:space:]]* ]]; then
    ps_ok=1
  fi

  if [ "$ps_ok" -eq 0 ]; then
    issues+="process table check failed: ps returned an error or empty output"$'\n'
  fi

  # On Darwin, /bin/ps `sess` prints a hex kernel session pointer rather than a numeric
  # session leader PID. Query getsid(pid) (SYS_getsid=310) for candidate PIDs so session
  # leader matching works even if .runner_sess was not pre-recorded and runner_pid exited.
  local darwin_sid_hits=""
  if [ "$ps_ok" -eq 1 ] && [ -n "$self_darwin_sid" ] && [[ "$runner_pid" =~ ^[0-9]+$ ]] && [ "$runner_pid" != "$self_darwin_sid" ]; then
    darwin_sid_hits="$(
      printf '%s\n' "$ps_out" | perl -e '
        my $target = 0 + shift(@ARGV);
        while (<STDIN>) {
          if (/^\s*(\d+)\s/) {
            my $p = 0 + $1;
            my $s = syscall(310, $p);
            print "$p " if $s == $target;
          }
        }
      ' "$runner_pid" 2>/dev/null || true
    )"
  fi

  # (a) Lingering processes in <runner_pid>'s session, process group, descendant tree, or under <work_dir>.
  local proc_diag=""
  if [ "$ps_ok" -eq 1 ] && [ -n "$ps_out" ]; then
    proc_diag="$(
      printf '%s\n' "$ps_out" | awk \
        -v rpid="$runner_pid" \
        -v rsess="$runner_sess" \
        -v spid="$self_pid" \
        -v spgid="$self_pgid" \
        -v dsid_hits="$darwin_sid_hits" \
        -v wdir="$work_clean" \
        -v wreal="$work_real" '
        function has_work_path(s, p,    idx, after, ch) {
          if (p == "") return 0
          idx = index(s, p)
          while (idx > 0) {
            after = idx + length(p)
            if (after > length(s)) return 1
            ch = substr(s, after, 1)
            if (ch == "/" || ch == " " || ch == "\t" || ch == "\"" || ch == "\047") return 1
            s = substr(s, idx + 1)
            idx = index(s, p)
          }
          return 0
        }
        BEGIN {
          nd = split(dsid_hits, darr, " ")
          for (i = 1; i <= nd; i++) {
            if (darr[i] != "") dsid[darr[i] + 0] = 1
          }
        }
        {
          pid = $1 + 0
          ppid = $2 + 0
          pgid = $3 + 0
          sess_tok = $4
          sub(/^[[:space:]]*[0-9]+[[:space:]]+[0-9]+[[:space:]]+[0-9]+[[:space:]]+[^[:space:]]+[[:space:]]*/, "", $0)
          cmd[pid] = $0
          parent[pid] = ppid
          pgrp[pid] = pgid
          sess[pid] = sess_tok
          pids[++n] = pid
        }
        END {
          cur = spid + 0
          guard = 0
          while (cur > 0 && guard < 64) {
            anc[cur] = 1
            if (!(cur in parent) || parent[cur] == cur) break
            cur = parent[cur]
            guard++
          }
          if (spgid == "" && (spid + 0) in pgrp) {
            spgid = pgrp[spid + 0]
          }
          ssess = ((spid + 0) in sess) ? sess[spid + 0] : ""
          target_pgid = ""
          target_sess = rsess
          if (rpid ~ /^[0-9]+$/) {
            rnum = rpid + 0
            if (rnum in pgrp) {
              target_pgid = pgrp[rnum]
            } else {
              target_pgid = rnum
            }
            if (target_sess == "" && (rnum in sess)) {
              target_sess = sess[rnum]
            }
          }
          for (i = 1; i <= n; i++) {
            p = pids[i]
            if (p in anc) continue
            if (parent[p] == (spid + 0)) continue
            c = cmd[p]
            hit = 0
            if (rpid ~ /^[0-9]+$/) {
              rnum = rpid + 0
              walk = p
              wguard = 0
              while (walk > 0 && wguard < 64) {
                if (walk == rnum) { hit = 1; break }
                if (!(walk in parent) || parent[walk] == walk) break
                walk = parent[walk]
                wguard++
              }
              if (target_pgid != "" && target_pgid != (spgid + 0) && pgrp[p] == target_pgid) hit = 1
              if (sess[p] ~ /^[0-9]+$/ && (sess[p] + 0) == rnum && sess[p] != ssess && rnum != (spid + 0)) hit = 1
              if (p in dsid) hit = 1
            }
            if (target_sess != "" && target_sess != ssess && target_sess != "0" && sess[p] == target_sess) hit = 1
            if (has_work_path(c, wdir) || has_work_path(c, wreal)) hit = 1
            if (hit) {
              printf "lingering process pid=%d pgid=%d sess=%s: %s\n", p, pgrp[p], sess[p], c
            }
          }
        }
      '
    )"
  fi

  if [ -z "$proc_diag" ] && [[ "$runner_pid" =~ ^[0-9]+$ ]]; then
    if [ "$runner_pid" != "$self_pid" ] && [ "$runner_pid" != "${self_pgid:-}" ]; then
      if kill -0 "-$runner_pid" 2>/dev/null; then
        proc_diag="lingering process group pgid=$runner_pid is still active"
      elif kill -0 "$runner_pid" 2>/dev/null; then
        proc_diag="lingering runner process pid=$runner_pid is still active"
      fi
    fi
  fi
  if [ -n "$proc_diag" ]; then
    issues+="${proc_diag}"$'\n'
  fi

  # (b) Active filesystem mounts under <work_dir>.
  if [ -n "$work_clean" ]; then
    local mount_bin=""
    if command -v mount >/dev/null 2>&1; then
      mount_bin="mount"
    elif [ -x /sbin/mount ]; then
      mount_bin="/sbin/mount"
    elif [ -x /bin/mount ]; then
      mount_bin="/bin/mount"
    fi
    if [ -n "$mount_bin" ]; then
      local mount_out=""
      if mount_out="$(LC_ALL=C "$mount_bin" 2>/dev/null)"; then
        local mount_hits=""
        mount_hits="$(
          printf '%s\n' "$mount_out" | awk -v wdir="$work_clean" -v wreal="$work_real" '
            function has_mnt(s, p,    idx, after, ch) {
              if (p == "") return 0
              idx = index(s, p)
              while (idx > 0) {
                after = idx + length(p)
                if (after > length(s)) return 1
                ch = substr(s, after, 1)
                if (ch == "/" || ch == " " || ch == "\t" || ch == "(") return 1
                s = substr(s, idx + 1)
                idx = index(s, p)
              }
              return 0
            }
            has_mnt($0, wdir) || has_mnt($0, wreal) {
              printf "lingering mount: %s\n", $0
            }
          '
        )"
        if [ -n "$mount_hits" ]; then
          issues+="${mount_hits}"$'\n'
        fi
      fi
    fi
  fi

  # (c) makefast-plan-* entries inside <tmpdir>.
  if [ -n "$tmpdir" ] && [ -d "$tmpdir" ]; then
    local plan_hits=""
    plan_hits="$(find "$tmpdir" -name 'makefast-plan-*' 2>/dev/null || true)"
    if [ -n "$plan_hits" ]; then
      local entry
      while IFS= read -r entry; do
        [ -z "$entry" ] && continue
        issues+="lingering temp entry: ${entry}"$'\n'
      done <<<"$plan_hits"
    fi
  fi

  # (d) VMs named mf-harness-* (via limactl list if installed, and via ps command lines).
  if command -v limactl >/dev/null 2>&1; then
    local lima_out=""
    if lima_out="$(limactl list --format '{{.Name}}|{{.Status}}' 2>/dev/null)"; then
      local lima_hits=""
      lima_hits="$(
        printf '%s\n' "$lima_out" | awk -F'|' '$1 ~ /^mf-harness-/ { printf "lingering lima VM: %s (%s)\n", $1, $2 }'
      )"
      if [ -n "$lima_hits" ]; then
        issues+="${lima_hits}"$'\n'
      fi
    elif lima_out="$(limactl list 2>/dev/null)"; then
      local lima_hits2=""
      lima_hits2="$(
        printf '%s\n' "$lima_out" | awk 'NR > 1 && $1 ~ /^mf-harness-/ { printf "lingering lima VM: %s (%s)\n", $1, $2 }'
      )"
      if [ -n "$lima_hits2" ]; then
        issues+="${lima_hits2}"$'\n'
      fi
    fi
  fi

  if [ "$ps_ok" -eq 1 ] && [ -n "$ps_out" ]; then
    local vm_proc_hits=""
    vm_proc_hits="$(
      printf '%s\n' "$ps_out" | awk -v spid="$self_pid" '
        {
          pid = $1 + 0
          ppid = $2 + 0
          sub(/^[[:space:]]*[0-9]+[[:space:]]+[0-9]+[[:space:]]+[0-9]+[[:space:]]+[^[:space:]]+[[:space:]]*/, "", $0)
          cmd[pid] = $0
          parent[pid] = ppid
          pids[++n] = pid
        }
        END {
          cur = spid + 0
          guard = 0
          while (cur > 0 && guard < 64) {
            anc[cur] = 1
            if (!(cur in parent) || parent[cur] == cur) break
            cur = parent[cur]
            guard++
          }
          for (i = 1; i <= n; i++) {
            p = pids[i]
            if (p in anc) continue
            if (parent[p] == (spid + 0)) continue
            if (index(cmd[p], "mf-harness-") > 0) {
              printf "lingering harness VM process pid=%d: %s\n", p, cmd[p]
            }
          }
        }
      '
    )"
    if [ -n "$vm_proc_hits" ]; then
      issues+="${vm_proc_hits}"$'\n'
    fi
  fi

  if [ -n "$issues" ]; then
    printf '%s' "$issues"
    return 1
  fi
  return 0
}

scrub_record_text() {
  local input=""
  if [ "$#" -gt 0 ]; then
    input="$1"
  else
    input="$(cat)"
  fi

  local pairs_buf=""

  _add_path_pair() {
    local raw="${1:-}"
    local tok="${2:-}"
    [ -z "$raw" ] && return 0
    local clean="${raw%/}"
    [ -z "$clean" ] && return 0
    [ "$clean" = "/" ] && return 0
    pairs_buf+="$(printf '%d\tpath\t%s\t%s' "${#clean}" "$clean" "$tok")"$'\n'
    local real=""
    if [ -d "$clean" ]; then
      real="$(_harness_resolve_dir "$clean")"
    elif [ -d "$(dirname "$clean")" ]; then
      real="$(_harness_resolve_dir "$(dirname "$clean")")/$(basename "$clean")"
    fi
    real="${real%/}"
    if [ -n "$real" ] && [ "$real" != "/" ] && [ "$real" != "$clean" ]; then
      pairs_buf+="$(printf '%d\tpath\t%s\t%s' "${#real}" "$real" "$tok")"$'\n'
    fi
  }

  _add_word_pair() {
    local raw="${1:-}"
    local tok="${2:-}"
    [ -z "$raw" ] && return 0
    [ "${#raw}" -lt 2 ] && return 0
    local lower
    lower="$(printf '%s' "$raw" | LC_ALL=C tr '[:upper:]' '[:lower:]')"
    case "$lower" in
      pass|fail|missing|normal|red|baseline|new|darwin|linux|arm64|aarch64|amd64|x86_64|git|tofu|terraform|opentofu|version|main|vm|ci|qa|dev|app|ask|auto|propose|plan|init|fork|runner|stage|stages|check|postgres|yml|yaml|toml|infra|test|user|host|work|path|makefast|mode|verdict|leftovers|reason)
        return 0
        ;;
    esac
    pairs_buf+="$(printf '%d\tword\t%s\t%s' "${#raw}" "$raw" "$tok")"$'\n'
  }

  _add_path_pair "${WORK:-}" "<WORK>"
  _add_path_pair "${HARNESS_CALLER_WORK:-}" "<WORK>"
  _add_path_pair "${TMPDIR:-}" "<TMPDIR>"
  _add_path_pair "${HARNESS_CALLER_TMPDIR:-}" "<TMPDIR>"
  _add_path_pair "${MAKEFAST_BIN:-}" "<MAKEFAST_BIN>"
  _add_path_pair "${TOFU_BIN:-}" "<TOFU_BIN>"
  _add_path_pair "${TERRAFORM_BIN:-}" "<TERRAFORM_BIN>"
  _add_path_pair "${HARNESS_ROOT:-}" "<HARNESS>"
  _add_path_pair "${REPO_ROOT:-}" "<REPO>"
  _add_path_pair "${HARNESS_REPO_ROOT:-}" "<REPO>"
  _add_path_pair "${HARNESS_BINARY_REPO_ROOT:-}" "<REPO>"
  _add_path_pair "${HOME:-}" "<HOME>"
  _add_path_pair "${HARNESS_CALLER_HOME:-}" "<HOME>"

  local cur_user="" cur_host="" cur_short_host=""
  cur_user="$(id -un 2>/dev/null || true)"
  cur_host="$(hostname 2>/dev/null || true)"
  cur_short_host="${cur_host%%.*}"

  local u
  for u in "${USER:-}" "${LOGNAME:-}" "${HARNESS_CALLER_USER:-}" "$cur_user"; do
    if [ -n "$u" ]; then
      _add_path_pair "/Users/$u" "<HOME>"
      _add_path_pair "/home/$u" "<HOME>"
      _add_word_pair "$u" "<USER>"
    fi
  done

  local h
  for h in "${HOSTNAME:-}" "${HARNESS_CALLER_HOST:-}" "$cur_host" "$cur_short_host"; do
    if [ -n "$h" ]; then
      _add_word_pair "$h" "<HOST>"
      _add_word_pair "${h%%.*}" "<HOST>"
    fi
  done

  local sorted_pairs=""
  if [ -n "$pairs_buf" ]; then
    sorted_pairs="$(printf '%s' "$pairs_buf" | LC_ALL=C sort -t $'\t' -k1,1nr)"
  fi

  local scrubbed=""
  scrubbed="$(
    {
      if [ -n "$sorted_pairs" ]; then
        printf '%s\n' "$sorted_pairs"
      fi
      printf '__HARNESS_SCRUB_BODY__\n'
      printf '%s\n' "$input"
    } | awk '
      function is_alnum(c) {
        return (c ~ /[A-Za-z0-9_]/)
      }
      function replace_lit(s, pat, rep,    out, pos, plen) {
        if (pat == "") return s
        plen = length(pat)
        out = ""
        while ((pos = index(s, pat)) > 0) {
          out = out substr(s, 1, pos - 1) rep
          s = substr(s, pos + plen)
        }
        return out s
      }
      function replace_word(s, pat, rep,    out, pos, plen, prev_c, next_c) {
        if (pat == "") return s
        plen = length(pat)
        out = ""
        while ((pos = index(s, pat)) > 0) {
          prev_c = (pos > 1) ? substr(s, pos - 1, 1) : ""
          next_c = (pos + plen <= length(s)) ? substr(s, pos + plen, 1) : ""
          if (!is_alnum(prev_c) && !is_alnum(next_c)) {
            out = out substr(s, 1, pos - 1) rep
          } else {
            out = out substr(s, 1, pos + plen - 1)
          }
          s = substr(s, pos + plen)
        }
        return out s
      }
      function scrub_abs_subpaths(s,    out, prev_c) {
        out = ""
        while (match(s, /\/(Users|home|private|var\/folders|var\/tmp|tmp|opt|usr\/local|Volumes)\/[^[:space:]\047"():;,\]]*/)) {
          prev_c = (RSTART > 1) ? substr(s, RSTART - 1, 1) : (length(out) > 0 ? substr(out, length(out), 1) : "")
          if (prev_c == "" || prev_c !~ /[A-Za-z0-9_.>-]/) {
            out = out substr(s, 1, RSTART - 1) "<PATH>"
          } else {
            out = out substr(s, 1, RSTART + RLENGTH - 1)
          }
          s = substr(s, RSTART + RLENGTH)
        }
        return out s
      }
      function scrub_bare_roots(s,    out, prev_c, after_pos, next_c, prev_ok, next_ok) {
        out = ""
        while (match(s, /\/(tmp|private)/)) {
          prev_c = (RSTART > 1) ? substr(s, RSTART - 1, 1) : (length(out) > 0 ? substr(out, length(out), 1) : "")
          after_pos = RSTART + RLENGTH
          next_c = (after_pos <= length(s)) ? substr(s, after_pos, 1) : ""
          prev_ok = (prev_c == "" || prev_c !~ /[A-Za-z0-9_.>\/-]/)
          next_ok = (next_c == "" || next_c ~ /[[:space:]\047"():;,\]}]/)
          if (prev_ok && next_ok) {
            out = out substr(s, 1, RSTART - 1) "<PATH>"
          } else {
            out = out substr(s, 1, RSTART + RLENGTH - 1)
          }
          s = substr(s, RSTART + RLENGTH)
        }
        return out s
      }
      !in_body {
        if ($0 == "__HARNESS_SCRUB_BODY__") {
          in_body = 1
          next
        }
        split($0, f, "\t")
        if (f[3] != "" && !seen[f[2] SUBSEP f[3]]++) {
          ++np
          kind[np] = f[2]
          pat[np] = f[3]
          rep[np] = f[4]
        }
        next
      }
      {
        line = $0
        for (i = 1; i <= np; i++) {
          if (kind[i] == "path") {
            line = replace_lit(line, pat[i], rep[i])
          }
        }
        # Strip any remaining absolute host filesystem paths using POSIX awk without backreferences.
        line = scrub_abs_subpaths(line)
        line = scrub_bare_roots(line)
        for (i = 1; i <= np; i++) {
          if (kind[i] == "word") {
            line = replace_word(line, pat[i], rep[i])
          }
        }
        print line
      }
    '
  )"

  printf '%s\n' "$scrubbed"
}
