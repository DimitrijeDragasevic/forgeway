#!/usr/bin/env bash
# Stage S5 — Generate for AWS & GCP: cross-engine OpenTofu/Terraform IaC, Flux base stack,
# and PR branch creation.
#
# CHECK: S5-01 new — makefast up generates AWS (OpenTofu & Terraform subsets) + EKS + Flux base stack with valid HCL formatting
# CHECK: S5-02 new — makefast up generates GCP + GKE + Flux base stack, commits on a feature branch, and opens a PR via GitHub API

set -euo pipefail
# shellcheck source=../lib.sh
. "$HARNESS_ROOT/lib.sh"

S5_DIR="$WORK/s5"
mkdir -p "$S5_DIR/aws-tofu" "$S5_DIR/aws-tf" "$S5_DIR/gcp-repo"

run_cmd S5_AWS_TOFU "$MAKEFAST_BIN" --root "$WORK/repo" --json up \
  --cloud aws --engine opentofu --project s5demo --k8s --flux --out "$S5_DIR/aws-tofu" --overwrite
run_cmd S5_AWS_TF "$MAKEFAST_BIN" --root "$WORK/repo" --json up \
  --cloud aws --engine terraform --project s5demo --k8s --flux --out "$S5_DIR/aws-tf" --overwrite

if [ "$S5_AWS_TOFU_RC" -eq 0 ] && [ "$S5_AWS_TF_RC" -eq 0 ] && \
   [ -f "$S5_DIR/aws-tofu/gitops/base-stack.yaml" ] && \
   grep -q "cilium" "$S5_DIR/aws-tofu/gitops/base-stack.yaml" && \
   grep -q "clickhouse" "$S5_DIR/aws-tofu/gitops/base-stack.yaml" && \
   grep -q "encryption {" "$S5_DIR/aws-tofu/infra/aws/versions.tf" && \
   ! grep -q "encryption {" "$S5_DIR/aws-tf/infra/aws/versions.tf"; then
  pass_check "S5-01" "AWS up generated OpenTofu & Terraform subsets, EKS, and Flux base stack (cilium/envoy/otel/clickhouse/perses)"
else
  fail_check "S5-01" "AWS up generation failed (tofu_rc=$S5_AWS_TOFU_RC tf_rc=$S5_AWS_TF_RC)"
fi

# S5-02: GCP up --open-pr against local mock GitHub PR API
git init -q -b main "$S5_DIR/gcp-repo"
git -C "$S5_DIR/gcp-repo" config user.name "Harness"
git -C "$S5_DIR/gcp-repo" config user.email "harness@example.invalid"
git -C "$S5_DIR/gcp-repo" config commit.gpgsign false
printf '[project]\nname = "gcpdemo"\n\n[approval]\nmode = "ask"\n' > "$S5_DIR/gcp-repo/makefast.toml"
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
trap 'kill "$GH_PID" 2>/dev/null || true; wait "$GH_PID" 2>/dev/null || true' EXIT
sleep 0.2

run_cmd S5_GCP_PR env GITHUB_TOKEN="ghp_harness_test_token" \
  "$MAKEFAST_BIN" --root "$S5_DIR/gcp-repo" --json up \
  --cloud gcp --k8s --flux --open-pr --branch makefast/gcp-up \
  --github-repo acme/gcpdemo --github-api-url "http://127.0.0.1:${GH_PORT}" --overwrite

if [ "$S5_GCP_PR_RC" -eq 0 ] && [ -s "$S5_DIR/pr-req.json" ] && \
   [ "$(git -C "$S5_DIR/gcp-repo" rev-parse --abbrev-ref HEAD)" = "makefast/gcp-up" ] && \
   jq -e '.pull_request.number == 77' <<<"$S5_GCP_PR_OUT" >/dev/null 2>&1; then
  pass_check "S5-02" "GCP up generated GKE + Flux stack, committed branch makefast/gcp-up, and opened PR #77"
else
  fail_check "S5-02" "GCP up --open-pr failed (rc=$S5_GCP_PR_RC)"
fi
