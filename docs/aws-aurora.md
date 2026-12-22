# AWS Aurora & 1% Database Subsetting

Makefast gives you two ways to test against an AWS Aurora PostgreSQL database without copying a huge database onto every developer's laptop:

1. **Aurora Fast Clones (in AWS):** Uses Aurora's built-in Copy-on-Write storage cloning. No extra base copy needed.
2. **1% Scrubbed Subset (local or CI):** Connects read-only to your Aurora reader (or clone), pulls a tiny 1% slice with every foreign key intact, scrubs all real user info, and saves a small local folder you can fork in milliseconds.

---

## 1. Set Up the AWS IAM Role (One Command)

Makefast generates a minimal, least-privilege OpenTofu/Terraform module for you (use `--engine terraform` if you prefer Terraform):

```bash
makefast platform up --cloud aws --aurora-only --aurora-cluster my-prod-aurora
```

This creates `infra/aws/aurora_iam.tf` with:
- **GitHub Actions OIDC login** — your CI never stores long-lived AWS keys.
- **One role:** `<project>-makefast-aurora-cloner` (and optional `trusted_principal_arns` if you also want developers to assume it locally via AWS SSO).
- **Hard safety limits:** The IAM policy allows cloning from `my-prod-aurora` into `makefast-fork-*`, and **only allows deleting clusters/instances prefixed with `makefast-fork-*` and tagged `ManagedBy=makefast-aurora-clone`**. It cannot delete or modify your production cluster.

*(If you are also deploying a full AWS Fork-Pool VPC, drop `--aurora-only` and pass `--aurora-cluster my-prod-aurora` to attach the same policy to the worker role.)*

Apply it once in AWS:

```bash
cd infra/aws
tofu init
tofu apply -var="github_repository=your-org/your-repo"
```

Copy the printed `aurora_cloner_role_arn` into your GitHub Actions workflow:

```yaml
- uses: aws-actions/configure-aws-credentials@v4
  with:
    role-to-assume: ${{ secrets.MAKEFAST_AURORA_ROLE_ARN }}
    aws-region: us-east-1
```

---

## 2. Create & Clean Up Aurora Fast Clones

Once your shell or CI has assumed the IAM role (standard `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN`, `AWS_REGION`):

```bash
# Create an Aurora Copy-on-Write fast clone (Serverless v2 writer, 0.5–2.0 ACU)
makefast fork aurora-clone \
  --source-cluster my-prod-aurora \
  --fork-id pr-42 \
  --region us-east-1 \
  --min-acu 0.5 \
  --max-acu 2.0 \
  --wait

# Check status and connection endpoint
makefast fork aurora-status --cluster makefast-fork-pr-42 --region us-east-1

# Tear down the clone and its writer instance when the PR closes
makefast fork aurora-delete --fork-id pr-42 --region us-east-1
```

> **Safety guardrail:** Makefast always prefixes clones with `makefast-fork-` and locally refuses any `aurora-delete` targeting a cluster without that prefix before sending a request to AWS.

---

## 3. Extract a 1% Scrubbed Database Subset

Don't want to keep a full copy of a huge database around? Pull a **1% relational subset** straight from your Aurora reader endpoint (or from a temporary Aurora clone) into a small local folder:

```bash
makefast fork subset \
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
makefast fork create pr-42 --source ./golden-1pct
```
