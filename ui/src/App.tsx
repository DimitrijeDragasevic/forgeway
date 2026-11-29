import { useCallback, useEffect, useRef, useState } from 'react';
import {
  ackAlarm,
  approvePr,
  arrayBufferToBase64Url,
  destroyFork,
  fetchExtendedSnapshot,
  fetchVapidPublicKey,
  subscribeLiveEvents,
  subscribePush,
  urlBase64ToUint8Array,
} from './api';
import { playAlarmChime } from './audio';
import { AlarmsView } from './components/AlarmsView';
import { ApprovalsView } from './components/ApprovalsView';
import { FiringAlarmBanner } from './components/FiringAlarmBanner';
import { ForksView } from './components/ForksView';
import { ObservabilityView } from './components/ObservabilityView';
import { OverviewView } from './components/OverviewView';
import { ProofRunsView } from './components/ProofRunsView';
import { Badge } from './formatters';
import type { ConsoleExtendedSnapshot, ConsoleTabId } from './types';

const EMPTY_SNAPSHOT: ConsoleExtendedSnapshot = {
  snapshot: {
    project_name: 'Makefast Console',
    approval_mode: 'ask',
    cloud: null,
    public_key_hex: '',
    active_forks: [],
    recent_runs: [],
    recent_receipts: [],
    recent_incidents: [],
    queued_jobs: [],
  },
  active_alarms: [],
  dashboards: [],
  changelog: [],
  push_subscriptions_count: 0,
};

const TABS: Array<{ id: ConsoleTabId; label: string }> = [
  { id: 'overview', label: 'Fleet Overview' },
  { id: 'alarms', label: 'Alarms & On-Call' },
  { id: 'forks', label: 'System Forks' },
  { id: 'runs', label: 'Proof Runs & Replays' },
  { id: 'approvals', label: 'Approvals & Change Log' },
  { id: 'observability', label: 'Observability & Dashboards' },
];

export function App() {
  const [activeTab, setActiveTab] = useState<ConsoleTabId>('overview');
  const [data, setData] = useState<ConsoleExtendedSnapshot>(EMPTY_SNAPSHOT);
  const [bearerToken, setBearerToken] = useState('');
  const [actor, setActor] = useState('console-operator');
  const [pollIntervalMs, setPollIntervalMs] = useState(5000);
  const [audibleEnabled, setAudibleEnabled] = useState(false);
  const [statusMessage, setStatusMessage] = useState(
    'Connecting to local Makefast snapshot API...'
  );

  const audibleRef = useRef(audibleEnabled);
  audibleRef.current = audibleEnabled;

  const refreshData = useCallback(async (tokenOverride?: string) => {
    const tok = tokenOverride ?? bearerToken;
    try {
      const next = await fetchExtendedSnapshot(tok);
      setData(next);
      setStatusMessage(`Live snapshot synced (${next.snapshot.project_name})`);
      if (
        audibleRef.current &&
        next.active_alarms.some((alarm) => alarm.state === 'firing')
      ) {
        playAlarmChime();
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setStatusMessage(`Snapshot sync error: ${message}`);
    }
  }, [bearerToken]);

  useEffect(() => {
    void refreshData();
  }, [refreshData]);

  useEffect(() => {
    if (pollIntervalMs <= 0) {
      return undefined;
    }
    const timer = window.setInterval(() => {
      void refreshData();
    }, pollIntervalMs);
    return () => window.clearInterval(timer);
  }, [pollIntervalMs, refreshData]);

  useEffect(() => {
    return subscribeLiveEvents(() => {
      void refreshData();
    });
  }, [refreshData]);

  const handleAckAlarm = async (alarmId: string) => {
    try {
      await ackAlarm(
        {
          alarm_id: alarmId,
          actor: actor.trim() || 'console-operator',
        },
        bearerToken
      );
      setStatusMessage(`Acknowledged alarm ${alarmId}`);
      await refreshData();
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setStatusMessage(`Acknowledge error: ${message}`);
    }
  };

  const handleDestroyFork = async (forkId: string) => {
    try {
      await destroyFork({ fork_id: forkId }, bearerToken);
      setStatusMessage(`Destroyed fork ${forkId}`);
      await refreshData();
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setStatusMessage(`Destroy fork error: ${message}`);
    }
  };

  const handleSubmitApproval = async (params: {
    repo: string;
    prNumber: number;
    commitSha: string;
    approved: boolean;
  }) => {
    try {
      await approvePr(
        {
          repo: params.repo,
          pr_number: params.prNumber,
          commit_sha: params.commitSha,
          actor: actor.trim() || 'console-operator',
          approved: params.approved,
        },
        bearerToken
      );
      setStatusMessage(
        `Recorded PR #${params.prNumber} ${params.approved ? 'approval' : 'rejection'}`
      );
      await refreshData();
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setStatusMessage(`PR approval error: ${message}`);
    }
  };

  const handleSubscribePush = async () => {
    try {
      const vapid = await fetchVapidPublicKey(bearerToken);
      let endpoint = `local-pwa-push://${actor.trim() || 'console-operator'}`;
      let p256dh = vapid.public_key;
      let auth = 'bWFrZWZhc3QtYXV0aC0xNg';

      if ('serviceWorker' in navigator && navigator.serviceWorker.ready) {
        try {
          const registration = await navigator.serviceWorker.ready;
          if (registration.pushManager) {
            const sub = await registration.pushManager.subscribe({
              userVisibleOnly: true,
              applicationServerKey: urlBase64ToUint8Array(vapid.public_key),
            });
            endpoint = sub.endpoint;
            p256dh = arrayBufferToBase64Url(sub.getKey('p256dh')) || p256dh;
            auth = arrayBufferToBase64Url(sub.getKey('auth')) || auth;
          }
        } catch {
          // Fall back to deterministic local PWA subscription registration in air-gapped browsers without external FCM.
        }
      }

      const result = await subscribePush({ endpoint, p256dh, auth }, bearerToken);
      setStatusMessage(
        `Subscribed Web Push alerts (${result.push_subscriptions_count} active)`
      );
      await refreshData();
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setStatusMessage(`Web Push subscribe error: ${message}`);
    }
  };

  const { snapshot } = data;
  const modeUpper = snapshot.approval_mode.toUpperCase();
  const cloudUpper = (snapshot.cloud ?? 'local').toUpperCase();

  return (
    <div>
      <header className="topbar">
        <div className="brand">
          <img src="/icon.svg" alt="" className="brand-logo" />
          <div className="brand-title">{snapshot.project_name}</div>
          <div className="meta-pills">
            <Badge
              label={`MODE: ${modeUpper}`}
              tone={modeUpper === 'AUTO' ? 'ok' : 'warn'}
            />
            <Badge label={`CLOUD: ${cloudUpper}`} />
            <Badge
              label={`PUSH SUBS: ${data.push_subscriptions_count}`}
              tone={data.push_subscriptions_count > 0 ? 'ok' : 'info'}
            />
          </div>
        </div>

        <div className="controls">
          <input
            type="password"
            aria-label="Bearer token"
            placeholder="OIDC / Bearer token"
            value={bearerToken}
            onChange={(e) => setBearerToken(e.target.value)}
            style={{ width: '165px' }}
          />
          <input
            type="text"
            aria-label="Operator handle"
            placeholder="Operator handle"
            value={actor}
            onChange={(e) => setActor(e.target.value)}
            style={{ width: '145px' }}
          />
          <button
            type="button"
            className="btn-accent"
            onClick={() => void handleSubscribePush()}
          >
            Enable Push Alerts
          </button>
          <select
            aria-label="Auto refresh interval"
            value={String(pollIntervalMs)}
            onChange={(e) => setPollIntervalMs(Number(e.target.value))}
          >
            <option value="2000">2s</option>
            <option value="5000">5s</option>
            <option value="15000">15s</option>
            <option value="0">Paused</option>
          </select>
          <button type="button" onClick={() => void refreshData()}>
            Refresh Now
          </button>
        </div>
      </header>

      <nav className="tabs" role="tablist" aria-label="Makefast Console Views">
        {TABS.map((tab) => (
          <button
            key={tab.id}
            type="button"
            role="tab"
            className="tab-btn"
            aria-selected={activeTab === tab.id}
            onClick={() => setActiveTab(tab.id)}
          >
            {tab.label}
          </button>
        ))}
      </nav>

      <main>
        <FiringAlarmBanner
          alarms={data.active_alarms}
          audibleEnabled={audibleEnabled}
          onToggleAudible={() => setAudibleEnabled((prev) => !prev)}
          onAcknowledge={(alarmId) => void handleAckAlarm(alarmId)}
        />

        <div className="status-banner">
          <span data-testid="console-status">{statusMessage}</span>
          <span className="mono">
            {snapshot.public_key_hex
              ? `Ed25519 Key: ${snapshot.public_key_hex.slice(0, 16)}...`
              : 'Ed25519 Key: pending'}
          </span>
        </div>

        <div role="tabpanel">
          {activeTab === 'overview' && <OverviewView data={data} />}
          {activeTab === 'alarms' && (
            <AlarmsView
              alarms={data.active_alarms}
              incidents={snapshot.recent_incidents}
              audibleEnabled={audibleEnabled}
              onToggleAudible={() => setAudibleEnabled((prev) => !prev)}
              onAcknowledge={(alarmId) => void handleAckAlarm(alarmId)}
            />
          )}
          {activeTab === 'forks' && (
            <ForksView
              forks={snapshot.active_forks}
              onDestroyFork={(forkId) => void handleDestroyFork(forkId)}
            />
          )}
          {activeTab === 'runs' && <ProofRunsView runs={snapshot.recent_runs} />}
          {activeTab === 'approvals' && (
            <ApprovalsView
              changelog={data.changelog}
              onSubmitApproval={(params) => void handleSubmitApproval(params)}
            />
          )}
          {activeTab === 'observability' && (
            <ObservabilityView
              dashboards={data.dashboards}
              defaultService={data.active_alarms[0]?.service ?? snapshot.project_name}
            />
          )}
        </div>
      </main>
    </div>
  );
}
