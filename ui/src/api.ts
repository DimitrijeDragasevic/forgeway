import type {
  AckAlarmRequest,
  AckAlarmResponse,
  ApprovePrRequest,
  ApprovePrResponse,
  AutoMeasureRequest,
  AutoMeasureResponse,
  CiInitRequest,
  CiInitResponse,
  CiOptimizationReport,
  CiOptimizationRequest,
  ConsoleExtendedSnapshot,
  DashboardSnapshot,
  DestroyForkRequest,
  DestroyForkResponse,
  ExportProfileTestsRequest,
  ExportProfileTestsResponse,
  FeaturePortfolioAggregate,
  PromqlInstantResponse,
  PromqlLabelsResponse,
  PromqlRangeResponse,
  PushSubscribeResponse,
  PushSubscriptionRequest,
  SseConnectionState,
  TestReplayRequest,
  TestReplayResult,
  TestSourceInspection,
  VapidPublicKeyResponse,
} from './types';

function buildHeaders(token?: string, jsonBody = false): Record<string, string> {
  const headers: Record<string, string> = {};
  const trimmed = (token ?? '').trim();
  if (trimmed.length > 0) {
    headers['Authorization'] = `Bearer ${trimmed}`;
  }
  if (jsonBody) {
    headers['Content-Type'] = 'application/json';
  }
  return headers;
}

async function parseJsonOrError<T>(res: Response): Promise<T> {
  let payload: unknown = null;
  try {
    payload = await res.json();
  } catch {
    payload = null;
  }
  if (!res.ok) {
    const errMsg =
      payload && typeof payload === 'object' && 'error' in payload
        ? String((payload as { error: unknown }).error)
        : `HTTP ${res.status}`;
    throw new Error(errMsg);
  }
  return payload as T;
}

export async function fetchSnapshot(token?: string): Promise<DashboardSnapshot> {
  const res = await fetch('/api/snapshot', {
    method: 'GET',
    cache: 'no-store',
    headers: buildHeaders(token),
  });
  return parseJsonOrError<DashboardSnapshot>(res);
}

export async function fetchExtendedSnapshot(token?: string): Promise<ConsoleExtendedSnapshot> {
  const res = await fetch('/api/extended-snapshot', {
    method: 'GET',
    cache: 'no-store',
    headers: buildHeaders(token),
  });
  if (res.status === 404) {
    const baseSnapshot = await fetchSnapshot(token);
    return {
      snapshot: baseSnapshot,
      active_alarms: [],
      dashboards: [],
      changelog: [],
      pr_approvals: [],
      push_subscriptions_count: 0,
      feature_profiles: [],
    };
  }
  return parseJsonOrError<ConsoleExtendedSnapshot>(res);
}

export async function fetchFeaturePortfolioAggregate(
  token?: string
): Promise<FeaturePortfolioAggregate | null> {
  const res = await fetch('/api/v1/profiles/aggregate', {
    method: 'GET',
    cache: 'no-store',
    headers: buildHeaders(token),
  });
  if (res.status === 404) {
    return null;
  }
  return parseJsonOrError<FeaturePortfolioAggregate | null>(res);
}

export async function queryPromqlInstant(
  query: string,
  token?: string
): Promise<PromqlInstantResponse> {
  const params = new URLSearchParams({ query });
  const res = await fetch(`/api/v1/query?${params.toString()}`, {
    method: 'GET',
    cache: 'no-store',
    headers: buildHeaders(token),
  });
  return parseJsonOrError<PromqlInstantResponse>(res);
}

export async function queryPromqlRange(
  query: string,
  startSec: number,
  endSec: number,
  stepSec: number,
  token?: string
): Promise<PromqlRangeResponse> {
  const params = new URLSearchParams({
    query,
    start: String(Math.floor(startSec)),
    end: String(Math.floor(endSec)),
    step: String(Math.max(1, Math.floor(stepSec))),
  });
  const res = await fetch(`/api/v1/query_range?${params.toString()}`, {
    method: 'GET',
    cache: 'no-store',
    headers: buildHeaders(token),
  });
  return parseJsonOrError<PromqlRangeResponse>(res);
}

export async function fetchPromqlLabels(token?: string): Promise<string[]> {
  const res = await fetch('/api/v1/labels', {
    method: 'GET',
    cache: 'no-store',
    headers: buildHeaders(token),
  });
  const payload = await parseJsonOrError<PromqlLabelsResponse>(res);
  return Array.isArray(payload.data) ? payload.data : [];
}

export async function ackAlarm(
  req: AckAlarmRequest,
  token?: string
): Promise<AckAlarmResponse> {
  const res = await fetch('/api/actions/ack-alarm', {
    method: 'POST',
    headers: buildHeaders(token, true),
    body: JSON.stringify(req),
  });
  return parseJsonOrError<AckAlarmResponse>(res);
}

export async function approvePr(
  req: ApprovePrRequest,
  token?: string
): Promise<ApprovePrResponse> {
  const res = await fetch('/api/actions/approve-pr', {
    method: 'POST',
    headers: buildHeaders(token, true),
    body: JSON.stringify(req),
  });
  return parseJsonOrError<ApprovePrResponse>(res);
}

export async function destroyFork(
  req: DestroyForkRequest,
  token?: string
): Promise<DestroyForkResponse> {
  const res = await fetch('/api/actions/destroy-fork', {
    method: 'POST',
    headers: buildHeaders(token, true),
    body: JSON.stringify(req),
  });
  return parseJsonOrError<DestroyForkResponse>(res);
}

export async function fetchTestSource(
  params: { testId: string; testName: string },
  bearerToken?: string
): Promise<TestSourceInspection> {
  const qs = new URLSearchParams({
    test_id: params.testId,
    test_name: params.testName,
  });
  const res = await fetch(`/api/v1/tests/source?${qs.toString()}`, {
    method: 'GET',
    cache: 'no-store',
    headers: buildHeaders(bearerToken),
  });
  return parseJsonOrError<TestSourceInspection>(res);
}

export async function replayTestOnFork(
  req: TestReplayRequest,
  bearerToken?: string
): Promise<TestReplayResult> {
  const res = await fetch('/api/v1/tests/replay', {
    method: 'POST',
    headers: buildHeaders(bearerToken, true),
    body: JSON.stringify(req),
  });
  return parseJsonOrError<TestReplayResult>(res);
}

export async function runAutoMeasure(
  req: AutoMeasureRequest,
  bearerToken?: string
): Promise<AutoMeasureResponse> {
  const res = await fetch('/api/v1/profiles/auto-measure', {
    method: 'POST',
    headers: buildHeaders(bearerToken, true),
    body: JSON.stringify(req),
  });
  return parseJsonOrError<AutoMeasureResponse>(res);
}

export async function exportProfileTests(
  req: ExportProfileTestsRequest,
  bearerToken?: string
): Promise<ExportProfileTestsResponse> {
  const res = await fetch('/api/v1/profiles/export-tests', {
    method: 'POST',
    headers: buildHeaders(bearerToken, true),
    body: JSON.stringify(req),
  });
  return parseJsonOrError<ExportProfileTestsResponse>(res);
}

export async function initCiWorkflow(
  req: CiInitRequest,
  bearerToken?: string
): Promise<CiInitResponse> {
  const res = await fetch('/api/v1/ci/init', {
    method: 'POST',
    headers: buildHeaders(bearerToken, true),
    body: JSON.stringify(req),
  });
  return parseJsonOrError<CiInitResponse>(res);
}

export async function optimizeCiPipeline(
  req: CiOptimizationRequest,
  bearerToken?: string
): Promise<CiOptimizationReport> {
  const res = await fetch('/api/v1/ci/optimize', {
    method: 'POST',
    headers: buildHeaders(bearerToken, true),
    body: JSON.stringify(req),
  });
  return parseJsonOrError<CiOptimizationReport>(res);
}

export async function fetchVapidPublicKey(token?: string): Promise<VapidPublicKeyResponse> {
  const res = await fetch('/api/push/vapid-public-key', {
    method: 'GET',
    cache: 'no-store',
    headers: buildHeaders(token),
  });
  return parseJsonOrError<VapidPublicKeyResponse>(res);
}

export async function subscribePush(
  req: PushSubscriptionRequest,
  token?: string
): Promise<PushSubscribeResponse> {
  const res = await fetch('/api/push/subscribe', {
    method: 'POST',
    headers: buildHeaders(token, true),
    body: JSON.stringify(req),
  });
  return parseJsonOrError<PushSubscribeResponse>(res);
}

export function urlBase64ToUint8Array(base64Url: string): Uint8Array<ArrayBuffer> {
  const padding = '='.repeat((4 - (base64Url.length % 4)) % 4);
  const base64 = (base64Url + padding).replace(/-/g, '+').replace(/_/g, '/');
  const rawData = atob(base64);
  const buffer = new ArrayBuffer(rawData.length);
  const output = new Uint8Array(buffer);
  for (let i = 0; i < rawData.length; i += 1) {
    output[i] = rawData.charCodeAt(i);
  }
  return output;
}

export function arrayBufferToBase64Url(buf: ArrayBuffer | null): string {
  if (!buf) {
    return '';
  }
  const bytes = new Uint8Array(buf);
  let binary = '';
  for (let i = 0; i < bytes.byteLength; i += 1) {
    binary += String.fromCharCode(bytes[i]);
  }
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

function handleSsePayload(
  rawData: string,
  onUpdate: () => void,
  onStateChange?: (state: SseConnectionState) => void
): void {
  onStateChange?.('live');
  if (rawData.length > 0) {
    try {
      const parsed = JSON.parse(rawData) as { event_type?: string };
      if (parsed && parsed.event_type === 'connected') {
        return;
      }
    } catch {
      // Non-JSON payload: still trigger snapshot sync.
    }
  }
  onUpdate();
}

function dispatchSseFrame(
  rawFrame: string,
  onUpdate: () => void,
  onStateChange?: (state: SseConnectionState) => void
): void {
  const lines = rawFrame.split(/\r?\n/);
  const dataLines: string[] = [];
  for (const line of lines) {
    if (line.length === 0 || line.startsWith(':')) {
      continue;
    }
    if (line.startsWith('data:')) {
      dataLines.push(line.slice(5).replace(/^ /, ''));
    }
  }
  if (dataLines.length > 0) {
    handleSsePayload(dataLines.join('\n'), onUpdate, onStateChange);
  }
}

function subscribeAuthenticatedSse(
  token: string,
  onUpdate: () => void,
  onStateChange?: (state: SseConnectionState) => void
): () => void {
  let closed = false;
  let backoffMs = 1000;
  let retryTimer: number | null = null;
  let controller: AbortController | null = null;

  const scheduleReconnect = () => {
    if (closed) return;
    onStateChange?.('reconnecting');
    const delay = backoffMs;
    backoffMs = Math.min(backoffMs * 2, 10000);
    retryTimer = window.setTimeout(() => {
      retryTimer = null;
      void connect();
    }, delay);
  };

  const connect = async () => {
    if (closed) return;
    controller = new AbortController();
    onStateChange?.('connecting');
    try {
      const headers = buildHeaders(token);
      headers['Accept'] = 'text/event-stream';
      const res = await fetch('/api/v1/events', {
        method: 'GET',
        cache: 'no-store',
        headers,
        signal: controller.signal,
      });

      if (closed) return;

      if (!res.ok) {
        if (res.status === 401 || res.status === 403) {
          onStateChange?.('unavailable');
          return;
        }
        scheduleReconnect();
        return;
      }

      backoffMs = 1000;
      onStateChange?.('live');

      const body = res.body;
      if (!body || typeof body.getReader !== 'function') {
        // Fallback for non-streaming environments (e.g. basic test Response bodies)
        const text = await res.text();
        if (closed) return;
        const frames = text.split(/\r?\n\r?\n/);
        for (const frame of frames) {
          if (frame.trim().length > 0) {
            dispatchSseFrame(frame, onUpdate, onStateChange);
          }
        }
        return;
      }

      const reader = body.getReader();
      const decoder = new TextDecoder();
      let buffer = '';

      while (!closed) {
        const { done, value } = await reader.read();
        if (done) {
          break;
        }
        buffer += decoder.decode(value, { stream: true });
        const parts = buffer.split(/\r?\n\r?\n/);
        buffer = parts.pop() ?? '';
        for (const frame of parts) {
          if (frame.trim().length > 0) {
            dispatchSseFrame(frame, onUpdate, onStateChange);
          }
        }
      }

      if (!closed && buffer.trim().length > 0) {
        dispatchSseFrame(buffer, onUpdate, onStateChange);
      }

      if (!closed) {
        scheduleReconnect();
      }
    } catch {
      if (!closed) {
        scheduleReconnect();
      }
    }
  };

  void connect();

  return () => {
    closed = true;
    if (retryTimer !== null) {
      window.clearTimeout(retryTimer);
      retryTimer = null;
    }
    if (controller) {
      controller.abort();
      controller = null;
    }
  };
}

export function subscribeLiveEvents(
  onUpdate: () => void,
  onStateChange?: (state: SseConnectionState) => void,
  token?: string
): () => void {
  const trimmedToken = (token ?? '').trim();
  if (trimmedToken.length > 0 && typeof fetch === 'function') {
    return subscribeAuthenticatedSse(trimmedToken, onUpdate, onStateChange);
  }

  if (typeof EventSource === 'undefined') {
    onStateChange?.('unavailable');
    return () => {};
  }
  try {
    onStateChange?.('connecting');
    const source = new EventSource('/api/v1/events');

    const handleEvent = (ev: MessageEvent) => {
      handleSsePayload(typeof ev.data === 'string' ? ev.data : '', onUpdate, onStateChange);
    };

    source.onopen = () => {
      onStateChange?.('live');
    };
    source.onerror = () => {
      onStateChange?.('reconnecting');
    };
    source.addEventListener('makefast', handleEvent);
    source.onmessage = handleEvent;

    return () => {
      source.removeEventListener('makefast', handleEvent);
      source.onopen = null;
      source.onerror = null;
      source.onmessage = null;
      source.close();
    };
  } catch {
    onStateChange?.('unavailable');
    return () => {};
  }
}
