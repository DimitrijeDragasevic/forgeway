import type {
  ConsoleTabId,
  FeatureComparisonProfile,
  ForkHandle,
  ProofRunSummary,
} from './types';

export type FeatureLabSection = 'tests' | 'latency' | 'endpoints' | 'sizing';
export type EndpointFilterKind =
  | 'all'
  | 'added'
  | 'changed'
  | 'regressed'
  | 'removed'
  | 'identical';

export type ConsoleJourneyIntent =
  | {
      tab: 'profiles';
      profileId?: string;
      focusSection?: FeatureLabSection;
      endpointFilter?: EndpointFilterKind;
      reason?: string;
    }
  | {
      tab: 'forks';
      focusForkId?: string;
      reason?: string;
    }
  | {
      tab: 'runs';
      statusFilter?: 'all' | 'pass' | 'regression';
      searchQuery?: string;
      prNumber?: number;
      repo?: string;
      focusRunId?: string;
      focusSessionId?: string;
      reason?: string;
    };

export type SequencedJourneyIntent = ConsoleJourneyIntent & { seq: number };

export interface JourneyHistoryEntry {
  tab: ConsoleTabId;
  label: string;
  reason?: string | null;
}

export interface AgentPromptPayload {
  prompt: string;
  contextMarkdown?: string;
  contextLabel?: string;
}

export interface ConsoleNavigator {
  navigate: (intent: ConsoleJourneyIntent) => void;
  consumeIntent: (seq: number) => void;
  copyText: (text: string, label: string) => void;
  goBack: () => void;
  isMcpApp?: boolean;
  sendToAgent?: (payload: AgentPromptPayload) => void;
  openFile?: (filePath: string, line?: number) => void;
}

export function tabLabel(tab: ConsoleTabId): string {
  switch (tab) {
    case 'profiles':
      return 'Changes';
    case 'forks':
      return 'Sandboxes';
    case 'runs':
      return 'Traces';
  }
}

export function sortProfilesNewestFirst(
  profiles: FeatureComparisonProfile[] | undefined
): FeatureComparisonProfile[] {
  if (!Array.isArray(profiles) || profiles.length === 0) return [];
  return [...profiles].sort((a, b) =>
    b.created_at_utc.localeCompare(a.created_at_utc)
  );
}

export function extractPrNumberFromForkId(forkId: string): number | null {
  const match = forkId.match(/(?:^|[-_])pr[-_]?(\d+)(?:$|[-_])/i);
  if (!match) return null;
  const parsed = Number.parseInt(match[1], 10);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : null;
}

export function findMatchingRunForProfile(
  runs: ProofRunSummary[],
  profile: FeatureComparisonProfile
): ProofRunSummary | null {
  if (profile.receipt_id) {
    const byReceipt = runs.find((r) => r.receipt_id === profile.receipt_id);
    if (byReceipt) return byReceipt;
  }
  const atIdx = profile.candidate_ref.lastIndexOf('@');
  const candidateSha = atIdx >= 0 ? profile.candidate_ref.slice(atIdx + 1).trim().toLowerCase() : '';
  if (candidateSha.length >= 6) {
    const bySha = runs.find((r) => r.candidate_commit.toLowerCase().startsWith(candidateSha));
    if (bySha) return bySha;
  }
  return null;
}

export function findMatchingProfileForRun(
  profiles: FeatureComparisonProfile[],
  run: ProofRunSummary
): FeatureComparisonProfile | null {
  if (run.receipt_id) {
    const byReceipt = profiles.find((p) => p.receipt_id === run.receipt_id);
    if (byReceipt) return byReceipt;
  }
  const shortSha = run.candidate_commit.trim().slice(0, 7).toLowerCase();
  if (shortSha.length >= 6) {
    const byRef = profiles.find((p) => p.candidate_ref.toLowerCase().includes(shortSha));
    if (byRef) return byRef;
  }
  const repoSlug = run.repo.split('/').pop()?.toLowerCase() ?? '';
  if (repoSlug.length >= 3) {
    const byApp = profiles.find((p) => p.app_name.toLowerCase() === repoSlug);
    if (byApp) return byApp;
  }
  return null;
}

export function findMatchingForkForRun(
  forks: ForkHandle[],
  run: ProofRunSummary
): ForkHandle | null {
  if (run.pr_number === null) return null;
  const repoSlug = run.repo.split('/').pop()?.toLowerCase() ?? '';
  const exactMatches = forks.filter((f) => extractPrNumberFromForkId(f.fork_id) === run.pr_number);
  if (exactMatches.length === 0) return null;
  if (exactMatches.length === 1) return exactMatches[0];
  return (
    exactMatches.find((f) => repoSlug && f.fork_id.toLowerCase().includes(repoSlug)) ??
    exactMatches[0]
  );
}

export function scrollToElementId(id: string): void {
  if (typeof window === 'undefined' || typeof document === 'undefined') return;
  window.setTimeout(() => {
    if (typeof document === 'undefined') return;
    const el = document.getElementById(id);
    if (el && typeof el.scrollIntoView === 'function') {
      el.scrollIntoView({ behavior: 'smooth', block: 'start' });
    }
  }, 40);
}
