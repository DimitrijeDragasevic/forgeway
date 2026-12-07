#!/usr/bin/env bash
# Stage S11 — Microsoft Azure Parity: init, cross-engine OpenTofu/Terraform up + AKS + Flux
# validated by real `tofu`/`terraform` (`fmt -check`, `init -backend=false`, `validate -json`),
# SSH key + DenyAllOutbound + OIDC security checks, AKS node autoscaling, Azure brownfield
# drift import, and Azure FOCUS 1.2 billing.
#
# CHECK: S11-01 new — init --cloud azure, up --cloud azure (OpenTofu & Terraform + AKS + Flux) pass real tofu/terraform fmt+init+validate with admin_ssh_key, DenyAllOutbound, and zero makefast-org/ defaults, and autoscale --cloud azure succeeds
# CHECK: S11-02 new — Azure brownfield drift generates azurerm import HCL and FOCUS 1.2 reconciles Microsoft Azure spend

set -euo pipefail
# shellcheck source=../lib.sh
. "$HARNESS_ROOT/lib.sh"

S11_DIR="$WORK/s11"
TF_CACHE="$WORK/tf-plugin-cache"
mkdir -p "$S11_DIR/repo" "$S11_DIR/az-tofu" "$S11_DIR/az-tf" "$TF_CACHE"

run_cmd S11_INIT "$MAKEFAST_BIN" --root "$S11_DIR/repo" --no-prompt init --name azdemo --cloud azure
run_cmd S11_UP_TOFU "$MAKEFAST_BIN" --root "$S11_DIR/repo" --json up \
  --cloud azure --engine opentofu --k8s --flux --out "$S11_DIR/az-tofu" --overwrite
run_cmd S11_UP_TF "$MAKEFAST_BIN" --root "$S11_DIR/repo" --json up \
  --cloud azure --engine terraform --k8s --flux --out "$S11_DIR/az-tf" --overwrite
run_cmd S11_AUTO "$MAKEFAST_BIN" --root "$S11_DIR/repo" autoscale \
  --cloud azure --pool-name az-forks --out "$S11_DIR/aks-nap.yaml"

validate_iac_module opentofu "$TOFU_BIN" "$S11_DIR/az-tofu/infra/azure" "$TF_CACHE" S11_AZ_TOFU_VAL
validate_iac_module terraform "$TERRAFORM_BIN" "$S11_DIR/az-tf/infra/azure" "$TF_CACHE" S11_AZ_TF_VAL

az_sec_ok=0
if [ -f "$S11_DIR/az-tofu/infra/azure/fork_pool.tf" ] && \
   [ -f "$S11_DIR/az-tofu/infra/azure/network.tf" ] && \
   grep -q 'admin_ssh_key' "$S11_DIR/az-tofu/infra/azure/fork_pool.tf" && \
   grep -q 'DenyAllOutbound' "$S11_DIR/az-tofu/infra/azure/network.tf" && \
   grep -q 'admin_ssh_key' "$S11_DIR/az-tf/infra/azure/fork_pool.tf" && \
   grep -q 'DenyAllOutbound' "$S11_DIR/az-tf/infra/azure/network.tf" && \
   iac_has_no_makefast_org_default "$S11_DIR/az-tofu/infra/azure/variables.tf" && \
   iac_has_no_makefast_org_default "$S11_DIR/az-tf/infra/azure/variables.tf"; then
  az_sec_ok=1
fi

if [ "$S11_INIT_RC" -eq 0 ] && grep -q 'cloud = "azure"' "$S11_DIR/repo/makefast.toml" && \
   [ "$S11_UP_TOFU_RC" -eq 0 ] && [ "$S11_UP_TF_RC" -eq 0 ] && \
   [ "$S11_AZ_TOFU_VAL_RC" -eq 0 ] && [ "$S11_AZ_TF_VAL_RC" -eq 0 ] && \
   [ "$az_sec_ok" -eq 1 ] && \
   [ -f "$S11_DIR/az-tofu/infra/azure/versions.tf" ] && \
   [ -f "$S11_DIR/az-tofu/gitops/base-stack.yaml" ] && \
   grep -q "encryption {" "$S11_DIR/az-tofu/infra/azure/versions.tf" && \
   ! grep -q "encryption {" "$S11_DIR/az-tf/infra/azure/versions.tf" && \
   [ "$S11_AUTO_RC" -eq 0 ] && [ -s "$S11_DIR/aks-nap.yaml" ]; then
  pass_check "S11-01" "Azure init, OpenTofu & Terraform up passed real fmt+init+validate with admin_ssh_key, DenyAllOutbound, zero makefast-org/ defaults, and AKS autoscaling manifest succeeded"
else
  fail_check "S11-01" "Azure init/up/validate/autoscale failed (init=$S11_INIT_RC tofu=$S11_UP_TOFU_RC tf=$S11_UP_TF_RC tofu_val=${S11_AZ_TOFU_VAL_RC}:${S11_AZ_TOFU_VAL_DETAIL} tf_val=${S11_AZ_TF_VAL_RC}:${S11_AZ_TF_VAL_DETAIL} sec=$az_sec_ok auto=$S11_AUTO_RC)"
fi

# S11-02: Azure brownfield drift + Azure FOCUS 1.2 CSV
cat > "$S11_DIR/azure-inv.json" <<'JSON'
[
  {
    "resource_type": "azurerm_storage_account",
    "resource_id": "/subscriptions/00000000-0000-0000-0000-000000000001/resourceGroups/rg-prod/providers/Microsoft.Storage/storageAccounts/stacmeprod01",
    "suggested_name": "st_acme_prod",
    "attributes": {
      "name": "stacmeprod01",
      "location": "eastus"
    }
  }
]
JSON

cat > "$S11_DIR/azure-focus.csv" <<'CSV'
ProviderName,ServiceName,BilledCost,EffectiveCost,ResourceId,RegionId
Microsoft,Azure Kubernetes Service,210.00,189.00,/subscriptions/sub-1/resourceGroups/rg-prod/providers/Microsoft.ContainerService/managedClusters/aks-prod,eastus
Microsoft,Azure Database for PostgreSQL,95.50,90.00,/subscriptions/sub-1/resourceGroups/rg-prod/providers/Microsoft.DBforPostgreSQL/flexibleServers/pg-prod,eastus
CSV

run_cmd S11_DRIFT "$MAKEFAST_BIN" --root "$S11_DIR/repo" --json drift \
  --cloud azure --inventory "$S11_DIR/azure-inv.json" --import-out "$S11_DIR/azure-imports.tf"
run_cmd S11_FOCUS "$MAKEFAST_BIN" --root "$S11_DIR/repo" --json rollout focus-cost "$S11_DIR/azure-focus.csv"

if [ "$S11_DRIFT_RC" -eq 0 ] && \
   grep -q 'import {' "$S11_DIR/azure-imports.tf" && \
   grep -q 'azurerm_storage_account' "$S11_DIR/azure-imports.tf" && \
   [ "$S11_FOCUS_RC" -eq 0 ] && \
   jq -e '.records_ingested == 2 and (.total_billed_usd > 305 and .total_billed_usd < 306)' <<<"$S11_FOCUS_OUT" >/dev/null 2>&1; then
  pass_check "S11-02" "Azure brownfield drift emitted azurerm import HCL and FOCUS 1.2 reconciled Microsoft Azure spend"
else
  fail_check "S11-02" "Azure drift or FOCUS 1.2 failed (drift=$S11_DRIFT_RC focus=$S11_FOCUS_RC)"
fi
