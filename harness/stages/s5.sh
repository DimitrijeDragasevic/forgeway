#!/usr/bin/env bash
# Stage S5 — Generate for AWS & GCP: cross-engine OpenTofu/Terraform IaC validated by
# real `tofu`/`terraform` (`fmt -check`, `init -backend=false`, `validate -json`),
# OIDC trust & DNS-egress security checks, Flux base stack, and PR branch creation.
#
# CHECK: S5-01 new — forgeway up generates AWS (OpenTofu & Terraform subsets) + EKS + Flux base stack that pass real tofu/terraform fmt+init+validate, allow DNS 53 + HTTPS 443 egress, and omit forgeway-org/ OIDC defaults
# CHECK: S5-02 new — forgeway up generates GCP (OpenTofu & Terraform subsets) + GKE + Flux base stack that pass real tofu/terraform fmt+init+validate, omit forgeway-org/ OIDC defaults, commit on a feature branch, and open a PR via GitHub API

set -euo pipefail
# shellcheck source=../lib.sh
. "$HARNESS_ROOT/lib.sh"

S5_DIR="$WORK/s5"
TF_CACHE="$WORK/tf-plugin-cache"
mkdir -p "$S5_DIR/aws-tofu" "$S5_DIR/aws-tf" "$S5_DIR/gcp-repo" "$S5_DIR/gcp-tf" "$TF_CACHE"

run_cmd S5_AWS_TOFU "$FORGEWAY_BIN" --root "$WORK/repo" --json up \
  --cloud aws --engine opentofu --project s5demo --k8s --flux --out "$S5_DIR/aws-tofu" --overwrite
run_cmd S5_AWS_TF "$FORGEWAY_BIN" --root "$WORK/repo" --json up \
  --cloud aws --engine terraform --project s5demo --k8s --flux --out "$S5_DIR/aws-tf" --overwrite

validate_iac_module opentofu "$TOFU_BIN" "$S5_DIR/aws-tofu/infra/aws" "$TF_CACHE" S5_AWS_TOFU_VAL
validate_iac_module terraform "$TERRAFORM_BIN" "$S5_DIR/aws-tf/infra/aws" "$TF_CACHE" S5_AWS_TF_VAL

aws_sg_ok=0
if [ -f "$S5_DIR/aws-tofu/infra/aws/fork_pool.tf" ] && \
   grep -q 'from_port[[:space:]]*=[[:space:]]*443' "$S5_DIR/aws-tofu/infra/aws/fork_pool.tf" && \
   grep -q 'from_port[[:space:]]*=[[:space:]]*53' "$S5_DIR/aws-tofu/infra/aws/fork_pool.tf" && \
   grep -q 'to_port[[:space:]]*=[[:space:]]*53' "$S5_DIR/aws-tofu/infra/aws/fork_pool.tf" && \
   grep -q 'protocol[[:space:]]*=[[:space:]]*"udp"' "$S5_DIR/aws-tofu/infra/aws/fork_pool.tf" && \
   ! grep -Eq '^[[:space:]]*ingress[[:space:]]*\{' "$S5_DIR/aws-tofu/infra/aws/fork_pool.tf"; then
  aws_sg_ok=1
fi

aws_oidc_ok=0
if iac_has_no_forgeway_org_default "$S5_DIR/aws-tofu/infra/aws/variables.tf" && \
   iac_has_no_forgeway_org_default "$S5_DIR/aws-tf/infra/aws/variables.tf"; then
  aws_oidc_ok=1
fi

if [ "$S5_AWS_TOFU_RC" -eq 0 ] && [ "$S5_AWS_TF_RC" -eq 0 ] && \
   [ "$S5_AWS_TOFU_VAL_RC" -eq 0 ] && [ "$S5_AWS_TF_VAL_RC" -eq 0 ] && \
   [ "$aws_sg_ok" -eq 1 ] && [ "$aws_oidc_ok" -eq 1 ] && \
   [ -f "$S5_DIR/aws-tofu/gitops/base-stack.yaml" ] && \
   grep -q "cilium" "$S5_DIR/aws-tofu/gitops/base-stack.yaml" && \
   grep -q "clickhouse" "$S5_DIR/aws-tofu/gitops/base-stack.yaml" && \
   grep -q "encryption {" "$S5_DIR/aws-tofu/infra/aws/versions.tf" && \
   ! grep -q "encryption {" "$S5_DIR/aws-tf/infra/aws/versions.tf"; then
  pass_check "S5-01" "AWS OpenTofu & Terraform subsets passed real fmt+init+validate, enforced DNS 53 + HTTPS 443 egress-only SG, omitted forgeway-org/ OIDC defaults, and generated EKS + Flux base stack"
else
  fail_check "S5-01" "AWS up validation failed (tofu_rc=$S5_AWS_TOFU_RC tf_rc=$S5_AWS_TF_RC tofu_val=${S5_AWS_TOFU_VAL_RC}:${S5_AWS_TOFU_VAL_DETAIL} tf_val=${S5_AWS_TF_VAL_RC}:${S5_AWS_TF_VAL_DETAIL} sg=$aws_sg_ok oidc=$aws_oidc_ok)"
fi

# S5-02: GCP up --open-pr against local mock GitHub PR API + real OpenTofu & Terraform validation
git init -q -b main "$S5_DIR/gcp-repo"
git -C "$S5_DIR/gcp-repo" config user.name "Harness"
git -C "$S5_DIR/gcp-repo" config user.email "harness@example.invalid"
git -C "$S5_DIR/gcp-repo" config commit.gpgsign false
printf '[project]\nname = "gcpdemo"\n\n[approval]\nmode = "ask"\n' > "$S5_DIR/gcp-repo/forgeway.toml"
git -C "$S5_DIR/gcp-repo" add -A && git -C "$S5_DIR/gcp-repo" commit -q -m "init"

GH_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
python3 - "$GH_PORT" "$S5_DIR/pr-req.json" >"$S5_DIR/gh.log" 2>&1 <<'PY' &
import http.server, json, sys
port, out_path = int(sys.argv[1]), sys.argv[2]
class H(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        n = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(n).decode()
        open(out_path, "w").write(body)
        resp = json.dumps({"number": 77, "html_url": "https://github.com/acme/gcpdemo/pull/77"}).encode()
        self.send_response(201)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(resp)))
        self.end_headers()
        self.wfile.write(resp)
    def log_message(self, *args): pass
http.server.HTTPServer(("127.0.0.1", port), H).serve_forever()
PY
GH_PID=$!
trap '[ -n "${GH_PID:-}" ] && { kill "$GH_PID" 2>/dev/null || true; wait "$GH_PID" 2>/dev/null || true; }' EXIT
sleep 0.2

run_cmd S5_GCP_PR env GITHUB_TOKEN="ghp_harness_test_token" \
  "$FORGEWAY_BIN" --root "$S5_DIR/gcp-repo" --json up \
  --cloud gcp --k8s --flux --open-pr --branch forgeway/gcp-up \
  --github-repo acme/gcpdemo --github-api-url "http://127.0.0.1:${GH_PORT}" --overwrite

kill "$GH_PID" 2>/dev/null || true
wait "$GH_PID" 2>/dev/null || true
GH_PID=""

run_cmd S5_GCP_TF "$FORGEWAY_BIN" --root "$WORK/repo" --json up \
  --cloud gcp --engine terraform --project gcpdemo --k8s --flux --out "$S5_DIR/gcp-tf" --overwrite

# Validate GCP OpenTofu module in an isolated copy so git status in gcp-repo stays clean.
cp -Rp "$S5_DIR/gcp-repo/infra/gcp" "$S5_DIR/gcp-tofu-val"
validate_iac_module opentofu "$TOFU_BIN" "$S5_DIR/gcp-tofu-val" "$TF_CACHE" S5_GCP_TOFU_VAL
validate_iac_module terraform "$TERRAFORM_BIN" "$S5_DIR/gcp-tf/infra/gcp" "$TF_CACHE" S5_GCP_TF_VAL

gcp_oidc_ok=0
if iac_has_no_forgeway_org_default "$S5_DIR/gcp-repo/infra/gcp/variables.tf" && \
   iac_has_no_forgeway_org_default "$S5_DIR/gcp-tf/infra/gcp/variables.tf"; then
  gcp_oidc_ok=1
fi

if [ "$S5_GCP_PR_RC" -eq 0 ] && [ "$S5_GCP_TF_RC" -eq 0 ] && \
   [ "$S5_GCP_TOFU_VAL_RC" -eq 0 ] && [ "$S5_GCP_TF_VAL_RC" -eq 0 ] && \
   [ "$gcp_oidc_ok" -eq 1 ] && \
   [ -s "$S5_DIR/pr-req.json" ] && \
   [ "$(git -C "$S5_DIR/gcp-repo" rev-parse --abbrev-ref HEAD)" = "forgeway/gcp-up" ] && \
   jq -e '.pull_request.number == 77' <<<"$S5_GCP_PR_OUT" >/dev/null 2>&1; then
  pass_check "S5-02" "GCP OpenTofu & Terraform subsets passed real fmt+init+validate, omitted forgeway-org/ OIDC defaults, committed branch forgeway/gcp-up, and opened PR #77"
else
  fail_check "S5-02" "GCP up validation failed (pr_rc=$S5_GCP_PR_RC tf_rc=$S5_GCP_TF_RC tofu_val=${S5_GCP_TOFU_VAL_RC}:${S5_GCP_TOFU_VAL_DETAIL} tf_val=${S5_GCP_TF_VAL_RC}:${S5_GCP_TF_VAL_DETAIL} oidc=$gcp_oidc_ok)"
fi
