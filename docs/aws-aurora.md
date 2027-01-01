# AWS Aurora & 1% Database Subsetting

Forgeway gives you two ways to test against an AWS Aurora PostgreSQL database without copying a huge database onto every developer's laptop:

1. **Aurora Fast Clones (in AWS):** Uses Aurora's built-in Copy-on-Write storage cloning. No extra base copy needed.
2. **1% Scrubbed Subset (local or CI):** Connects read-only to your Aurora reader (or clone), pulls a tiny 1% slice with every foreign key intact, scrubs all real user info, and saves a small local folder you can fork in milliseconds.

---

## 1. Least-Privilege AWS IAM & OIDC Checklist

Create a dedicated IAM role (for example `<project>-forgeway-aurora-cloner`) using your preferred AWS IAM workflow with these exact guardrails:

1. **GitHub Actions OIDC trust (no static AWS keys):**
   - Configure `token.actions.githubusercontent.com` as the federated principal and restrict `token.actions.githubusercontent.com:sub` using exact **`StringEquals`** matching (for example `repo:<your-org>/<your-repo>:ref:refs/heads/main` or an explicit GitHub Environment subject—avoid wildcard `*` repo/branch patterns).
   - Optionally allow developers to assume the same role locally via AWS SSO / IAM Identity Center.
2. **Prefix- and tag-scoped Aurora permissions:**
   - Permit `rds:RestoreDBClusterToPointInTime` from your source cluster ARN (`arn:aws:rds:<region>:<account>:cluster:<source-cluster>`) strictly into target cluster ARNs matching `arn:aws:rds:<region>:<account>:cluster:forgeway-fork-*`.
   - Permit `rds:CreateDBInstance`, `rds:ModifyDBCluster`, `rds:AddTagsToResource`, `rds:DescribeDBClusters`, and `rds:DescribeDBInstances` scoped to `forgeway-fork-*` (plus read-only `rds:DescribeDBClusters` on `<source-cluster>`).
   - Restrict `rds:DeleteDBCluster` and `rds:DeleteDBInstance` strictly to `forgeway-fork-*` resources carrying the tag condition `aws:ResourceTag/ManagedBy = forgeway-aurora-clone` so the role can never delete or modify your production cluster.
3. **Optional customer-managed KMS key:**
   - If your Aurora cluster uses a customer-managed KMS key, grant `kms:Decrypt`, `kms:DescribeKey`, `kms:CreateGrant`, and `kms:GenerateDataKey*` on that key ARN only with condition `kms:ViaService = rds.<region>.amazonaws.com`, and pass `--kms-key <arn>` to `forgeway fork aurora-clone`.

Minimal IAM policy template (replace `<region>`, `<account>`, and `<source-cluster>`):

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Sid": "CloneFromSourceClusterOnly",
      "Effect": "Allow",
      "Action": [
        "rds:RestoreDBClusterToPointInTime",
        "rds:DescribeDBClusters",
        "rds:DescribeDBInstances"
      ],
      "Resource": [
        "arn:aws:rds:<region>:<account>:cluster:<source-cluster>",
        "arn:aws:rds:<region>:<account>:cluster:forgeway-fork-*",
        "arn:aws:rds:<region>:<account>:db:forgeway-fork-*"
      ]
    },
    {
      "Sid": "ManageForgewayCloneInstances",
      "Effect": "Allow",
      "Action": [
        "rds:CreateDBInstance",
        "rds:ModifyDBCluster",
        "rds:AddTagsToResource"
      ],
      "Resource": [
        "arn:aws:rds:<region>:<account>:cluster:forgeway-fork-*",
        "arn:aws:rds:<region>:<account>:db:forgeway-fork-*"
      ]
    },
    {
      "Sid": "DeleteTaggedForgewayClonesOnly",
      "Effect": "Allow",
      "Action": [
        "rds:DeleteDBCluster",
        "rds:DeleteDBInstance"
      ],
      "Resource": [
        "arn:aws:rds:<region>:<account>:cluster:forgeway-fork-*",
        "arn:aws:rds:<region>:<account>:db:forgeway-fork-*"
      ],
      "Condition": {
        "StringEquals": {
          "aws:ResourceTag/ManagedBy": "forgeway-aurora-clone"
        }
      }
    }
  ]
}
```

Assume the role in GitHub Actions via OIDC:

```yaml
- uses: aws-actions/configure-aws-credentials@v4
  with:
    role-to-assume: ${{ secrets.FORGEWAY_AURORA_ROLE_ARN }}
    aws-region: us-east-1
```

---

## 2. Create & Clean Up Aurora Fast Clones

Once your shell or CI has assumed the IAM role (standard `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN`, `AWS_REGION`):

```bash
# Create an Aurora Copy-on-Write fast clone (Serverless v2 writer, 0.5–2.0 ACU)
forgeway fork aurora-clone \
  --source-cluster my-prod-aurora \
  --fork-id pr-42 \
  --region us-east-1 \
  --min-acu 0.5 \
  --max-acu 2.0 \
  --wait

# Check status and connection endpoint
forgeway fork aurora-status --cluster forgeway-fork-pr-42 --region us-east-1

# Tear down the clone and its writer instance when the PR closes
forgeway fork aurora-delete --fork-id pr-42 --region us-east-1
```

> **Safety guardrail:** The CLI always normalizes `--fork-id` to the `forgeway-fork-<slug>` prefix, and the underlying Aurora client (`delete_clone`) locally refuses any cluster or member instance identifier without the `forgeway-fork-` prefix before signing a delete request to AWS.

---

## 3. Extract a 1% Scrubbed Database Subset

Don't want to keep a full copy of a huge database around? Pull a **1% relational subset** straight from your Aurora reader endpoint (or from a temporary Aurora clone) into a small local folder:

```bash
forgeway fork subset \
  --source-url "postgresql://readonly@my-prod-aurora.cluster-ro-xyz.us-east-1.rds.amazonaws.com:5432/app" \
  --target-dir ./golden-1pct \
  --percent 1.0
```

*(You can also stream into an existing empty Postgres database using `--target-url` instead of `--target-dir`.)*

### What `fork subset` does automatically
1. **Read-only on source:** Opens a `REPEATABLE READ READ ONLY` transaction so it never writes to your Aurora cluster.
2. **Keeps small lookup tables intact:** Any table with `<= 100` rows (like `plans`, `roles`, `countries` — configurable via `--min-rows`) is copied 100%.
3. **Never breaks foreign keys:** Deterministically samples `1%` of large tables, then walks every foreign key upward (including multi-column composite keys and self-referencing hierarchies) until 0 orphan rows remain, and verifies every FK constraint after loading.
4. **Syncs sequences:** Resets Postgres serial/identity sequences so future `INSERT`s never collide.
5. **Scrubs real customer data:** Automatically replaces emails, phone numbers, tokens, and API keys with realistic fakes while keeping table links valid (pass `--no-mask` only if your source is already fake data).

Once `./golden-1pct` is created, every local PR fork off it takes milliseconds:

```bash
forgeway fork create pr-42 --source ./golden-1pct
```
