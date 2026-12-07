//! Incident/Rollback-to-PR Attribution (`ReleaseFeedbackStore`) & FinOps FOCUS 1.2
//! Cross-Cloud Cost Layer (`ingest_focus_1_2_csv`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use mf_protocol::{now_utc_rfc3339, CloudProvider, FocusCostSummary, RiskLevel};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::error::RolloutError;

/// Actionable review feedback hint derived from historical production incidents and
/// canary rollbacks overlapping a candidate PR's modified files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseFeedbackHint {
    pub risk_floor: RiskLevel,
    pub offending_pr_numbers: Vec<u64>,
    pub incident_ids: Vec<String>,
    pub hotspot_files: Vec<String>,
    pub summary: String,
}

/// SQLite WAL-backed store attributing production incidents and rollbacks to the PRs and
/// source files that introduced them, raising the asymmetric risk floor on future PRs
/// touching historical incident hotspots.
pub struct ReleaseFeedbackStore {
    conn: Mutex<Connection>,
}

impl std::fmt::Debug for ReleaseFeedbackStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReleaseFeedbackStore")
            .finish_non_exhaustive()
    }
}

impl ReleaseFeedbackStore {
    /// Opens (or creates) a SQLite WAL-backed release feedback store at `path`.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, RolloutError> {
        let path_ref = path.as_ref();
        if let Some(parent) = path_ref.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path_ref)?;
        Self::from_connection(conn)
    }

    /// Opens an ephemeral in-memory SQLite release feedback store.
    pub fn open_in_memory() -> Result<Self, RolloutError> {
        let conn = Connection::open_in_memory()?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Self, RolloutError> {
        conn.busy_timeout(Duration::from_millis(5_000))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;

             CREATE TABLE IF NOT EXISTS release_incidents (
                 id              INTEGER PRIMARY KEY AUTOINCREMENT,
                 incident_id     TEXT NOT NULL,
                 pr_number       INTEGER NOT NULL,
                 commit_sha      TEXT NOT NULL,
                 recorded_at_utc TEXT NOT NULL,
                 UNIQUE(incident_id, pr_number)
             );

             CREATE TABLE IF NOT EXISTS release_incident_files (
                 incident_row_id INTEGER NOT NULL REFERENCES release_incidents(id) ON DELETE CASCADE,
                 file_path       TEXT NOT NULL,
                 UNIQUE(incident_row_id, file_path)
             );

             CREATE INDEX IF NOT EXISTS idx_release_incident_files_path
                 ON release_incident_files(file_path);",
        )?;

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock_conn(&self) -> Result<MutexGuard<'_, Connection>, RolloutError> {
        self.conn
            .lock()
            .map_err(|e| RolloutError::LockPoisoned(e.to_string()))
    }

    /// Returns the active SQLite `journal_mode`.
    pub fn journal_mode(&self) -> Result<String, RolloutError> {
        let conn = self.lock_conn()?;
        let mode: String = conn.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
        Ok(mode.to_ascii_lowercase())
    }

    /// Records a production incident or canary rollback linked to `pr_number`, `commit_sha`,
    /// and the `touched_files` changed by that PR.
    pub fn record_release_incident(
        &self,
        pr_number: u64,
        commit_sha: &str,
        incident_id: &str,
        touched_files: &[String],
    ) -> Result<(), RolloutError> {
        if pr_number == 0 {
            return Err(RolloutError::InvalidInput(
                "pr_number must be greater than 0".to_string(),
            ));
        }
        let sha_trimmed = commit_sha.trim();
        if sha_trimmed.is_empty() {
            return Err(RolloutError::InvalidInput(
                "commit_sha must not be empty".to_string(),
            ));
        }
        let inc_trimmed = incident_id.trim();
        if inc_trimmed.is_empty() {
            return Err(RolloutError::InvalidInput(
                "incident_id must not be empty".to_string(),
            ));
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let now = now_utc_rfc3339();

        tx.execute(
            "INSERT INTO release_incidents (incident_id, pr_number, commit_sha, recorded_at_utc)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(incident_id, pr_number) DO UPDATE SET
                 commit_sha = excluded.commit_sha,
                 recorded_at_utc = excluded.recorded_at_utc",
            params![inc_trimmed, pr_number as i64, sha_trimmed, now],
        )?;

        let row_id: i64 = tx.query_row(
            "SELECT id FROM release_incidents WHERE incident_id = ?1 AND pr_number = ?2",
            params![inc_trimmed, pr_number as i64],
            |row| row.get(0),
        )?;

        for raw_file in touched_files {
            let norm = normalize_file_path(raw_file);
            if !norm.is_empty() {
                tx.execute(
                    "INSERT OR IGNORE INTO release_incident_files (incident_row_id, file_path)
                     VALUES (?1, ?2)",
                    params![row_id, norm],
                )?;
            }
        }

        tx.commit()?;
        Ok(())
    }

    /// Computes the historical [`RiskLevel`] floor and sorted culprit PR numbers for
    /// `candidate_files`:
    /// - `>= 2` prior incidents on overlapping files -> [`RiskLevel::High`]
    /// - `1` prior incident on overlapping files -> [`RiskLevel::Medium`]
    /// - `0` prior incidents -> [`RiskLevel::Low`]
    pub fn historical_risk_floor_for_files(
        &self,
        candidate_files: &[String],
    ) -> Result<(RiskLevel, Vec<u64>), RolloutError> {
        let normalized: BTreeSet<String> = candidate_files
            .iter()
            .map(|f| normalize_file_path(f))
            .filter(|f| !f.is_empty())
            .collect();

        if normalized.is_empty() {
            return Ok((RiskLevel::Low, Vec::new()));
        }

        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT ri.id, ri.pr_number
             FROM release_incidents ri
             INNER JOIN release_incident_files rif ON rif.incident_row_id = ri.id
             WHERE rif.file_path = ?1",
        )?;

        let mut matched_incident_ids: BTreeSet<i64> = BTreeSet::new();
        let mut matched_prs: BTreeSet<u64> = BTreeSet::new();

        for path in &normalized {
            let rows = stmt.query_map(params![path], |row| {
                let inc_id: i64 = row.get(0)?;
                let pr_num: i64 = row.get(1)?;
                Ok((inc_id, pr_num as u64))
            })?;
            for row in rows {
                let (inc_id, pr_num) = row?;
                matched_incident_ids.insert(inc_id);
                matched_prs.insert(pr_num);
            }
        }

        let risk = match matched_incident_ids.len() {
            0 => RiskLevel::Low,
            1 => RiskLevel::Medium,
            _ => RiskLevel::High,
        };

        Ok((risk, matched_prs.into_iter().collect()))
    }

    /// Records a canary rollback event linked to its offending PR, commit SHA, and touched
    /// files so future PRs touching those hotspot files automatically receive elevated
    /// review risk hints.
    pub fn record_canary_rollback(
        &self,
        pr_number: u64,
        commit_sha: &str,
        rollback_id: &str,
        touched_files: &[String],
    ) -> Result<(), RolloutError> {
        self.record_release_incident(pr_number, commit_sha, rollback_id, touched_files)
    }

    /// Retrieves a structured [`ReleaseFeedbackHint`] summarizing prior incidents/rollbacks,
    /// offending PRs, overlapping hotspot files, and the resulting [`RiskLevel`] floor for
    /// future code reviews touching `candidate_files`.
    pub fn feedback_hints_for_files(
        &self,
        candidate_files: &[String],
    ) -> Result<ReleaseFeedbackHint, RolloutError> {
        let normalized: BTreeSet<String> = candidate_files
            .iter()
            .map(|f| normalize_file_path(f))
            .filter(|f| !f.is_empty())
            .collect();

        if normalized.is_empty() {
            return Ok(ReleaseFeedbackHint {
                risk_floor: RiskLevel::Low,
                offending_pr_numbers: Vec::new(),
                incident_ids: Vec::new(),
                hotspot_files: Vec::new(),
                summary: "no prior release incidents or rollbacks on candidate files".to_string(),
            });
        }

        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT ri.id, ri.incident_id, ri.pr_number
             FROM release_incidents ri
             INNER JOIN release_incident_files rif ON rif.incident_row_id = ri.id
             WHERE rif.file_path = ?1",
        )?;

        let mut matched_row_ids: BTreeSet<i64> = BTreeSet::new();
        let mut matched_incidents: BTreeSet<String> = BTreeSet::new();
        let mut matched_prs: BTreeSet<u64> = BTreeSet::new();
        let mut hotspot_files: BTreeSet<String> = BTreeSet::new();

        for path in &normalized {
            let rows = stmt.query_map(params![path], |row| {
                let row_id: i64 = row.get(0)?;
                let incident_id: String = row.get(1)?;
                let pr_num: i64 = row.get(2)?;
                Ok((row_id, incident_id, pr_num as u64))
            })?;
            for row in rows {
                let (row_id, incident_id, pr_num) = row?;
                matched_row_ids.insert(row_id);
                matched_incidents.insert(incident_id);
                matched_prs.insert(pr_num);
                hotspot_files.insert(path.clone());
            }
        }

        let risk_floor = match matched_row_ids.len() {
            0 => RiskLevel::Low,
            1 => RiskLevel::Medium,
            _ => RiskLevel::High,
        };

        let offending_pr_numbers: Vec<u64> = matched_prs.into_iter().collect();
        let incident_ids: Vec<String> = matched_incidents.into_iter().collect();
        let hotspot_files: Vec<String> = hotspot_files.into_iter().collect();

        let summary = if offending_pr_numbers.is_empty() {
            "no prior release incidents or rollbacks on candidate files".to_string()
        } else {
            let prs_fmt = offending_pr_numbers
                .iter()
                .map(|p| format!("#{p}"))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "{:?} risk floor: {} prior release incident(s)/rollback(s) ({}) from PRs {} on hotspot file(s): {}",
                risk_floor,
                matched_row_ids.len(),
                incident_ids.join(", "),
                prs_fmt,
                hotspot_files.join(", ")
            )
        };

        Ok(ReleaseFeedbackHint {
            risk_floor,
            offending_pr_numbers,
            incident_ids,
            hotspot_files,
            summary,
        })
    }
}

fn normalize_file_path(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// Single parsed FinOps FOCUS 1.2 billing row preserving currency, charge category,
/// resource, and region attribution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FocusRecord {
    pub provider_name: String,
    pub service_name: String,
    pub billed_cost: f64,
    pub effective_cost: f64,
    pub billing_currency: String,
    pub charge_category: Option<String>,
    pub resource_id: String,
    pub region_id: String,
}

/// Aggregated FOCUS 1.2 totals for a single `BillingCurrency` (e.g. `"USD"`, `"EUR"`, `"GBP"`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CurrencyCostTotals {
    pub total_billed: f64,
    pub total_effective: f64,
    pub by_provider: BTreeMap<String, f64>,
    pub by_service: BTreeMap<String, f64>,
    pub record_count: usize,
}

/// Detailed FinOps FOCUS 1.2 ingestion report preserving per-currency totals (without mixing
/// non-USD spend into USD totals), `ChargeCategory`, `ResourceId`, `RegionId`, and warnings.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FocusDetailedCostReport {
    /// Backward-compatible USD-only [`FocusCostSummary`]; non-USD rows are never summed here.
    pub usd_summary: FocusCostSummary,
    /// Per-currency breakdown keyed by uppercase ISO 4217 code (e.g. `"USD"`, `"EUR"`).
    pub by_currency: BTreeMap<String, CurrencyCostTotals>,
    /// USD effective spend grouped by `ChargeCategory`.
    pub by_charge_category_usd: BTreeMap<String, f64>,
    /// USD effective spend grouped by non-empty `ResourceId`.
    pub by_resource_usd: BTreeMap<String, f64>,
    /// USD effective spend grouped by non-empty `RegionId`.
    pub by_region_usd: BTreeMap<String, f64>,
    /// Parsed FOCUS 1.2 rows across all currencies.
    pub records: Vec<FocusRecord>,
    /// Non-fatal ingestion warnings (such as non-USD rows excluded from USD totals).
    pub warnings: Vec<String>,
}

/// Parses a **FinOps FOCUS 1.2** CSV billing export (RFC 4180 quoted fields supported;
/// columns `ProviderName`, `ServiceName`, `BilledCost`, `EffectiveCost`, `ResourceId`,
/// `RegionId`, and optional `BillingCurrency`, `ChargeCategory`) across AWS, GCP, and
/// Microsoft Azure (`"Microsoft"` / `"Azure"`) into a unified USD [`FocusCostSummary`].
///
/// Non-USD rows are separated and never summed into USD totals; use
/// [`ingest_focus_1_2_csv_detailed`] to inspect non-USD currency totals, warnings,
/// `ChargeCategory`, `ResourceId`, and `RegionId` breakdowns.
pub fn ingest_focus_1_2_csv(csv_text: &str) -> Result<FocusCostSummary, RolloutError> {
    Ok(ingest_focus_1_2_csv_detailed(csv_text)?.usd_summary)
}

/// Parses a **FinOps FOCUS 1.2** CSV billing export into a full [`FocusDetailedCostReport`],
/// preserving `BillingCurrency`, `ChargeCategory`, `ResourceId`, and `RegionId`.
pub fn ingest_focus_1_2_csv_detailed(
    csv_text: &str,
) -> Result<FocusDetailedCostReport, RolloutError> {
    let trimmed_bom = csv_text.strip_prefix('\u{feff}').unwrap_or(csv_text);
    let rows = parse_rfc4180_csv(trimmed_bom)?;
    if rows.is_empty() {
        return Err(RolloutError::CsvParse(
            "FOCUS 1.2 CSV is empty (missing header row)".to_string(),
        ));
    }

    let header = &rows[0];
    let provider_idx = find_column_idx(header, "ProviderName")?;
    let service_idx = find_column_idx(header, "ServiceName")?;
    let billed_idx = find_column_idx(header, "BilledCost")?;
    let effective_idx = find_column_idx(header, "EffectiveCost")?;
    let resource_idx = find_column_idx(header, "ResourceId")?;
    let region_idx = find_column_idx(header, "RegionId")?;
    let currency_idx = find_optional_column_idx(header, "BillingCurrency");
    let charge_category_idx = find_optional_column_idx(header, "ChargeCategory");

    let mut max_required_idx = *[
        provider_idx,
        service_idx,
        billed_idx,
        effective_idx,
        resource_idx,
        region_idx,
    ]
    .iter()
    .max()
    .unwrap_or(&0);
    if let Some(idx) = currency_idx {
        max_required_idx = max_required_idx.max(idx);
    }
    if let Some(idx) = charge_category_idx {
        max_required_idx = max_required_idx.max(idx);
    }

    let mut report = FocusDetailedCostReport::default();

    for (line_idx, row) in rows.iter().enumerate().skip(1) {
        if row.iter().all(|cell| cell.trim().is_empty()) {
            continue;
        }
        if row.len() <= max_required_idx {
            return Err(RolloutError::CsvParse(format!(
                "row {} has {} columns, expected at least {}",
                line_idx + 1,
                row.len(),
                max_required_idx + 1
            )));
        }

        let provider = row[provider_idx].trim();
        let service = row[service_idx].trim();
        let resource_id = row[resource_idx].trim();
        let region_id = row[region_idx].trim();
        let charge_category = charge_category_idx
            .map(|idx| row[idx].trim())
            .filter(|s| !s.is_empty());
        let billing_currency = match currency_idx.map(|idx| row[idx].trim()) {
            Some(c) if !c.is_empty() => c.to_ascii_uppercase(),
            Some(_) => {
                report.warnings.push(format!(
                    "row {} has empty BillingCurrency; defaulting to USD",
                    line_idx + 1
                ));
                "USD".to_string()
            }
            None => "USD".to_string(),
        };

        if provider.is_empty() {
            return Err(RolloutError::CsvParse(format!(
                "row {} has empty ProviderName",
                line_idx + 1
            )));
        }

        let service_bucket_key = if service.is_empty() {
            if let Some(cat) = charge_category.filter(|c| is_empty_service_allowed_category(c)) {
                format!("<{cat}>")
            } else {
                return Err(RolloutError::CsvParse(format!(
                    "row {} has empty ServiceName",
                    line_idx + 1
                )));
            }
        } else {
            service.to_string()
        };

        let billed: f64 = row[billed_idx].trim().parse().map_err(|e| {
            RolloutError::CsvParse(format!(
                "row {} invalid BilledCost '{}': {e}",
                line_idx + 1,
                row[billed_idx]
            ))
        })?;
        let effective: f64 = row[effective_idx].trim().parse().map_err(|e| {
            RolloutError::CsvParse(format!(
                "row {} invalid EffectiveCost '{}': {e}",
                line_idx + 1,
                row[effective_idx]
            ))
        })?;

        if !billed.is_finite() || !effective.is_finite() {
            return Err(RolloutError::CsvParse(format!(
                "row {} contains non-finite cost value",
                line_idx + 1
            )));
        }

        // Record into per-currency breakdown regardless of currency.
        let currency_totals = report
            .by_currency
            .entry(billing_currency.clone())
            .or_default();
        currency_totals.total_billed += billed;
        currency_totals.total_effective += effective;
        *currency_totals
            .by_provider
            .entry(provider.to_string())
            .or_insert(0.0) += effective;
        *currency_totals
            .by_service
            .entry(service_bucket_key.clone())
            .or_insert(0.0) += effective;
        currency_totals.record_count += 1;

        if billing_currency == "USD" {
            report.usd_summary.total_billed_usd += billed;
            report.usd_summary.total_effective_usd += effective;
            *report
                .usd_summary
                .by_provider_usd
                .entry(provider.to_string())
                .or_insert(0.0) += effective;
            *report
                .usd_summary
                .by_service_usd
                .entry(service_bucket_key)
                .or_insert(0.0) += effective;
            report.usd_summary.records_ingested += 1;

            if let Some(cat) = charge_category {
                *report
                    .by_charge_category_usd
                    .entry(cat.to_string())
                    .or_insert(0.0) += effective;
            }
            if !resource_id.is_empty() {
                *report
                    .by_resource_usd
                    .entry(resource_id.to_string())
                    .or_insert(0.0) += effective;
            }
            if !region_id.is_empty() {
                *report
                    .by_region_usd
                    .entry(region_id.to_string())
                    .or_insert(0.0) += effective;
            }
        } else {
            report.warnings.push(format!(
                "row {}: non-USD BillingCurrency '{}' (billed={:.2}, effective={:.2}) separated from USD totals",
                line_idx + 1,
                billing_currency,
                billed,
                effective
            ));
        }

        report.records.push(FocusRecord {
            provider_name: provider.to_string(),
            service_name: service.to_string(),
            billed_cost: billed,
            effective_cost: effective,
            billing_currency,
            charge_category: charge_category.map(ToString::to_string),
            resource_id: resource_id.to_string(),
            region_id: region_id.to_string(),
        });
    }

    Ok(report)
}

fn is_empty_service_allowed_category(category: &str) -> bool {
    matches!(
        category.trim().to_ascii_lowercase().as_str(),
        "credit" | "adjustment" | "tax" | "rounding" | "discount"
    )
}

fn find_optional_column_idx(header: &[String], col_name: &str) -> Option<usize> {
    header
        .iter()
        .position(|h| h.trim().eq_ignore_ascii_case(col_name))
}

/// Maps a FinOps FOCUS 1.2 `ProviderName` string (including `"Microsoft"`, `"Azure"`,
/// `"Microsoft Azure"`, `"AWS"`, `"Amazon Web Services"`, `"GCP"`, `"Google Cloud"`)
/// to its canonical [`CloudProvider`].
pub fn canonical_cloud_provider_from_focus(provider_name: &str) -> Option<CloudProvider> {
    match provider_name.trim().to_ascii_lowercase().as_str() {
        "aws" | "amazon" | "amazon web services" => Some(CloudProvider::Aws),
        "gcp" | "google" | "google cloud" | "google cloud platform" => Some(CloudProvider::Gcp),
        "microsoft" | "azure" | "microsoft azure" => Some(CloudProvider::Azure),
        _ => None,
    }
}

/// Aggregates effective USD spend in `summary` for `target_provider` across all FOCUS 1.2
/// `ProviderName` aliases (for example, summing `"Microsoft"` and `"Azure"` for [`CloudProvider::Azure`]).
pub fn provider_spend_usd(summary: &FocusCostSummary, target_provider: CloudProvider) -> f64 {
    summary
        .by_provider_usd
        .iter()
        .filter(|(raw_name, _)| {
            canonical_cloud_provider_from_focus(raw_name) == Some(target_provider)
        })
        .map(|(_, &usd)| usd)
        .sum()
}

fn find_column_idx(header: &[String], col_name: &str) -> Result<usize, RolloutError> {
    header
        .iter()
        .position(|h| h.trim().eq_ignore_ascii_case(col_name))
        .ok_or_else(|| {
            RolloutError::CsvParse(format!("missing required FOCUS 1.2 column '{col_name}'"))
        })
}

fn parse_rfc4180_csv(text: &str) -> Result<Vec<Vec<String>>, RolloutError> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut current_field = String::new();
    let mut in_quotes = false;
    let mut field_had_quotes = false;
    let mut after_closing_quote = false;

    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    let _ = chars.next();
                    current_field.push('"');
                } else {
                    in_quotes = false;
                    after_closing_quote = true;
                }
            } else {
                current_field.push(ch);
            }
        } else if after_closing_quote {
            match ch {
                ',' => {
                    current_row.push(std::mem::take(&mut current_field));
                    field_had_quotes = false;
                    after_closing_quote = false;
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        let _ = chars.next();
                    }
                    current_row.push(std::mem::take(&mut current_field));
                    field_had_quotes = false;
                    after_closing_quote = false;
                    if !(current_row.len() == 1 && current_row[0].is_empty() && rows.is_empty()) {
                        rows.push(std::mem::take(&mut current_row));
                    } else {
                        current_row.clear();
                    }
                }
                '\n' => {
                    current_row.push(std::mem::take(&mut current_field));
                    field_had_quotes = false;
                    after_closing_quote = false;
                    if !(current_row.len() == 1 && current_row[0].is_empty() && rows.is_empty()) {
                        rows.push(std::mem::take(&mut current_row));
                    } else {
                        current_row.clear();
                    }
                }
                other => {
                    return Err(RolloutError::CsvParse(format!(
                        "unexpected trailing character '{other}' after closing quote in CSV field"
                    )));
                }
            }
        } else {
            match ch {
                '"' if current_field.trim().is_empty() && !field_had_quotes => {
                    current_field.clear();
                    in_quotes = true;
                    field_had_quotes = true;
                }
                '"' => {
                    return Err(RolloutError::CsvParse(
                        "unexpected quote inside unquoted CSV field".to_string(),
                    ));
                }
                ',' => {
                    current_row.push(std::mem::take(&mut current_field));
                    field_had_quotes = false;
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        let _ = chars.next();
                    }
                    current_row.push(std::mem::take(&mut current_field));
                    field_had_quotes = false;
                    if !(current_row.len() == 1 && current_row[0].is_empty() && rows.is_empty()) {
                        rows.push(std::mem::take(&mut current_row));
                    } else {
                        current_row.clear();
                    }
                }
                '\n' => {
                    current_row.push(std::mem::take(&mut current_field));
                    field_had_quotes = false;
                    if !(current_row.len() == 1 && current_row[0].is_empty() && rows.is_empty()) {
                        rows.push(std::mem::take(&mut current_row));
                    } else {
                        current_row.clear();
                    }
                }
                other => {
                    current_field.push(other);
                }
            }
        }
    }

    if in_quotes {
        return Err(RolloutError::CsvParse(
            "unterminated quoted field in FOCUS 1.2 CSV".to_string(),
        ));
    }

    if !current_field.is_empty() || !current_row.is_empty() || field_had_quotes {
        current_row.push(current_field);
        rows.push(current_row);
    }

    Ok(rows)
}
